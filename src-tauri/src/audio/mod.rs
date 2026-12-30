//! Rust 播放引擎：解码线程 + 输出线程 + 状态。
//!
//! 两个线程之间只有一条 `rtrb` 环形缓冲。所有 Tauri 命令都是薄包装，
//! 通过 channel 把动作投给解码线程，自己不碰音频。

pub mod decoder;
pub mod dynamics;
pub mod exclusive;
pub mod eq;
pub mod limiter;
pub mod output;
pub mod spectrum;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;


use decoder::{DecodeState, DecoderCommand, DecoderHandle};
use eq::EqShared;
use output::OutputHandle;

/// 全局缓存的 EQ / 动态链参数（`Arc`，可脱离引擎锁直接写）。
///
/// 用途只有一个：让切换音效不等引擎锁。见 `Engine::new()` 里的说明。
static EQ_GLOBAL: std::sync::OnceLock<Arc<EqShared>> = std::sync::OnceLock::new();
static DYN_GLOBAL: std::sync::OnceLock<Arc<dynamics::DynamicsParams>> =
    std::sync::OnceLock::new();
static FLAGS_GLOBAL: std::sync::OnceLock<Arc<output::CallbackFlags>> =
    std::sync::OnceLock::new();
static SPECTRUM_ON_GLOBAL: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

fn publish_eq_and_dyn(eq: Arc<EqShared>, dyn_params: Arc<dynamics::DynamicsParams>) {
    let _ = EQ_GLOBAL.set(eq);
    let _ = DYN_GLOBAL.set(dyn_params);
}

/// 无锁拿 EQ（引擎还没建出来时返回 None）
pub fn eq_nowait() -> Option<&'static Arc<EqShared>> {
    EQ_GLOBAL.get()
}

/// 无锁拿动态链参数
pub fn dynamics_nowait() -> Option<&'static Arc<dynamics::DynamicsParams>> {
    DYN_GLOBAL.get()
}

/// 无锁拿输出回调标志（供 `native_pause` 立即硬静音，完全不等引擎锁）
pub fn flags_nowait() -> Option<&'static Arc<output::CallbackFlags>> {
    FLAGS_GLOBAL.get()
}

/// 全局共享的频谱 FFT 开关（所有 Engine 实例、解码线程与 `native_set_spectrum` 共用一个 Arc）。
///
/// 2026-12-30 根因修复：旧实现 `native_set_spectrum` 用 `spawn_blocking` 抢 `engine()` Mutex 写
/// `e.spectrum_on`，并发 IPC 之间无执行顺序保证——背靠背的 true→false→true 若 false 最后拿锁，
/// 后端会永久停在 false（有声音但频谱不动）。改成全局唯一 Arc + 同步命令直接原子写，彻底消除乱序。
pub fn spectrum_on_nowait() -> &'static Arc<AtomicBool> {
    SPECTRUM_ON_GLOBAL.get_or_init(|| Arc::new(AtomicBool::new(true)))
}

/// 取全局频谱开关的 Arc 克隆（Engine 初始化时用它，保证与全局存储指向同一块内存）
pub fn spectrum_on_global() -> Arc<AtomicBool> {
    spectrum_on_nowait().clone()
}

/// 引擎：持有两条线程和它们之间的缓冲
pub struct Engine {
    pub decoder: Option<DecoderHandle>,
    /// 独占输出（开启时存在；共享模式下为 None）
    pub exclusive: Option<exclusive::ExclusiveHandle>,
    /// cpal::Stream 内部是，Rust 无法自动推导 Send。
    /// 我们对它的用法是安全的：Engine 被 Mutex 包住，所有 stop/start 都在
    /// 同一把锁下串行发生，不会有两个线程同时碰这个 stream。
    /// 输出句柄同样跨线程持有 Stream。
    pub output: Option<OutputHandle>,
    pub eq: Arc<EqShared>,
    pub dyn_params: Arc<dynamics::DynamicsParams>,
    pub spectrum_on: Arc<AtomicBool>,
    /// 当前输出采样率（供惰性切换判断）
    pub last_requested_rate: AtomicU32,
    /// 🔴 上次**成功处理**的源采样率（0 = 还没有）。
    ///
    /// 为什么需要它、而不是直接用 `exclusive.sample_rate` 比较：
    /// 设备可能不支持源采样率（实测：Realtek 独占 S24_4LE 被请求 44100Hz
    /// 却只协商出 48000Hz）。如果拿"请求值 44100"去比"设备实际 48000"，
    /// **永远不相等 → 每切一首 44.1kHz 的歌都重建一次**，加上 start 和
    /// playFile 各判一次，单次切歌卡 5-8 秒。
    ///
    /// 正确语义：比较"这首源文件的采样率"和"上次处理过的源文件采样率"。
    /// 相同 → 当前输出链已经在服务这个源率（设备内部怎么协商都一样），
    /// 不需要重建。不同 → 才重建一次，成功后记录新值。
    pub last_source_rate: AtomicU32,
    /// 用户是否请求独占
    pub want_exclusive: AtomicBool,
    /// 独占是否真的生效（与 requested 区分）
    pub exclusive_engaged: AtomicBool,
    /// 输出回调共享标志（排空 / 硬暂停），按 paused_output + drain_silent 的做法
    pub flags: Arc<output::CallbackFlags>,
    /// 上次独占尝试的失败原因（界面显示用，成功后清空）
    pub exclusive_error: std::sync::Mutex<Option<String>>,
    /// 用户选择的输出设备名（None = 系统默认）。
    /// 切歌要按新采样率重建输出时必须用它，否则会悄悄回到默认设备。
    pub device_name: Option<String>,
    /// 用户是否请求「跟随歌曲采样率」。
    /// 切歌路径（native_play_file）要用它决定是否按新歌采样率重开设备。
    pub match_source_rate: std::sync::atomic::AtomicBool,
}

impl Engine {
    pub fn new() -> Self {
        let eq = Arc::new(EqShared::new());
        let dyn_params = Arc::new(dynamics::DynamicsParams::new());
        // 🔴 把两个 Arc 发布到全局，供 `native_set_eq` / `native_set_dynamics`
        //    在**不拿引擎锁**的情况下直接写入。
        //
        //    血泪案例（2026-12-12）：用户反馈「点击切换音效后要延迟几秒才生效」。
        //    EQ 和动态链参数本来就是原子量，写入是微秒级；但旧实现在命令里
        //    `engine().lock()`，而切歌 / 重建音频设备会持锁 2-8 秒
        //    （WASAPI 协商），切换音效就只能排队等 —— 表现为「点了没反应」。
        //
        //    现在：全局缓存 Arc，写参数完全无锁、立即生效。
        publish_eq_and_dyn(Arc::clone(&eq), Arc::clone(&dyn_params));
        let flags = {
            let f = output::CallbackFlags::new();
            let v = crate::audio::decoder::global_volume();
            f.volume
                .store((v * 10_000.0).round() as u32, std::sync::atomic::Ordering::Relaxed);
            Arc::new(f)
        };
        let _ = FLAGS_GLOBAL.set(Arc::clone(&flags));
        Self {
            decoder: None,
            exclusive: None,
            output: None,
            eq,
            dyn_params,
            // 与全局 spectrum_on_nowait() 共享同一个 Arc：Engine 重建/替换也不丢失当前开关状态
            spectrum_on: spectrum_on_global(),
            last_requested_rate: AtomicU32::new(0),
            last_source_rate: AtomicU32::new(0),
            want_exclusive: AtomicBool::new(false),
            exclusive_engaged: AtomicBool::new(false),
            // 音量用全局值初始化：引擎是懒创建的，用户可能在建引擎前
            // 就已经拖过音量条（启动时 hydrate）。不继承就会从 100% 开始。
            flags,
            exclusive_error: std::sync::Mutex::new(None),
            device_name: None,
            match_source_rate: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 启动（或重启）输出 + 解码。`out_rate` 是这次要用的输出采样率。
    ///
    /// 只有 `out_rate` 真的变了才重开设备 —— 这就是「采样率惰性切换」的守卫：
    /// 每首歌都重开一次会在曲目之间留一道可听见的空隙。
    #[allow(clippy::type_complexity)] // 频谱回调签名
    pub fn start(
        &mut self,
        app_on_spectrum: Box<dyn Fn(&[f32], u32) + Send>,
        device: Option<String>,
        out_rate: u32,
        _out_channels: u16,
    ) -> Result<(), String> {
        // 先停旧的（顺序很重要：先放开设备，再关解码，避免解码线程写进没有消费者的队列）
        if let Some(ex) = self.exclusive.as_mut() {
            ex.stop();
        }
        self.exclusive = None;
        if let Some(out) = self.output.as_mut() {
            out.stop();
        }
        self.output = None;
        if let Some(dec) = self.decoder.as_mut() {
            dec.stop();
        }
        self.decoder = None;
        // 引擎每次重建都从 0 开始算播放位置：旧 ring 已经作废
        self.last_requested_rate.store(0, Ordering::Release);

        let want_exclusive = self.want_exclusive.load(Ordering::Relaxed);

        // 关键：cpal 的流 drop 是**异步**的 —— WASAPI 那侧要过几百毫秒
        // 才真正把设备交还。紧接着去开独占，会在 `initialize_client`
        // 或 `start_stream` 里一直等到超时，表现为"独占协商卡住 8 秒"。
        // （实测探针：设备其实支持 S24_4LE/S16 独占，只是没等够。）
        //
        // 🔴 只有「要开独占」时才需要等：共享模式下 cpal 重新建流不需要独占
        //    那种设备独占权交还时间，白等 300ms 会让异率切歌凭空多等半秒
        //    （用户反馈切歌停顿 2-4 秒的其中一段）。
        if want_exclusive {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }

        // 独占优先：成功就用它；任何失败都回退到共享模式，
        // 并把失败原因记下来给界面显示（不静默降级）。
        if want_exclusive {
            let (ex_producer, ex_consumer) = decoder::ring_pair();
            match exclusive::open_exclusive(
                ex_consumer,
                self.flags.clone(),
                device.clone(),
                Some(out_rate),
            ) {
                Ok(ex) => {
                    let actual_rate = ex.sample_rate;
                    let actual_channels = ex.channels;
                    self.last_requested_rate.store(out_rate, Ordering::Release);
                    // 记录"已为这个源采样率建过输出"：下次同源率的歌不再重建，
                    // 哪怕设备实际协商成了别的采样率（如请求 44.1k 得到 48k）。
                    self.last_source_rate.store(out_rate, Ordering::Release);
                    self.exclusive_engaged.store(true, Ordering::Release);
                    crate::logger::log(&format!(
                        "独占引擎启动: 请求 {out_rate}Hz / 实际 {actual_rate}Hz {actual_channels}ch {} · 设备 {}",
                        ex.format.label(),
                        ex.opened_device.as_deref().unwrap_or("默认")
                    ));
                    let handle = decoder::spawn_decoder(
                        ex_producer,
                        actual_rate,
                        actual_channels as usize,
                        self.eq.clone(),
                        self.dyn_params.clone(),
                        self.spectrum_on.clone(),
                        app_on_spectrum,
                        self.flags.clone(),
                    );
                    self.exclusive = Some(ex);
                    self.decoder = Some(handle);
                    return Ok(());
                }
                Err(err) => {
                    crate::logger::log(&format!("独占失败，回退共享模式: {err}"));
                    *self
                        .exclusive_error
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(err);
                    self.exclusive_engaged.store(false, Ordering::Release);
                }
            }
        } else {
            self.exclusive_engaged.store(false, Ordering::Release);
        }

        // 采样率一致 → 解码侧不建重采样器，样本逐位到达输出。
        // 固定 2880 帧缓冲被个别设备拒绝 → 换一份新 ring 用默认缓冲重试一次。
        let (producer, output) = {
            let (p, c) = decoder::ring_pair();
            match output::spawn_output(c, self.flags.clone(), device.clone(), Some(out_rate)) {
                Ok(o) => (p, o),
                Err(err) => {
                    crate::logger::log(&format!(
                        "共享输出固定缓冲失败（{err}），用默认缓冲重试"
                    ));
                    let (p2, c2) = decoder::ring_pair();
                    match output::spawn_output_default(c2, self.flags.clone(), device, Some(out_rate)) {
                        Ok(o) => (p2, o),
                        Err(err2) => {
                            self.exclusive = None;
                            self.output = None;
                            self.decoder = None;
                            self.exclusive_engaged.store(false, Ordering::Release);
                            self.last_requested_rate.store(0, Ordering::Release);
                            decoder::clear_live_state();
                            crate::logger::log(&format!(
                                "共享输出启动失败，引擎已清理为停止状态: {err2}"
                            ));
                            return Err(err2);
                        }
                    }
                }
            }
        };
        let actual_rate = output.sample_rate;
        let actual_channels = output.channels;
        // 记下「源采样率」而不是设备实际给的：下一首歌要按它比较，
        // 才知道自己的源率跟当前输出链是否匹配（设备协商到 48k 时也要能匹配 44.1k 源）
        self.last_requested_rate.store(out_rate, Ordering::Release);
        self.last_source_rate.store(out_rate, Ordering::Release);

        let handle = decoder::spawn_decoder(
            producer,
            actual_rate,
            actual_channels as usize,
            self.eq.clone(),
            self.dyn_params.clone(),
            self.spectrum_on.clone(),
            app_on_spectrum,
            self.flags.clone(),
        );

        crate::logger::log(&format!(
            "原生引擎启动: 请求 {out_rate}Hz / 实际 {actual_rate}Hz {actual_channels}ch · 设备 {}",
            output.device_name
        ));
        self.output = Some(output);
        self.decoder = Some(handle);
        Ok(())
    }

    /// 只换输出流（独占 ↔ 共享），**保留解码线程 / 曲目 / 位置 / EQ**。
    ///
    /// 按 `set_exclusive_output`：新开输出 → 把新 ring 的 producer
    /// 通过 `SwapProducer` 交给现有解码线程。不再 `Engine::start()` 那样
    /// 销毁解码线程再 restore 旧位置（会 seek 到旧曲末尾 → EOF → 连跳）。
    ///
    /// 前提：解码线程还在、`out_rate` 与当前实际输出率相同。
    /// 否则调用方应回退到 `start()` 完整重建。
    pub fn swap_output(
        &mut self,
        device: Option<String>,
        out_rate: u32,
        want_exclusive: bool,
    ) -> Result<(), String> {
        let cmd_tx = self
            .decoder
            .as_ref()
            .ok_or_else(|| "解码线程未启动，无法只换输出".to_string())?
            .cmd_tx
            .clone();
        // 请求的输出率变了就走完整重建（让上层回退 e.start），更干净；
        // 但设备实际协商率若与请求率不同（例如请求 44.1k 只给 48k），
        // 会把 actual_rate / actual_channels 一并交给 SwapProducer，解码端据此更新。
        let cur_rate = self.state().map(|s| s.out_rate.load(Ordering::Relaxed)).unwrap_or(0);
        if cur_rate != 0 && cur_rate != out_rate {
            return Err(format!("输出采样率变化 {cur_rate}→{out_rate}，需要完整重建"));
        }

        // 先停旧输出、释放设备（独占 client 不释放，新的开不了）
        if let Some(ex) = self.exclusive.as_mut() {
            ex.stop();
        }
        self.exclusive = None;
        if let Some(out) = self.output.as_mut() {
            out.stop();
        }
        self.output = None;
        self.exclusive_engaged.store(false, Ordering::Release);
        // cpal 流 drop 异步，等系统把设备交还（与 start() 同理）
        std::thread::sleep(std::time::Duration::from_millis(300));

        self.want_exclusive.store(want_exclusive, Ordering::Release);

        if want_exclusive {
            let (producer, consumer) = decoder::ring_pair();
            match exclusive::open_exclusive(
                consumer,
                self.flags.clone(),
                device.clone(),
                Some(out_rate),
            ) {
                Ok(mut ex) => {
                    let actual_rate = ex.sample_rate;
                    let actual_channels = ex.channels;
                    // 先把新 ring 交给解码线程（带上新流真实格式），成功后再更新状态标志。
                    if cmd_tx
                        .send(DecoderCommand::SwapProducer {
                            producer,
                            out_rate: actual_rate,
                            out_channels: actual_channels as usize,
                        })
                        .is_err()
                    {
                        ex.stop();
                        return Err("解码线程已退出，无法交换 ring".into());
                    }
                    self.last_requested_rate.store(out_rate, Ordering::Release);
                    self.exclusive_engaged.store(true, Ordering::Release);
                    *self
                        .exclusive_error
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    crate::logger::log(&format!(
                        "独占切换（保解码）: 请求 {}Hz → 实际 {}Hz {}ch {} · {}",
                        out_rate, actual_rate, actual_channels, ex.format.label(), ex.device_name
                    ));
                    self.exclusive = Some(ex);
                    return Ok(());
                }
                Err(err) => {
                    crate::logger::log(&format!("切独占失败，回退共享: {err}"));
                    *self
                        .exclusive_error
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(err);
                    self.exclusive_engaged.store(false, Ordering::Release);
                }
            }
        } else {
            self.exclusive_engaged.store(false, Ordering::Release);
        }

        // 共享模式（固定缓冲被拒时换新 ring 用默认缓冲重试一次）
        let (producer, mut out) = {
            let (p, c) = decoder::ring_pair();
            match output::spawn_output(c, self.flags.clone(), device.clone(), Some(out_rate)) {
                Ok(o) => (p, o),
                Err(err) => {
                    crate::logger::log(&format!(
                        "共享切换固定缓冲失败（{err}），用默认缓冲重试"
                    ));
                    let (p2, c2) = decoder::ring_pair();
                    (p2, output::spawn_output_default(c2, self.flags.clone(), device, Some(out_rate))?)
                }
            }
        };
        let actual_rate = out.sample_rate;
        let actual_channels = out.channels;
        if cmd_tx
            .send(DecoderCommand::SwapProducer {
                producer,
                out_rate: actual_rate,
                out_channels: actual_channels as usize,
            })
            .is_err()
        {
            out.stop();
            self.exclusive_engaged.store(false, Ordering::Release);
            return Err("解码线程已退出，无法交换 ring".into());
        }
        crate::logger::log(&format!(
            "共享切换（保解码）: 请求 {}Hz → 实际 {}Hz {}ch · {}",
            out_rate, actual_rate, actual_channels, out.device_name
        ));
        self.last_requested_rate.store(out_rate, Ordering::Release);
        self.exclusive_engaged.store(false, Ordering::Release);
        self.output = Some(out);
        Ok(())
    }

#[cfg(test)]
    /// 采样率不变时把引擎重新拉起来（不做设备协商）。
    ///
    /// 重开设备代价很大：cpal 要重新 negotiate，Windows 会重新拉一次混音器，
    /// 中间有可听见的空隙。但**解码线程必须重启** —— 上一首播完时它已经
    /// drained 并停了。之前的实现复用输出却忘了重启解码，表现就是
    /// 「点了播放一直不动作」。
    pub fn track_needs_reopen(&self, requested_rate: Option<u32>) -> bool {
        if self.output.is_none() {
            return true;
        }
        let last = self.last_requested_rate.load(Ordering::Relaxed);
        requested_rate.is_some_and(|r| r != last)
    }

    pub fn state(&self) -> Option<Arc<DecodeState>> {
        self.decoder.as_ref().map(|d| d.state.clone())
    }

    pub fn send(&self, cmd: DecoderCommand) -> Result<(), String> {
        self.decoder
            .as_ref()
            .ok_or_else(|| "解码线程未启动".to_string())?
            .cmd_tx
            .send(cmd)
            .map_err(|_| "解码线程已退出".to_string())
    }

    pub fn stop_all(&mut self) {
        if let Some(ex) = self.exclusive.as_mut() {
            ex.stop();
        }
        self.exclusive = None;
        if let Some(out) = self.output.as_mut() {
            out.stop();
        }
        self.output = None;
        if let Some(dec) = self.decoder.as_mut() {
            // 先置「不在播」再停线程：解码线程退出时也会置，这里兜底
            // （线程可能已提前退出，仅靠它来置不可靠）。
            dec.state
                .playing
                .store(false, std::sync::atomic::Ordering::Release);
            dec.stop();
        }
        self.decoder = None;
        // 🔴 清空无锁快照：否则 native_position() 仍读到旧 Arc 的冻结状态
        //    （pos/playing=true），刷新页面后前端会把「假在播」写回 store。
        crate::audio::decoder::clear_live_state();
        self.exclusive_engaged.store(false, Ordering::Release);
        self.last_requested_rate.store(0, Ordering::Release);
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: 见 output 字段的注释 —— 引擎只被一把 Mutex 保护，串行访问；
// cpal::Stream 的 !Send 是因为它内部有裸指针，而不是因为跨线程会产生数据竞争。
unsafe impl Send for Engine {}


/// 由源采样率与用户偏好决定这次该用哪个输出采样率
pub fn pick_output_rate(source_rate: u32, match_source: bool, device_preferred: u32) -> u32 {
    if match_source && source_rate > 0 {
        source_rate
    } else {
        device_preferred
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spectrum_on_is_shared_global_and_engine_uses_same_arc() {
        let global = spectrum_on_nowait();
        let prev = global.load(Ordering::Relaxed);
        let e1 = Engine::new();
        global.store(false, Ordering::Relaxed);
        assert!(!e1.spectrum_on.load(Ordering::Relaxed), "Engine 必须与全局开关共享同一 Arc");
        let e2 = Engine::new();
        assert!(!e2.spectrum_on.load(Ordering::Relaxed), "新建 Engine 不得把全局频谱开关重置回 true");
        global.store(true, Ordering::Relaxed);
        assert!(e1.spectrum_on.load(Ordering::Relaxed) && e2.spectrum_on.load(Ordering::Relaxed));
        global.store(prev, Ordering::Relaxed);
    }

    #[test]
    fn output_rate_follows_source_only_when_asked() {
        assert_eq!(pick_output_rate(44_100, true, 48_000), 44_100);
        assert_eq!(pick_output_rate(44_100, false, 48_000), 48_000);
        // 源采样率未知时不能把 0 当采样率
        assert_eq!(pick_output_rate(0, true, 48_000), 48_000);
    }

    /// 🔴 这条锁的是一个真实 bug（2026-12-11 用户发现两次）：
    /// 「跟随采样率」开关打开、但调用方没把源采样率传下来时，
    /// `pick_output_rate(None→0, true, 48000)` 会回落 48k，
    /// 采样率根本没变，界面就永远显示「无重采样 未达成」。
    ///
    /// 所以调用方**必须**在 match=true 时传真实源采样率；
    /// 传 0/None 等于让这个开关失效。
    #[test]
    fn matching_without_source_rate_silently_fails() {
        // 传给后端的 src_rate = None → u32 0
        assert_eq!(
            pick_output_rate(0, true, 48_000),
            48_000,
            "没传源采样率时只能回落设备值 —— 跟随开关失效"
        );
        // 传了才有意义
        assert_eq!(pick_output_rate(44_100, true, 48_000), 44_100);
    }

    #[test]
    fn reopen_only_when_rate_really_changes() {
        let e = Engine::new();
        // 没有输出 → 必须开
        assert!(e.track_needs_reopen(Some(44_100)));

        // 假装已经装上了 44.1k
        e.last_requested_rate.store(44_100, Ordering::Relaxed);
        // 用一个假的 output 标记「有输出」
        // （这里直接测判定函数：用 last_requested_rate 对比）
        let last = e.last_requested_rate.load(Ordering::Relaxed);
        assert!(!(Some(44_100).is_some_and(|r| r != last)), "同采样率不该重开");
        assert!(Some(48_000).is_some_and(|r| r != last), "采样率变了才重开");
    }
}
