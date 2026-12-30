#![allow(clippy::type_complexity)] // 跨线程原子/回调类型签名
//! 解码线程：把文件解成 f32，过 EQ/音量，喂给环形缓冲。
//!
//! 这一层负责所有「慢」的事：打开文件、探测格式、重采样、DSP、FFT。
//! 音频回调线程只做一件事 —— 从环形缓冲里搬样本。两边的唯一接口是
//! `rtrb` 的 SPSC 环形缓冲，所以回调里**不分配、不加锁**。

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use rtrb::{Consumer, Producer, RingBuffer};
use symphonia::core::audio::Channels;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::units::Time;

use super::dynamics::{DynamicsParams, DynamicsProcessor};
use super::eq::{EqProcessor, EqShared};
use super::spectrum::SpectrumAnalyzer;

/// 解码线程想在输出前面攒多少帧：约 1 秒 @48kHz。
///
/// 按 `RING_FRAMES` 语义 —— 这是**目标**，
/// 实际容量要按「可能出现的最高采样率」预留。
pub const RING_FRAMES: usize = 48_000;

/// 环形缓冲容量（样本数，含所有声道）。
///
/// 🔴 这里必须按**最高可能采样率**预留，不能按 48k 算。
/// 之前写的是 `48_000 * 2`（48k 立体声 1 秒），在 192kHz 下
/// 只剩 **0.125 秒** —— 机器一忙就欠载（爆音、卡顿）。
/// 现在按 192kHz × 8 声道预留，代价 48_000*8*4B = 1.5MB（同一量级），
/// 换来的是任何采样率下都有 ≥0.5 秒余量。
pub const RING_CAPACITY: usize = RING_FRAMES * 8;

/// 解码线程的输入命令
#[allow(clippy::large_enum_variant)] // 命令枚举低频构造，无需为 SwapProducer 额外 Box
pub enum DecoderCommand {
    /// 装载并立即播放。
    /// 分成 Load + Resume 两个命令会有竞态：中间态 playing 可能还是 false，
    /// 解码循环空转一轮就错过第一批数据。
    LoadAndPlay(PathBuf),
    Load(PathBuf),
    /// 装载但保持暂停（用于异率重建期间用户点了暂停：曲目照常装好，不自动出声）。
    LoadPaused(PathBuf),
    Pause,
    Resume,
    Seek(u64),
    /// 换输出线程时把新 ring 的 producer 交给**现有**解码线程。
    /// 必须同时带上新流**实际**采样率与声道数（可能与请求值不同），
    /// 解码端据此更新 `out_rate` / `out_channels`、重建重采样器并重锚位置时钟。
    SwapProducer {
        producer: Producer<f32>,
        out_rate: u32,
        out_channels: usize,
    },
    Shutdown,
}

/// 解码线程与界面共享的状态
pub struct DecodeState {
    pub position_ms: AtomicU64,
    pub duration_ms: AtomicU64,
    pub playing: AtomicBool,
    pub source_rate: AtomicU32,
    pub source_channels: AtomicU16,
    /// 位置时钟的基准（G1）：`live_position()` 读时现算用。
    ///
    /// 🔴 为什么搬进 DecodeState：原来 `base_ms / frames_at_base` 是
    /// DecodeLoop 的私有字段，只有解码线程 `refresh_position()` 会写
    /// `position_ms`。切歌后到第一次 refresh 之间，UI 读到的是**上一首
    /// 被 clamp 到 dur 的旧值**（独占下窗口长达数百 ms~数秒），表现为
    /// 「进度条跳末尾 + 立刻又切下一首」。这里要处理的是
    /// `current_position_ms()`：位置由 base + 输出端帧数**现算**，
    /// 重置时原子写 base/frames_at_base，UI 下一拍立刻读到 0。
    pub base_ms: AtomicU64,
    pub frames_at_base: AtomicU64,
    pub out_rate: AtomicU32,
    /// 音量（0.0~1.0 的定点数，存 0~10000）。
    ///
    /// 🔴 为什么放在这里而不是走 DecoderCommand：
    /// 拖动音量条时 `input` 事件每秒几十次，走命令通道要抢引擎锁
    /// （切歌时 native_play_file 持锁数百 ms~数秒）→ 命令排队 →
    /// 声音晚几秒才跟上手。改成原子量后前端直接写、解码线程直接读，
    /// 无锁、无队列、拖动即时生效。
    pub volume: AtomicU32,
    pub last_error: Mutex<Option<String>>,
}

impl Default for DecodeState {
    fn default() -> Self {
        Self {
            position_ms: AtomicU64::new(0),
            duration_ms: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            source_rate: AtomicU32::new(0),
            source_channels: AtomicU16::new(0),
            base_ms: AtomicU64::new(0),
            frames_at_base: AtomicU64::new(0),
            out_rate: AtomicU32::new(48_000),
            volume: AtomicU32::new(10_000), // 100%：默认满音量
            last_error: Mutex::new(None),
        }
    }
}

impl DecodeState {
    /// 读音量（0.0~1.0）
    pub fn volume_f32(&self) -> f32 {
        self.volume.load(Ordering::Relaxed) as f32 / 10_000.0
    }
    /// 写音量（0.0~1.0，自动 clamp）
    pub fn set_volume_f32(&self, v: f32) {
        let clamped = v.clamp(0.0, 1.0);
        self.volume
            .store((clamped * 10_000.0).round() as u32, Ordering::Relaxed);
    }

    /// 当前播放位置（毫秒）—— **读时现算**，不读缓存的 `position_ms`。
    ///
    /// 按 `current_position_ms()`：基准 + (输出端已播帧数 − 基准帧数)。
    /// `frames_out` 是输出端（cpal 回调 / WASAPI 独占线程）真消费的帧数，
    /// 欠载静音不计数 —— 位置与耳朵听到的一致。
    ///
    /// 🔴 切歌/seek 时 `base_ms` 和 `frames_at_base` 被**原子重置**，
    /// 下一拍 UI 就能读到 0，不再有「上一首末尾被 clamp 到 dur」的旧值窗口。
    pub fn live_position_ms(&self, frames_out: u64) -> u64 {
        let base = self.base_ms.load(Ordering::Acquire);
        let at_base = self.frames_at_base.load(Ordering::Acquire);
        let rate = self.out_rate.load(Ordering::Relaxed).max(1) as u64;
        let played = frames_out.saturating_sub(at_base);
        let pos = base.saturating_add(played.saturating_mul(1000) / rate);
        let dur = self.duration_ms.load(Ordering::Relaxed);
        if dur > 0 { pos.min(dur) } else { pos }
    }

    /// 一次性原子重置位置时钟（load / seek 调用）。
    /// 顺序：`base` 最后写（Release），保证读者要么看到旧基准+旧帧数，
    /// 要么看到新基准+新帧数，不会读成「新基准 + 旧帧数」的巨大位置。
    pub fn reset_clock(&self, base_ms: u64, frames_at_base: u64, out_rate: u32) {
        self.frames_at_base.store(frames_at_base, Ordering::Relaxed);
        self.out_rate.store(out_rate, Ordering::Relaxed);
        self.position_ms.store(base_ms, Ordering::Relaxed);
        self.base_ms.store(base_ms, Ordering::Release);
    }
}

pub struct DecoderHandle {
    pub cmd_tx: mpsc::Sender<DecoderCommand>,
    pub state: Arc<DecodeState>,
    join: Option<std::thread::JoinHandle<()>>,
    ack: mpsc::Receiver<()>,
}

impl DecoderHandle {
    pub fn stop(&mut self) {
        let _ = self.cmd_tx.send(DecoderCommand::Shutdown);
        let _ = self.ack.recv_timeout(std::time::Duration::from_secs(2));
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for DecoderHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 🔴 供 UI 高频轮询用的**无锁状态快照**。
///
/// 背景（2026-12-11 "切歌几秒未响应"）：`native_position()` 以前走
/// `engine().lock()` 读 position。切歌的 `native_play_file` 会持同一把锁
/// 做设备重建（几百 ms~几秒），前端 100ms 轮询的 nativePosition 全部
/// 排队 → WebView pending IPC 堆积 → 界面未响应，position 同时停住
/// 触发"听不到声音"提示。
///
/// 但 position/duration/playing 本来就住在 `DecodeState` 的原子量里，
/// 根本不需要引擎锁 —— 按"输出端直接计数"原则直接读原子。
/// 这里在解码线程创建时发布一次 Arc，UI 读它完全无锁。
static LIVE_STATE: std::sync::OnceLock<std::sync::RwLock<Option<Arc<DecodeState>>>> =
    std::sync::OnceLock::new();

/// 最近一次设置的音量（0~10000 定点）。
///
/// 用途：引擎是懒创建的，前端启动时 native_set_volume 时还没有引擎，
/// 那时写进 LIVE_STATE 无处可写。这个全局量保证"首次创建引擎"也能拿到
/// 用户上次的音量，而不是从 100% 开始。
static GLOBAL_VOLUME: AtomicU32 = AtomicU32::new(10_000);

pub fn global_volume() -> f32 {
    GLOBAL_VOLUME.load(Ordering::Relaxed) as f32 / 10_000.0
}

pub fn set_global_volume(v: f32) {
    let c = v.clamp(0.0, 1.0);
    GLOBAL_VOLUME.store((c * 10_000.0).round() as u32, Ordering::Relaxed);
}
/// "已播完"标志的无锁快照（消费式 AtomicBool swap，与全局消费式快照同一份）。
static LIVE_ENDED: std::sync::OnceLock<std::sync::RwLock<Option<Arc<AtomicBool>>>> =
    std::sync::OnceLock::new();

/// 当前解码状态的无锁快照（没有解码线程时返回 None）。
pub fn live_state() -> Option<Arc<DecodeState>> {
    LIVE_STATE
        .get_or_init(|| std::sync::RwLock::new(None))
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 当前"已播完"标志的无锁快照。
pub fn live_ended() -> Option<Arc<AtomicBool>> {
    LIVE_ENDED
        .get_or_init(|| std::sync::RwLock::new(None))
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn publish_state(s: &Arc<DecodeState>, ended: &Arc<AtomicBool>) {
    let slot = LIVE_STATE.get_or_init(|| std::sync::RwLock::new(None));
    *slot.write().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
    let slot = LIVE_ENDED.get_or_init(|| std::sync::RwLock::new(None));
    *slot.write().unwrap_or_else(|e| e.into_inner()) = Some(ended.clone());
}

/// 清空无锁状态快照（`Engine::stop_all` 拆掉解码线程后调用）。
///
/// 🔴 必须清：`native_position()` / `native_ended()` 读的是这份快照（为了不拿
///    引擎锁）。只停线程不清快照的话，它们会一直返回停止前的
///    `(pos, dur, playing=true)` + `ended` 旧值；页面刷新（Ctrl+R）后前端
///    100ms 轮询据此把 `playing` 又写回 store —— 表现就是「按钮显示暂停、
///    进度条定格、没声音、点了没反应」。
///    清空后 `native_position()` 返回 None，前端直接跳过该拍（`native.ts`）。
pub fn clear_live_state() {
    if let Some(slot) = LIVE_STATE.get() {
        *slot.write().unwrap_or_else(|e| e.into_inner()) = None;
    }
    if let Some(slot) = LIVE_ENDED.get() {
        *slot.write().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// 起一个解码线程，返回解码侧的生产者
#[allow(clippy::too_many_arguments, clippy::type_complexity)] // 解码线程启动参数与回调，集中构造一次
pub fn spawn_decoder(
    producer: Producer<f32>,
    out_rate: u32,
    out_channels: usize,
    eq: Arc<EqShared>,
    dyn_params: Arc<DynamicsParams>,
    spectrum_on: Arc<AtomicBool>,
    on_spectrum: Box<dyn Fn(&[f32], u32) + Send>,
    flags: Arc<super::output::CallbackFlags>,
) -> DecoderHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ack_tx, ack) = mpsc::channel();
    let state = Arc::new(DecodeState::default());
    // 🔴 继承音量，两级兜底：
    //  1. 上个引擎还在 → 直接抄它的
    //  2. 还没有引擎（首次播放）→ 用 GLOBAL_VOLUME（前端启动时
    //     native_set_volume 会先写这里，即使当时没有引擎）
    if let Some(old) = live_state() {
        state.set_volume_f32(old.volume_f32());
    } else {
        state.set_volume_f32(global_volume());
    }
    let thread_state = state.clone();

    let ended = Arc::new(AtomicBool::new(false));
    let ended_thread = ended.clone();
    // 发布无锁快照：UI 轮询位置/播完状态不必再拿引擎 Mutex
    publish_state(&state, &ended);
    let join = std::thread::Builder::new()
        .name("aurora-decoder".into())
        .spawn(move || {
            // 解码线程提优先级：开其他软件（抖音电脑版/浏览器）瞬间 CPU 被抢，
            // 解码线程留在普通优先级时会短暂断供 → ring 被要空、补静音（听感卡顿）。
            // 与独占渲染线程同一套 MMCSS「Pro Audio」注册；失败回退
            // THREAD_PRIORITY_ABOVE_NORMAL（不用 TIME_CRITICAL，避免反压渲染线程）。
            let _priority = crate::audio::exclusive::ProAudioThread::register_decoder();
            let mut decoder = DecodeLoop {
                producer,
                out_rate,
                out_channels,
                eq: EqProcessor::new(),
                eq_shared: eq,
                dynamics: DynamicsProcessor::new(out_rate as f32),
                dyn_params,
                spectrum: SpectrumAnalyzer::new(),
                spectrum_on,
                on_spectrum,
                state: thread_state,
                file: None,
                resampler: None,
                pending: Vec::with_capacity(8192),
                samples_played: 0,
                drained: false,
                base_ms: 0,
                written_frames: 0,
                frames_at_base: 0,
                flags,
                ended: ended_thread,
                packets_done: 0,
                diag_tick: 0,
                blocked_loops: 0,
            };
            decoder.run(cmd_rx);
            // 🔴 线程无论因何退出（Shutdown / 异常），都把「在播」置 false。
            //    以前只在正常暂停分支清，Shutdown 直接 return —— 旧 Arc 留在
            //    LIVE_STATE 里 playing 还是 true，native_position() 永远报告「在播」。
            decoder
                .state
                .playing
                .store(false, std::sync::atomic::Ordering::Release);
            let _ = ack_tx.send(());
        })
        .expect("spawn decoder thread");

    DecoderHandle {
        cmd_tx,
        state,
        join: Some(join),
        ack,
    }
}

/// 重采样：源采样率与设备不一致时用。
///
/// 实现结构：
/// rubato 的 FFT 重采样器 + `FixedSync::Input`，交错 f32 直接进，
/// 不经过 deinterleave/reinterleave。
///
/// 🔴 为什么不用线性插值：
/// 线性插值对高频几乎是毁灭性的。实测 4 倍升采样：
/// ```text
/// 频率      线性插值 SNR    FFT(本实现) SNR
/// 4800Hz      29 dB           >80 dB
/// 9600Hz      17 dB           >80 dB
/// ```
/// 16bit 音频理论 SNR 96dB，线性插值在 4.8kHz 以上只剩 29dB，
/// 等于把音质从 CD 级降到电话级 —— 听感就是「吐词不清」。
#[allow(clippy::large_enum_variant)] // Passthrough 与 FFT 缓冲变体尺寸差异，按实例构造频次低
enum Resampler {
    /// 采样率一致：零拷贝直通（比特完美路径走这里）
    Passthrough,
    Fft {
        inner: rubato::Fft<f32>,
        channels: usize,
        /// 复用的交错输入缓冲（一块 rubato chunk）
        in_scratch: Vec<f32>,
        /// 复用的交错输出缓冲
        out_scratch: Vec<f32>,
        /// 还没攒够一块的输入样本
        pending: Vec<f32>,
        src_rate: u32,
        dst_rate: u32,
        /// 喂进去的帧数 / 出来的帧数，`finish` 要用它算尾部长度
        frames_in: u64,
        frames_out: u64,
    },
}

/// rubato 每次处理的输入块大小。1024 是它文档推荐值：
/// 更小换延迟，更大换频率分辨率。
const RS_CHUNK: usize = 1024;
/// FFT 子块数。2 是 rubato 文档的基线值。
const RS_SUB_CHUNKS: usize = 2;

impl Resampler {
    fn new(src_rate: u32, dst_rate: u32, channels: usize) -> Result<Self, String> {
        if src_rate == dst_rate {
            return Ok(Self::Passthrough);
        }
        use rubato::{FixedSync, Resampler as _, WindowFunction};
        // BlackmanHarris2：旁瓣 -92dB，抗混叠比 Blackman 更好
        let inner = rubato::Fft::<f32>::new_custom(
            src_rate as usize,
            dst_rate as usize,
            RS_CHUNK,
            RS_SUB_CHUNKS,
            channels,
            WindowFunction::BlackmanHarris2,
            FixedSync::Input,
        )
        .map_err(|e| format!("重采样器初始化失败: {e}"))?;

        let fin = inner.input_frames_next();
        let fout = inner.output_frames_max();
        Ok(Self::Fft {
            in_scratch: vec![0.0; fin * channels],
            out_scratch: vec![0.0; fout * channels],
            pending: Vec::with_capacity(fin * channels * 2),
            inner,
            channels,
            src_rate,
            dst_rate,
            frames_in: 0,
            frames_out: 0,
        })
    }

    /// 处理一段交错输入，把结果追加到 `out`
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<(), String> {
        use rubato::audioadapter_buffers::direct::InterleavedSlice;
        use rubato::Resampler as _;

        match self {
            Self::Passthrough => {
                out.extend_from_slice(input);
                Ok(())
            }
            Self::Fft {
                inner,
                channels,
                in_scratch,
                out_scratch,
                pending,
                frames_in,
                frames_out,
                ..
            } => {
                let ch = *channels;
                if ch == 0 || input.len() % ch != 0 {
                    return Ok(());
                }
                pending.extend_from_slice(input);
                *frames_in += (input.len() / ch) as u64;

                // rubato 要固定块大小，攒够一块才处理
                loop {
                    let fin = inner.input_frames_next();
                    let need = fin * ch;
                    if pending.len() < need {
                        break;
                    }
                    in_scratch[..need].copy_from_slice(&pending[..need]);
                    pending.drain(..need);

                    let fout = inner.output_frames_max();
                    if out_scratch.len() < fout * ch {
                        out_scratch.resize(fout * ch, 0.0);
                    }
                    let n_out = {
                        let in_buf = InterleavedSlice::new(&in_scratch[..need], ch, fin)
                            .map_err(|e| format!("重采样入缓冲失败: {e}"))?;
                        let mut out_buf =
                            InterleavedSlice::new_mut(&mut out_scratch[..fout * ch], ch, fout)
                                .map_err(|e| format!("重采样出缓冲失败: {e}"))?;
                        inner
                            .process_into_buffer(&in_buf, &mut out_buf, None)
                            .map_err(|e| format!("重采样失败: {e}"))?
                            .1
                    };
                    out.extend_from_slice(&out_scratch[..n_out * ch]);
                    *frames_out += n_out as u64;
                }
                Ok(())
            }
        }
    }

    /// 曲目结束时把缓冲里剩的吐出来（不足一块的输入 + 滤波器延迟）。
    ///
    /// 不做这一步，每首歌结尾会丢约 25ms（一个 chunk 加延迟）。
    /// 喂 0 直到输出达到目标长度再截断，避免把填充的静音留在曲尾。
    fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        use rubato::Resampler as _;
        let (target, chunk, max_passes) = match self {
            Self::Passthrough => return Ok(()),
            Self::Fft {
                inner,
                channels,
                src_rate,
                dst_rate,
                frames_in,
                ..
            } => {
                if *frames_in == 0 {
                    return Ok(());
                }
                // 目标输出帧数 = 输入帧数按比例缩放（四舍五入）+ 滤波器延迟
                let scaled = (u128::from(*frames_in) * u128::from(*dst_rate)
                    + u128::from(*src_rate) / 2)
                    / u128::from(*src_rate);
                let target = inner.output_delay() as u64 + scaled as u64;
                let chunk_frames = inner.input_frames_next().max(1);
                // 一轮可能不够（FFT 窗口可能是多个 chunk 长）。
                // 平方冗余 + 固定余量，防止不回答的重采样器死循环。
                let needed = u128::from(target) * u128::from(*src_rate) / u128::from(*dst_rate);
                let max_passes = 2 * needed / chunk_frames as u128 + 8;
                (
                    target,
                    chunk_frames * *channels,
                    usize::try_from(max_passes).unwrap_or(usize::MAX),
                )
            }
        };
        let start = out.len();
        let zeros = vec![0.0f32; chunk];
        for _ in 0..max_passes {
            if self.frames_out() >= target {
                break;
            }
            self.process(&zeros, out)?;
        }
        if let Self::Fft {
            channels,
            frames_out,
            ..
        } = self
        {
            let excess = frames_out.saturating_sub(target) as usize * *channels;
            out.truncate(out.len().saturating_sub(excess).max(start));
            *frames_out = (*frames_out).min(target);
        }
        Ok(())
    }

    fn frames_out(&self) -> u64 {
        match self {
            Self::Passthrough => 0,
            Self::Fft { frames_out, .. } => *frames_out,
        }
    }

    /// seek / 换歌后清空在途数据（挂起的输入 + 滤波器历史），
    /// 免得旧位置的声音串到新位置。
    fn reset(&mut self) {
        use rubato::Resampler as _;
        if let Self::Fft {
            inner,
            pending,
            frames_in,
            frames_out,
            ..
        } = self
        {
            inner.reset();
            pending.clear();
            *frames_in = 0;
            *frames_out = 0;
        }
    }
}

struct LoadedFile {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    src_rate: u32,
    src_channels: usize,
    total_frames: u64,
}

struct DecodeLoop {
    producer: Producer<f32>,
    out_rate: u32,
    out_channels: usize,
    eq: EqProcessor,
    eq_shared: Arc<EqShared>,
    dynamics: DynamicsProcessor,
    dyn_params: Arc<DynamicsParams>,
    spectrum: SpectrumAnalyzer,
    spectrum_on: Arc<AtomicBool>,
    on_spectrum: Box<dyn Fn(&[f32], u32) + Send>,
    state: Arc<DecodeState>,
    file: Option<LoadedFile>,
    resampler: Option<Resampler>,
    pending: Vec<f32>,
    samples_played: u64,
    /// 一次性文件读完的标记，避免每轮都重试
    drained: bool,
    /// **播放位置基准**：load/seek 时锚定的毫秒数
    base_ms: u64,
    /// 本次 load/seek 以来写进 ring 的帧数（仅诊断）
    written_frames: u64,
    /// 基准建立时输出端已播出的帧数
    frames_at_base: u64,
    /// 排空标志，交给输出线程
    flags: Arc<super::output::CallbackFlags>,
    /// 是否已播到自然结尾（EOF 且 ring 播空）
    ended: Arc<AtomicBool>,

    /// 已解码数据包数（诊断用）
    packets_done: u32,
    /// 诊断计数
    diag_tick: u32,
    /// 因 ring 满而空转的次数（诊断用）
    blocked_loops: u32,
}

impl DecodeLoop {
    fn run(&mut self, cmd_rx: mpsc::Receiver<DecoderCommand>) {
        loop {
            let mut shutdown = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    DecoderCommand::LoadAndPlay(p) => {
                        // self.load 内部：成功才置 playing=true / paused=false；失败会显式压回 paused=true / playing=false。
                        // 🔴 这里绝不能再无条件 playing.store(true)，否则打开失败后会进入「无文件但播放态」。
                        self.load(&p);
                    }
                    DecoderCommand::Load(p) => self.load(&p),
                    DecoderCommand::LoadPaused(p) => self.load_paused(&p),
                    DecoderCommand::Pause => {
                        self.state.playing.store(false, Ordering::Release);
                        // 硬暂停：输出端立刻静音，不再消费 ring。
                        // 不等 ring 播完（那要一整秒），暂停要"按下就停"。
                        self.flags.paused.store(true, Ordering::Release);
                    }
                    DecoderCommand::Resume => self.resume(),
                    DecoderCommand::Seek(ms) => self.seek(ms),
                    DecoderCommand::SwapProducer {
                        producer,
                        out_rate,
                        out_channels,
                    } => {
                        self.swap_producer(producer, out_rate, out_channels);
                    }
                    // 兼容旧路径：仍走命令时写进共享原子量（正常拖动已改走 native_set_volume 直写）
                    DecoderCommand::Shutdown => {
                        shutdown = true;
                        break;
                    }
                }
            }
            if shutdown {
                return;
            }

            // 位置必须**每轮都刷新**，不能只在解码之后刷。
            // 之前只在 decode_one 成功后才 refresh，而 ring 一满解码就停了，
            // 位置也就停在原地 —— 表现是「有声音但进度条不动」或反过来。
            self.refresh_position();

            // 诊断：每 2 秒记一次 ring 水位。用来判断"解码在写但输出没读"
            // 还是"根本没人写"。只在播放态记录，避免暂停时刷屏。
            if self.state.playing.load(Ordering::Acquire) && self.file.is_some() {
                self.diag_tick = self.diag_tick.wrapping_add(1);
                // 每轮约 2-5ms，取 500 轮 ≈ 1-2 秒
                if self.diag_tick % 500 == 0 {
                    let slots = self.producer.slots();
                    crate::logger::log(&format!(
                        "水位: ring {}/{} 已用 · 位置 {}ms · 输出已送 {} 帧 · 基准 {}ms · 解码轮次 {}",
                        RING_CAPACITY - slots,
                        RING_CAPACITY,
                        self.state.position_ms.load(Ordering::Relaxed),
                        self.flags.frames_out.load(Ordering::Relaxed),
                        self.base_ms,
                        self.packets_done
                    ));
                }
            }

            if !self.state.playing.load(Ordering::Acquire) || self.file.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            }

            // 环形缓冲留出余量才继续解，否则等。
            //
            // 🔴 余量必须按**当前实际采样率和声道数**算，不能写死 8192：
            // 8192 个样本在 48k 立体声下是 85ms（够），
            // 但在 192k 立体声下只有 21ms —— 太浅，机器一抖就欠载。
            // 这里固定留 0.1 秒的余量：frames = out_rate * 0.1，再乘声道。
            let reserve = ((self.out_rate as usize / 10).max(512)) * self.out_channels.max(1);
            let ch = self.out_channels.max(1);

            // 🔴 预读上限：不许把 ring 填满，只保持 `PREFETCH_SEC` 秒的存量。
            //
            // 血泪案例（2026-12-12）：用户反馈「切换音效后要等 4 秒左右才生效」。
            //
            // 根因：EQ 和动态链是在**解码侧**应用的（本文件 process 调用），
            // 而解码线程的填充策略是「ring 不满就一直解」—— 于是 ring 长期
            // 存着将近一整圈已处理过的音频（日志实测 375360/384000）。
            // RING_CAPACITY = RING_FRAMES*8 是按 192kHz×8ch 预留的，
            // 在 48k 立体声下相当于 **8 秒**。
            // 用户改 EQ 参数只对「之后解码」的样本生效，
            // 已躺在 ring 里的 8 秒旧音频照旧播出 → 听感上要等 4 秒左右才变。
            //
            // 这和「音量拖动慢几秒」是同一类问题（当时把音量挪到输出侧解决）。
            // EQ/动态链有滤波器状态，不便搬输出侧，所以改限制预读深度：
            // 0.6 秒足够吸收机器抖动（比 0.1 秒余量深 6 倍），
            // 又把音效/参数变更的延迟从 ~8 秒压到 0.6 秒以内。
            // 🔴 2026-12-26 实测：开抖音电脑版/浏览器瞬间 CPU 尖峰仍能打穿 0.6s，
            //    提到 1.2 秒（12×0.1）加深余量；音效变更延迟仍 <1.2s，可接受。
            const PREFETCH_SEC: usize = 12; // × 0.1 秒
            let prefetch_max = (self.out_rate as usize / 10).max(512) * ch * PREFETCH_SEC;
            let used = RING_CAPACITY - self.producer.slots();
            if used >= prefetch_max {
                // 存量够了：让它播一会儿，别把 ring 灌满
                std::thread::sleep(std::time::Duration::from_millis(3));
                continue;
            }

            if self.producer.slots() < reserve {
                self.blocked_loops += 1;
                // 阻塞超过 3 秒记一次（3ms * 1000 ≈ 3 秒）
                if self.blocked_loops == 1000 {
                    crate::logger::log(&format!(
                        "⚠ 解码线程阻塞 3 秒：ring 剩余槽 {} / {}（输出端没在消费）",
                        self.producer.slots(),
                        RING_CAPACITY
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
                continue;
            }
            self.blocked_loops = 0;

            if !self.decode_one() {
                // 🔴 EOF 先把重采样器里剩的吐干净。
                // rubato 要攒满一个 chunk 才输出，末尾不足一块的输入
                // 加上滤波器延迟（约 25ms）都还在它内部 —— 不调 finish
                // 就会把每首歌的最后一点点砍掉，听起来是「结尾被切」。
                self.flush_resampler_tail();

                // 解到 EOF 了。但 ring 里还压着最多一整圈的音频（约 1 秒），
                // 必须等它**真的播完**再置 playing=false —— 否则：
                // ① 位置永远到不了 dur，前端"播完自动切歌"不触发；
                // ② 用户听到的是"歌还没放完就停了"。
                // G2：按 `TailDrain::still_playing` —— 用 queued
                // 是否真的在减少判断「尾音还在播」，paused 期间不计 stall
                // （用户暂停在末尾不该被判成播完），stall 上限 1.5s 防止
                // 设备悄悄掉了就永远卡在这里；总 3s 兜底保留。
                let tail_start = std::time::Instant::now();
                let mut progressed_at = tail_start;
                let mut last_queued = RING_CAPACITY - self.producer.slots();
                loop {
                    self.refresh_position();
                    if self.producer.is_abandoned() {
                        break;
                    }
                    let queued = RING_CAPACITY - self.producer.slots();
                    if queued == 0 {
                        break; // 真的播空了
                    }
                    let now = std::time::Instant::now();
                    let paused = self.flags.paused.load(Ordering::Acquire);
                    if paused {
                        // 暂停中：输出端不消费是预期行为，刷新进度时钟
                        progressed_at = now;
                    } else if queued < last_queued {
                        progressed_at = now;
                    }
                    last_queued = queued;
                    // stall 1.5s（非暂停且 queued 不降）/ 总 3s 兜底
                    if now.duration_since(progressed_at) >= std::time::Duration::from_millis(1500)
                        || now.duration_since(tail_start) >= std::time::Duration::from_millis(3000)
                    {
                        crate::logger::log(&format!(
                            "尾音等待超时: queued={queued} paused={paused} —— 按播完处理"
                        ));
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                self.refresh_position();
                self.state.playing.store(false, Ordering::Release);
                self.drained = true;
                self.ended.store(true, Ordering::Release);
                crate::logger::log("解码到结尾，尾音等待结束");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }

    /// 把重采样器缓冲里的尾巴写进 ring。
    ///
    /// 只在 EOF 调一次；写完把 resampler 置空，避免下一首歌误用旧状态。
    fn flush_resampler_tail(&mut self) {
        let Some(mut rs) = self.resampler.take() else {
            return;
        };
        let mut tail: Vec<f32> = Vec::new();
        if let Err(e) = rs.finish(&mut tail) {
            crate::logger::log(&format!("[重采样] 收尾失败: {e}"));
            return;
        }
        if tail.is_empty() {
            return;
        }
        // 尾巴也要过 EQ / 动态 / 声道映射，保证和正片一致
        let src_ch = self.file.as_ref().map(|f| f.src_channels).unwrap_or(1);
        self.pending.clear();
        self.map_channels(&tail, src_ch);
        // 音量不在这里乘：ring 有 1 秒缓冲，在这里乘会让拖动延迟 1 秒。
        // 统一在输出回调（output::fill_f32 / fill_i16）乘，按下即生效。
        let rate = self.out_rate as f32;
        self.eq
            .process(&mut self.pending, self.out_channels, rate, &self.eq_shared);
        self.dynamics
            .process(&mut self.pending, self.out_channels, rate, &self.dyn_params);
        if self.eq_shared.is_enabled() || self.dyn_params.any_active() {
            crate::audio::limiter::apply_soft_limiter(&mut self.pending);
        }

        let ch = self.out_channels.max(1);
        let mut written = 0usize;
        while written * ch < self.pending.len() {
            let Ok(chunk) = self.producer.write_chunk_uninit(self.pending.len() - written * ch)
            else {
                break;
            };
            let n = chunk.fill_from_iter(self.pending[written * ch..].iter().copied());
            written += n / ch;
        }
        self.written_frames += written as u64;
        crate::logger::log(&format!("[重采样] 收尾写出 {written} 帧"));
    }

    /// 用「真正播出去的样本数」更新位置，而不是「解到哪」。
    ///
    /// 解码线程最多领先输出一整圈 ring（约 1 秒），拿解码位置当播放位置会让
    /// 进度条超前 1 秒；拖动时 ring 里还压着旧位置的音频，听感上就像拖动没生效。
    ///
    /// `queued_frames` 来自 ring 的**生产端剩余空间**，也就是「还没被输出端取走」的量。
    /// 注意 flush 之后 `written_frames` 归零，但 ring 里可能还有被 flush 标记掉的
    /// 陈样本没被回调消费 —— 那时 `queued` 会大于 `written`，`saturating_sub` 会
    /// 把它压成 0，于是位置停在 base_ms 不动。这是对的：等回调把陈样本清光并
    /// 取走新样本，位置才开始前进。
    fn refresh_position(&mut self) {
        // 位置 = 基准 + (输出端累计帧数 − 本次基准起点时的帧数)
        //
        // 按 `decoded_position_ms`：输出线程每写一块就累加
        // `frames_out`，这里只做减法。不用「已写入 − ring 剩余」反推，
        // 那种算法在 flush/欠载/ring 环绕时会算错，表现为进度条跳或卡。
        let out = self.flags.frames_out.load(Ordering::Acquire);
        let played_frames = out.saturating_sub(self.frames_at_base);
        let pos_ms = self.base_ms + played_frames * 1000 / self.out_rate.max(1) as u64;
        let dur = self.state.duration_ms.load(Ordering::Relaxed);
        let clamped = if dur > 0 { pos_ms.min(dur) } else { pos_ms };
        self.state.position_ms.store(clamped, Ordering::Release);
        // G1：rate 也同步给现算路径（切换输出采样率时保持速度一致）
        self.state.out_rate.store(self.out_rate, Ordering::Relaxed);
    }

    /// 把位置基准锚到「当前输出计数」，之后的位置都从这里算。
    fn rebase(&mut self, base_ms: u64) {
        let frames = self.flags.frames_out.load(Ordering::Acquire);
        self.rebase_at(base_ms, frames);
    }

    /// 同 [`rebase`]，但由调用方**显式给出**基准帧数。
    ///
    /// 🔴 为什么需要这个变体（`SwapProducer` 必须用它）：
    ///
    /// 换流时 `base_ms` 和 `frames_at_base` 必须来自**同一个瞬间**。
    /// 如果用 `rebase()`，它会在内部重新读一次 `frames_out` ——
    /// 而新旧输出共用一个 `flags`，两次读之间新流可能已经写了几十帧，
    /// 于是「位置按旧帧数算、基准按新帧数记」，少算那几十帧。
    /// 只有几毫秒，但逻辑上不该有这种窗口，而且以后排查位置问题会被它误导。
    ///
    /// [`rebase`]: #method.rebase
    fn rebase_at(&mut self, base_ms: u64, frames: u64) {
        self.base_ms = base_ms;
        self.frames_at_base = frames;
        // G1：同步到 DecodeState，UI 现算位置用。原子写保证一致性。
        self.state.reset_clock(base_ms, frames, self.out_rate);
    }

    /// 把环形缓冲排空，并**等到真的空了**才返回。
    ///
    /// 按 `drain_ring_silent`：置 `drain_silent` 让输出线程在回调里
    /// 一次性 pop 干净并写静音，然后这边自旋等 `slots() == RING_CAPACITY`。
    ///
    /// 为什么必须同步等：异步丢（发个序号就返回）没法保证新样本不会被塞进
    /// 还没清干净的 ring 后面 —— 旧位置的尾巴照样会先播出去，用户感觉就是
    /// 「拖了没用」或「拖完又跳回原处」。回调一次约 10ms，500ms 足够，
    /// 超时也只是留一点残留，不会卡死。
    fn flush_ring(&mut self) {
        self.written_frames = 0;
        self.pending.clear();
        if self.producer.slots() == RING_CAPACITY {
            return;
        }
        self.flags.drain.store(true, Ordering::Release);
        let start = std::time::Instant::now();
        while self.producer.slots() < RING_CAPACITY
            && !self.producer.is_abandoned()
            && start.elapsed() < std::time::Duration::from_millis(500)
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.flags.drain.store(false, Ordering::Release);
    }

    fn load(&mut self, path: &Path) {
        // 切歌就进入播放态：Load 的语义是「放这首」，不是「准备这首」。
        // 少了这一句，上层若只发 Load 不发 Resume，就会一直静音。
        self.flags.paused.store(false, Ordering::Release);
        self.state.playing.store(true, Ordering::Release);
        self.ended.store(false, Ordering::Release);
        self.spectrum.reset();
        self.pending.clear();
        self.resampler = None;
        self.samples_played = 0;
        self.drained = false;
        self.written_frames = 0;
        self.packets_done = 0;
        // 🔴 G1：切歌**第一时间**原子重置位置时钟（早于 flush_ring / open_file）。
        // 基准帧数取当前 frames_out，而不是 0 —— 否则 flush 期间输出端继续
        // 累加旧帧，现算位置会瞬间冲到很大。原代码这里写 frames_at_base=0
        // 是半个 bug（靠后面 rebase 才纠正），独占下这个窗口被放大。
        let now_frames = self.flags.frames_out.load(Ordering::Acquire);
        self.frames_at_base = now_frames;
        self.state.reset_clock(0, now_frames, self.out_rate);
        self.flush_ring();

        match open_file(path) {
            Ok(f) => {
                self.state.source_rate.store(f.src_rate, Ordering::Release);
                self.state
                    .source_channels
                    .store(f.src_channels as u16, Ordering::Release);
                let dur_ms = if f.src_rate > 0 && f.total_frames > 0 {
                    (f.total_frames as f64 * 1000.0 / f.src_rate as f64) as u64
                } else {
                    0
                };
                self.state.duration_ms.store(dur_ms, Ordering::Release);
                self.resampler = build_resampler(f.src_rate, self.out_rate, f.src_channels);
                *self.state.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                crate::logger::log(&format!(
                    "解码装载: {} · {}Hz {}ch · {} 帧",
                    path.display(), f.src_rate, f.src_channels, f.total_frames
                ));
                self.file = Some(f);
                self.eq.reset_states();
                // 位置基准锚在"此刻输出端已播出的帧数"，新歌从 0 开始算
                self.rebase(0);
            }
            Err(e) => {
                crate::logger::log(&format!("解码装载失败: {} · {e}", path.display()));
                *self.state.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                self.file = None;
                // 🔴 打开失败必须立即压回硬暂停 + 非播放态：
                //    否则 paused=false 会让独占/共享输出处于「非暂停但 ring 永远空」状态，
                //    独占循环只写小块静音时会把 WASAPI 缓冲里残留的旧曲 PCM 循环播成电流杂音。
                self.flags.paused.store(true, Ordering::Release);
                self.state.playing.store(false, Ordering::Release);
                self.ended.store(false, Ordering::Release);
                self.drained = true;
            }
        }
    }

    /// 装载文件但保持暂停（异率重建期间用户点了暂停时使用）。
    /// `load()` 会无条件置 playing=true / paused=false，这里显式压回暂停态。
    fn load_paused(&mut self, path: &Path) {
        self.load(path);
        self.flags.paused.store(true, Ordering::Release);
        self.state.playing.store(false, Ordering::Release);
    }

    /// 恢复播放：普通暂停解除静音；若已自然播完（`drained=true`），从头重新起播。
    /// 旧实现在 `drained` 时静默忽略 Resume，导致「顺序播完最后一首 / 手动停在该曲末尾后，
    /// 再按播放键完全没反应」（前端 `toggle` 在引擎就绪时走的是 `play()` 而非重新 `playFile`）。
    fn resume(&mut self) {
        if self.file.is_none() {
            // 🔴 铁律：没有成功装载任何文件时，Resume 绝不解除硬暂停（杜绝空解码器进入非暂停输出态）
            self.flags.paused.store(true, Ordering::Release);
            self.state.playing.store(false, Ordering::Release);
            return;
        }
        if self.drained {
            if self.file.is_some() {
                crate::logger::log("已自然播完（drained），收到 Resume 从头重新起播");
                self.seek(0);
            }
            return;
        }
        self.flags.paused.store(false, Ordering::Release);
        self.state.playing.store(true, Ordering::Release);
    }

    fn seek(&mut self, ms: u64) {
        self.drained = false;
        if self.file.is_none() {
            // 还没装载文件：先把位置记住，等 Load 之后从这儿开始
            let now_frames = self.flags.frames_out.load(Ordering::Acquire);
            self.base_ms = ms;
            self.frames_at_base = now_frames;
            self.state.reset_clock(ms, now_frames, self.out_rate);
            return;
        }
        let target = self.seek_reader(ms).unwrap_or(ms);
        // 先排空（同步等，见 flush_ring），**再**设基准。
        self.flush_ring();
        self.rebase(target);
        self.written_frames = 0;

        crate::logger::log(&format!("seek → {target}ms (请求 {ms}ms)"));
        // seek 相当于重新开始播
        self.flags.paused.store(false, Ordering::Release);
        self.state.playing.store(true, Ordering::Release);
        self.ended.store(false, Ordering::Release);
    }

    /// 只移动解码器读头并清 DSP/重采样历史，**不改** ring、位置时钟或暂停/播放标志。
    /// 返回解码器实际落点毫秒数。
    fn seek_reader(&mut self, ms: u64) -> Option<u64> {
        self.drained = false;
        let file = self.file.as_mut()?;
        let track_id = file.track_id;
        let src_rate = file.src_rate;

        // 先按时间 seek；容器不支持按时间 seek 时退回时间戳（统一用秒+纳秒）
        let mut landed: Option<u64> = None;
        if let Ok(seeked) = file.reader.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time: Time::try_new((ms / 1000) as i64, ((ms % 1000) * 1_000_000) as u32)
                    .unwrap_or(Time::MAX),
                track_id: Some(track_id),
            },
        ) {
            landed = Some(if src_rate > 0 {
                (seeked.actual_ts.get().max(0) as u64) * 1000 / src_rate as u64
            } else {
                ms
            });
        } else if let Ok(seeked) = file.reader.seek(
            SeekMode::Accurate,
            SeekTo::Timestamp {
                ts: symphonia::core::units::Timestamp::new(
                    (ms as i64) * src_rate.max(1) as i64 / 1000,
                ),
                track_id,
            },
        ) {
            landed = Some(if src_rate > 0 {
                (seeked.actual_ts.get().max(0) as u64) * 1000 / src_rate as u64
            } else {
                ms
            });
        }

        let target = landed.unwrap_or(ms);
        self.eq.reset_states();
        self.dynamics.reset();
        self.spectrum.discard_pending();
        if let Some(rs) = self.resampler.as_mut() {
            rs.reset();
        }
        Some(target)
    }

    /// 切换输出流后换 producer，并按新流**实际**格式更新解码端。
    ///
    /// 必须处理的四件事（缺一不可）：
    /// 1. **先算位置再换参数**：用旧 `out_rate` 与旧基准算出当前实际听到的毫秒数 `cur_ms`；
    /// 2. **更新采样率与声道数**：`self.out_rate` / `self.out_channels` 同步成新流实际值，
    ///    否则声道映射与 `exclusive` 每帧 pop 数不一致会错帧，采样率不一致会变速变调；
    /// 3. **重建重采样器与动态链**：按新 `out_rate` 重新建 resampler、按新 rate 重建动态链，
    ///    并把解码读头 seek 回 `cur_ms`（旧 ring 里预读未播的样本随旧流作废，不 seek 会跳掉这段）；
    /// 4. **保持暂停状态**：切换期间用户若处于暂停，不能把 `flags.paused` 清掉或强行 `playing=true`。
    fn swap_producer(
        &mut self,
        new_producer: Producer<f32>,
        out_rate: u32,
        out_channels: usize,
    ) {
        let was_paused = self.flags.paused.load(Ordering::Acquire);
        let frames_before = self.flags.frames_out.load(Ordering::Acquire);
        let played = frames_before.saturating_sub(self.frames_at_base);
        let mut cur_ms = self.base_ms + played * 1000 / self.out_rate.max(1) as u64;
        let dur = self.state.duration_ms.load(Ordering::Relaxed);
        if dur > 0 {
            cur_ms = cur_ms.min(dur);
        }

        let old_rate = self.out_rate;
        let old_ch = self.out_channels;
        self.producer = new_producer;
        self.pending.clear();
        self.written_frames = 0;
        self.out_rate = out_rate.max(1);
        self.out_channels = out_channels.clamp(1, 8);
        // 重采样与动态链都按新输出采样率重建（混响梳状延迟长度也随 rate 变）
        self.dynamics = DynamicsProcessor::new(self.out_rate as f32);
        self.eq.reset_states();
        self.spectrum.reset();

        if self.file.is_some() {
            let target = self.seek_reader(cur_ms).unwrap_or(cur_ms);
            if let Some(f) = self.file.as_ref() {
                self.resampler = build_resampler(f.src_rate, self.out_rate, f.src_channels);
            }
            cur_ms = target;
        }

        // 在新 ring 即将开始写入前读取最新 frames_out 做基准，保证时钟与首批新样本对齐
        let frames_now = self.flags.frames_out.load(Ordering::Acquire);
        self.rebase_at(cur_ms, frames_now);

        if was_paused {
            self.flags.paused.store(true, Ordering::Release);
            self.state.playing.store(false, Ordering::Release);
        }

        crate::logger::log(&format!(
            "解码线程：已换 ring producer（{old_rate}Hz {old_ch}ch → {}Hz {}ch）· 位置续在 {cur_ms}ms · 暂停保持={was_paused}",
            self.out_rate, self.out_channels
        ));
    }

    /// 解一个数据包，处理后写进环形缓冲。返回 false 表示文件结束。
    fn decode_one(&mut self) -> bool {
        let Some(file) = self.file.as_mut() else {
            return false;
        };

        let decoded = loop {
            let packet = match file.reader.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return false,
                Err(SymphoniaError::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return false;
                }
                Err(_) => return false,
            };
            if packet.track_id != file.track_id {
                continue;
            }
            match file.decoder.decode(&packet) {
                Ok(d) => break d,
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(_) => return false,
            }
        };

        let frames = decoded.frames();
        let src_ch = file.src_channels;
        if frames == 0 {
            return true;
        }

        // 平面 → 交错：0.6 提供官方转换，内部按样本类型分派
        let mut interleaved: Vec<f32> = Vec::with_capacity(frames * src_ch);
        decoded.copy_to_vec_interleaved(&mut interleaved);

        // 重采样（不一致时才有）
        let staged;
        let src_samples: &[f32] = if let Some(rs) = self.resampler.as_mut() {
            let mut out = Vec::with_capacity(frames * src_ch);
            if let Err(e) = rs.process(&interleaved, &mut out) {
                crate::logger::log(&format!("[重采样] 处理失败: {e}"));
            }
            staged = out;
            &staged
        } else {
            &interleaved
        };
        if src_samples.is_empty() {
            return true;
        }

        // 声道映射到输出声道数
        self.pending.clear();
        self.map_channels(src_samples, src_ch);

        // 音量不在这里乘（见上方说明）—— 统一由输出回调处理。

        // —— EQ 在解码线程做，回调线程里一次都不算
        let rate = self.out_rate as f32;
        self.eq
            .process(&mut self.pending, self.out_channels, rate, &self.eq_shared);
        // 动态处理链紧跟在 EQ 之后：EQ 只改频响，这一级才改动态
        self.dynamics
            .process(&mut self.pending, self.out_channels, rate, &self.dyn_params);
        // 末端软限幅兜底瞬态尖峰；标准旁路（EQ关 + 动态链全关）完全跳过，保持比特完美
        if self.eq_shared.is_enabled() || self.dyn_params.any_active() {
            crate::audio::limiter::apply_soft_limiter(&mut self.pending);
        }

        // —— 频谱拿的是 EQ 之后的样本
        let queued_samples =
            (RING_CAPACITY - self.producer.slots()) as u64;
        let on_spectrum = &mut self.on_spectrum;
        let enabled = self.spectrum_on.clone();
        self.spectrum.feed(
            &self.pending,
            self.out_channels,
            rate,
            queued_samples,
            &enabled,
            |bands, delay| on_spectrum(bands, delay),
        );

        // 写进环形缓冲
        let ch = self.out_channels.max(1);
        let mut frames_written = 0usize;
        while frames_written * ch < self.pending.len() {
            let remain = self.pending.len() - frames_written * ch;
            let Ok(chunk) = self.producer.write_chunk_uninit(remain) else {
                break;
            };
            let n = chunk.fill_from_iter(self.pending[frames_written * ch..].iter().copied());
            frames_written += n / ch;
        }
        self.written_frames += frames_written as u64;
        self.refresh_position();
        // 前几个包记一次，确认解码线程确实在跑
        self.packets_done += 1;
        if self.packets_done <= 3 {
            crate::logger::log(&format!(
                "解码推进 #{}({} 帧写入, 累计 {} 帧, 位置 {}ms, ring 剩余 {} 槽)",
                self.packets_done,
                frames_written,
                self.written_frames,
                self.state.position_ms.load(Ordering::Relaxed),
                self.producer.slots()
            ));
        }
        true
    }

    fn map_channels(&mut self, samples: &[f32], src_channels: usize) {
        let dst = self.out_channels;
        if src_channels == dst {
            self.pending.extend_from_slice(samples);
            return;
        }
        if src_channels == 1 && dst == 2 {
            for s in samples {
                self.pending.push(*s);
                if dst >= 2 {
                    self.pending.push(*s);
                }
            }
            return;
        }
        for frame in samples.chunks_exact(src_channels.max(1)) {
            for ch in 0..dst {
                let src = if ch < src_channels { ch } else { src_channels - 1 };
                self.pending.push(frame[src]);
            }
        }
    }
}

/// 按源率/输出率创建重采样器：相等则 None（直通）；创建失败记日志并回退直通。
fn build_resampler(src_rate: u32, out_rate: u32, src_channels: usize) -> Option<Resampler> {
    if src_rate == 0 || out_rate == 0 || src_rate == out_rate {
        return None;
    }
    match Resampler::new(src_rate, out_rate, src_channels) {
        Ok(r) => Some(r),
        Err(e) => {
            crate::logger::log(&format!("[重采样] {e}，本曲按源采样率直通"));
            None
        }
    }
}

/// 以共享读/写/删除（含重命名）方式打开音频文件。
///
/// Windows 下 Rust 默认 `File::open` 只带 `FILE_SHARE_READ | FILE_SHARE_WRITE`，
/// 不带 `FILE_SHARE_DELETE`。解码器在装载后会一直持有该句柄直到下一首或退出，
/// 导致用户在「编辑歌曲信息」里给当前正在播/暂停的歌改文件名时 `fs::rename` 报拒绝访问。
/// 加上 `FILE_SHARE_DELETE` 后，同目录重命名（只改目录项）不中断当前句柄继续读取数据，播放无感。
fn open_audio_file(path: &Path) -> std::io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ (0x1) | FILE_SHARE_WRITE (0x2) | FILE_SHARE_DELETE (0x4)
        opts.share_mode(0x1 | 0x2 | 0x4);
    }
    opts.open(path)
}

fn open_file(path: &Path) -> Result<LoadedFile, String> {
    let file = open_audio_file(path).map_err(|e| format!("打开文件失败: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let reader = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| format!("无法识别音频格式: {e}"))?;

    let track = reader
        .default_track(TrackType::Audio)
        .ok_or_else(|| "文件里没有可播放的音轨".to_string())?
        .clone();
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio().cloned())
        .ok_or_else(|| "音轨缺少音频解码参数".to_string())?;

    let src_rate = params.sample_rate.unwrap_or(44_100);
    let channels = params.channels.clone().unwrap_or(Channels::Discrete(2));
    let src_channels = channels.count().max(1);

    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| format!("无法创建解码器: {e}"))?;

    // 时长：优先用容器的 timebase，其次用帧数
    let total_frames = track.num_frames.unwrap_or(0);
    let duration_frames = match (track.duration, track.time_base) {
        (Some(d), Some(tb)) => tb
            .calc_duration(d)
            .map(|t| {
                let ms = t.as_millis().max(0) as u64;
                ms * src_rate as u64 / 1000
            })
            .unwrap_or(0),
        _ => 0,
    };
    let frames = if total_frames > 0 { total_frames } else { duration_frames };

    Ok(LoadedFile {
        reader,
        decoder,
        track_id,
        src_rate,
        src_channels,
        total_frames: frames,
    })
}

/// 建一对环形缓冲（生产者给解码线程，消费者给输出线程）
pub fn ring_pair() -> (Producer<f32>, Consumer<f32>) {
    RingBuffer::<f32>::new(RING_CAPACITY)
}

// ---------------------------------------------------------------- 能量包络
//
// 用途：给「长音涟漪」判断哪个字在拖长音。
//
// 为什么需要它：普通 LRC 每行只有一个起始时间，界面只能假设「整行按字数平均唱」。
// 可真实演唱里常见的形态是「一个字拖三秒、其余字几个字带过」，
// 平均下来每字不到 0.7 秒，长音判定就永远不成立 —— 动效等于没有。
//
// 能量包络是判定"这一小段时间里有没有人声在持续"的最直接依据：
// 拖长音 = 连续若干帧都有能量，且能量不衰减。

/// 能量包络的时间粒度（毫秒）。50ms 对人耳足够细，10 分钟的歌约 12000 个点。
pub const ENVELOPE_STEP_MS: u64 = 50;

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnergyEnvelope {
    /// 每 50ms 一个 RMS 值（0..1），下标 i 对应时间 i*50ms
    pub rms: Vec<f32>,
    /// 全长（毫秒），用来对齐界面时间轴
    pub duration_ms: u64,
    /// 采样粒度
    pub step_ms: u64,
}

/// 分析整首歌曲的能量包络。
///
/// 这是**离线**分析（不依赖播放状态），可以在歌单选中时就跑一遍。
/// 解码成本与播放一次相同（现代 CPU 上 4 分钟的 mp3 约 0.3-0.8 秒）。
pub fn energy_envelope(path: &Path) -> Result<EnergyEnvelope, String> {
    let mut file = open_file(path)?;
    let src_rate = file.src_rate.max(1) as u64;
    let ch = file.src_channels.max(1);
    // 每个包络格子覆盖多少帧
    let frames_per_bucket = (src_rate * ENVELOPE_STEP_MS / 1000).max(1);

    let mut rms: Vec<f32> = Vec::new();
    // 当前格子内的平方和与样本数
    let mut acc: f64 = 0.0;
    let mut cnt: u64 = 0;
    let mut total_frames: u64 = 0;

    loop {
        let packet = match file.reader.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymphoniaError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break
            }
            Err(_) => break,
        };
        if packet.track_id != file.track_id {
            continue;
        }
        let decoded = match file.decoder.decode(&packet) {
            Ok(d) => d,
            // 坏包跳过，不要因为一个包失败就放弃整首
            Err(_) => continue,
        };
        let frames = decoded.frames();
        if frames == 0 {
            continue;
        }
        // 与播放路径同一条转换：交错 f32，避免自己判断采样格式
        let mut inter: Vec<f32> = Vec::with_capacity(frames * ch);
        decoded.copy_to_vec_interleaved(&mut inter);
        // 整包先算一次平方和（不逐帧切块），再按帧数折算到各个包络格子。
        //
        // 之前是「逐帧 × 逐声道」双重循环里做 f64 转换 + 累加，
        // 一首 3 分钟的歌要 5 秒。改成对整片 f32 做 f32 累加
        // （自动向量化），只在跨格子边界处拆分，快一个数量级。
        let per_frame_norm = 1.0f32 / ch as f32;
        let mut cursor = 0usize;
        while cursor < frames {
            // 当前格还剩多少帧
            let room = (frames_per_bucket - cnt) as usize;
            let take = room.min(frames - cursor);
            let start = cursor * ch;
            let end = (cursor + take) * ch;
            let mut sum = 0f32;
            for v in &inter[start..end] {
                sum += v * v;
            }
            acc += (sum * per_frame_norm) as f64;
            cnt += take as u64;
            total_frames += take as u64;
            cursor += take;
            if cnt >= frames_per_bucket {
                rms.push((acc / cnt as f64).sqrt() as f32);
                acc = 0.0;
                cnt = 0;
            }
        }
    }
    // 收尾的零头也算一格
    if cnt > 0 {
        rms.push((acc / cnt as f64).sqrt() as f32);
    }

    Ok(EnergyEnvelope {
        duration_ms: total_frames * 1000 / src_rate,
        step_ms: ENVELOPE_STEP_MS,
        rms,
    })
}

pub fn duration_ms_of(path: &Path) -> Option<u64> {
    let f = open_file(path).ok()?;
    if f.src_rate == 0 || f.total_frames == 0 {
        return None;
    }
    Some((f.total_frames as f64 * 1000.0 / f.src_rate as f64) as u64)
}

/// 只读容器头拿到源采样率（Hz）。
///
/// 切歌时要靠它判断需不需要重建输出流：独占模式下设备必须按源采样率开流，
/// 否则就是一次重采样，比特完美立刻失效。
pub fn sample_rate_of(path: &Path) -> Option<u32> {
    let f = open_file(path).ok()?;
    if f.src_rate == 0 {
        None
    } else {
        Some(f.src_rate)
    }
}

#[cfg(test)]
mod live_position_tests {
    //! G1：位置读时现算的回归测试。
    //! 核心保证：切歌/seek 时 reset_clock 之后，即使缓存的 position_ms
    //! 还是上一首的末尾值，UI 读到的 live_position_ms 也必须是新基准。
    use super::*;

    #[test]
    fn reset_clock_makes_position_zero_immediately() {
        let s = DecodeState::default();
        // 模拟上一首播完：缓存位置被钉在末尾
        s.position_ms.store(200_000, Ordering::Relaxed);
        s.duration_ms.store(200_000, Ordering::Relaxed);
        // 切歌：原子重置时钟（frames_at_base = 当前输出帧数）
        s.reset_clock(0, 96_000, 48_000);
        // UI 现算：输出端此后又播了 24000 帧 = 500ms
        assert_eq!(s.live_position_ms(96_000), 0);
        assert_eq!(s.live_position_ms(120_000), 500);
    }

    #[test]
    fn stale_cached_position_is_ignored() {
        let s = DecodeState::default();
        s.reset_clock(0, 1000, 48_000);
        // 缓存值被旧 refresh 写脏，也不能影响 UI 现算
        s.position_ms.store(999_999, Ordering::Relaxed);
        assert_eq!(s.live_position_ms(1000), 0);
    }

    #[test]
    fn seek_base_is_honored_and_clamped_to_duration() {
        let s = DecodeState::default();
        s.duration_ms.store(180_000, Ordering::Relaxed);
        s.reset_clock(90_000, 500, 48_000);
        assert_eq!(s.live_position_ms(500), 90_000);
        // 48k 下再播 48000 帧 = 1000ms
        assert_eq!(s.live_position_ms(48_500), 91_000);
        // 基准 90s + 再播 10s = 100s，未超时长
        assert_eq!(s.live_position_ms(500 + 48_000 * 10), 100_000);
        // 基准 90s + 再播 200s 才超过 180s 时长 → clamp
        assert_eq!(s.live_position_ms(500 + 48_000 * 200), 180_000);
    }
}

#[cfg(test)]
mod resampler_tests {
    //! 重采样测试矩阵：覆盖本项目实际用到的采样率组合，
    //! 含 192k / 96k 等场景。
    //!
    //! 🔴 为什么要跑矩阵而不是只测 48k→192k：
    //! rubato 的 FFT 窗口长度由 (src, dst) 的最大公约数决定，
    //! 某些采样率组合下窗口会是好几个 chunk 长 ——
    //! 那种情况下 `finish` 的补零次数不够就取不到尾巴（这里踩过）。
    //! 只测一个组合发现不了这类问题。
    use super::Resampler;

    fn delay_of(r: &Resampler) -> Option<usize> {
        use rubato::Resampler as _;
        match r {
            Resampler::Passthrough => None,
            Resampler::Fft { inner, .. } => Some(inner.output_delay()),
        }
    }

    fn sine(n: usize, freq: f64) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64).sin() as f32)
            .collect()
    }

    /// 曲尾必须补齐到「理论长度 + 滤波器延迟」，且不能多。
    /// 覆盖本机可能遇到的采样率组合（含 192k / 96k / 88.2k）。
    #[test]
    fn finish_reaches_track_length_at_every_rate_pair() {
        let channels = 2;
        let rates = [
            44_100_u32, 48_000, 88_200, 96_000, 176_400, 192_000,
        ];
        for &src in &rates {
            for &dst in &rates {
                if src == dst {
                    continue; // 直通另测
                }
                // 块长取「不足一块」和「正好一秒」两种
                for frames in [1_024_usize, src as usize] {
                    let mut r = Resampler::new(src, dst, channels).expect("ctor");
                    let Some(delay) = delay_of(&r) else {
                        panic!("{src}=={dst} 不该是直通")
                    };
                    let mut out = Vec::new();
                    r.process(&vec![0.25_f32; frames * channels], &mut out)
                        .expect("process");
                    r.finish(&mut out).expect("finish");

                    let length = (frames as u64 * u64::from(dst) + u64::from(src) / 2)
                        / u64::from(src);
                    assert_eq!(
                        out.len() / channels,
                        delay + length as usize,
                        "{src}Hz → {dst}Hz · {frames} 帧"
                    );
                }
            }
        }
    }

    /// 任意采样率组合下，输出总量都要≈ 输入 × dst/src
    /// （允许差一个未 flush 的 chunk）
    #[test]
    fn output_amount_is_proportional_at_every_rate_pair() {
        let channels = 2;
        for (src, dst) in [
            (44_100_u32, 48_000u32),
            (48_000, 44_100),
            (48_000, 96_000),
            (48_000, 192_000),
            (96_000, 192_000),
            (192_000, 48_000),
            (88_200, 48_000),
            (48_000, 88_200),
        ] {
            let mut r = Resampler::new(src, dst, channels).expect("ctor");
            let total = src as usize; // 1 秒
            let mut out = Vec::new();
            let mut fed = 0;
            while fed < total {
                let take = 4_096.min(total - fed);
                r.process(&vec![0.0; take * channels], &mut out)
                    .expect("process");
                fed += take;
            }
            let expect = total * dst as usize / src as usize;
            let got = out.len() / channels;
            let diff = (got as i64 - expect as i64).abs();
            // 容差 = 一个未 flush 的 chunk 换算到目标采样率后的帧数。
            // 流式重采样器总会有「最后不足一块的输入还压在内部」，
            // 这是正常行为；`finish()` 才是把它取出来的手段（另有测试把关）。
            // rubato 在 FixedSync::Input 下内部可能压着 1~2 个 chunk
            // （降采样时窗口更长），所以按 2 块算。
            let chunk_out = (2 * 1_024u64 * dst as u64 / src as u64) as i64 + 64;
            assert!(
                diff < chunk_out,
                "{src}→{dst}: 期望 ≈{expect} 帧，实际 {got}（差 {diff}，容忍 {chunk_out}）"
            );
        }
    }

    /// 48k→192k（用户实测场景）比例必须≈4.0
    #[test]
    fn upsample_48k_to_192k_is_four_times() {
        let mut r = Resampler::new(48_000, 192_000, 1).expect("ctor");
        let input = sine(48_000, 0.01);
        let mut out = Vec::new();
        for c in input.chunks(1_152) {
            r.process(c, &mut out).expect("process");
        }
        let before = out.len();
        r.finish(&mut out).expect("finish");
        let expect = 192_000;
        assert!(
            (out.len() as i64 - expect as i64).abs() < 2_000,
            "1 秒 48k → 应≈{expect} 帧，实际 {}（finish 前 {before}）",
            out.len()
        );
    }

    /// 🔴 核心质量指标：各采样率组合下，正弦的中段保真度。
    ///
    /// 做法：喂一段纯正弦，取输出中段（跳过滤波器过渡），
    /// 用**最小二乘拟合同频正弦**求残余，算 SNR。
    /// 这样不依赖相位对齐（rubato 有滤波器延迟且随比例变化），
    /// 也不会被 finish 喂零的尾部干扰。
    ///
    /// 线性插值在同一指标下只有 ~29dB —— 就是「吐词不清」的根因。
    #[test]
    fn preserves_high_frequencies_at_every_rate_pair() {
        // 一律取 4.8kHz 附近的相对频率，避免不同采样率下扫到 Nyquist 外
        for (src, dst) in [
            (48_000_u32, 192_000u32),
            (48_000, 96_000),
            (44_100, 192_000),
            (96_000, 192_000),
            (192_000, 48_000),
            (48_000, 44_100),
        ] {
            // 源侧归一化频率：取 min(0.1, 0.4×目标Nyquist/源)，保证不混叠
            let f_src = {
                let lim = 0.4 * (dst as f64 / 2.0) / (src as f64);
                (0.1f64).min(lim)
            };
            let mut r = Resampler::new(src, dst, 1).expect("ctor");
            // 输入按源率取 1 秒，保证降采样后也有 5 万帧以上可测
            let input = sine(src as usize, f_src);
            let mut out = Vec::new();
            for c in input.chunks(1_152) {
                r.process(c, &mut out).expect("process");
            }
            r.finish(&mut out).expect("finish");

            // 输出侧该频率的归一化值
            let ratio = dst as f64 / src as f64;
            let f_out = f_src / ratio;

            // 取中段，用最小二乘拟合 A·sin + B·cos，残余即失真
            let from = out.len() / 3;
            let to = out.len().saturating_sub(2_000);
            assert!(to > from + 4_000, "{src}→{dst}: 输出太短（{}）", out.len());
            let (mut ss, mut cc, mut sc_) = (0f64, 0f64, 0f64);
            let (mut xs, mut xc) = (0f64, 0f64);
            for (i, &sample) in out.iter().enumerate().take(to).skip(from) {
                let ph = 2.0 * std::f64::consts::PI * f_out * i as f64;
                let (s_, c_) = (ph.sin(), ph.cos());
                let x = sample as f64;
                ss += s_ * s_;
                cc += c_ * c_;
                sc_ += s_ * c_;
                xs += x * s_;
                xc += x * c_;
            }
            let det = ss * cc - sc_ * sc_;
            let (a, b) = (
                (xs * cc - xc * sc_) / det,
                (xc * ss - xs * sc_) / det,
            );
            let (mut sig, mut err) = (0f64, 0f64);
            for (i, &sample) in out.iter().enumerate().take(to).skip(from) {
                let ph = 2.0 * std::f64::consts::PI * f_out * i as f64;
                let fit = a * ph.sin() + b * ph.cos();
                let x = sample as f64;
                sig += fit * fit;
                err += (x - fit) * (x - fit);
            }
            let snr = 10.0 * (sig / err.max(1e-30)).log10();
            assert!(
                snr > 80.0,
                "{src}→{dst} 在 {:.1}kHz 处 SNR 应 >80dB（线性插值只有 29dB），实际 {snr:.1}dB",
                f_src * src as f64 / 1000.0
            );
        }
    }

    /// 降采样不能产生混叠：超过目标 Nyquist 的分量必须被压掉
    #[test]
    fn downsampling_suppresses_aliasing() {
        // 源 192k，目标 48k → Nyquist 24kHz。
        // 喂 30kHz 正弦（超过目标 Nyquist），输出里不该有能量。
        let mut r = Resampler::new(192_000, 48_000, 1).expect("ctor");
        let input = sine(19_200, 30_000.0 / 192_000.0);
        let mut out = Vec::new();
        for c in input.chunks(1_152) {
            r.process(c, &mut out).expect("process");
        }
        // 取中段算 RMS，应该接近 0（被抗混叠滤掉）
        let seg = &out[4_000..out.len().min(12_000)];
        let rms = (seg.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>()
            / seg.len() as f64)
            .sqrt();
        let rms_db = 20.0 * rms.max(1e-12).log10();
        assert!(
            rms_db < -60.0,
            "30kHz 分量应被压到 -60dB 以下，实际 {rms_db:.1}dB"
        );
    }

    /// 采样率一致必须是零改动直通（比特完美）
    #[test]
    fn passthrough_returns_input_unchanged() {
        let mut r = Resampler::new(48_000, 48_000, 2).expect("ctor");
        assert!(matches!(r, Resampler::Passthrough));
        let input = vec![0.1f32, 0.2, 0.3, 0.4, 0.5, 0.6];
        let mut out = Vec::new();
        r.process(&input, &mut out).expect("process");
        assert_eq!(out, input, "同率必须逐样本相同");
    }

    /// reset 之后旧位置的声音不能漏出来
    #[test]
    fn reset_forgets_the_old_position() {
        let mut r = Resampler::new(48_000, 192_000, 2).expect("ctor");
        let mut out = Vec::new();
        r.process(&vec![0.5f32; 4_000 * 2], &mut out).expect("process");

        r.reset();
        out.clear();
        r.process(&vec![0.0f32; 4_000 * 2], &mut out).expect("process");
        r.finish(&mut out).expect("finish");

        let loudest = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(loudest < 1e-3, "旧电平泄漏了: {loudest}");
    }

    /// 什么都没喂时 finish 不能凭空造数据
    #[test]
    fn finish_with_nothing_given_adds_nothing() {
        let mut r = Resampler::new(48_000, 192_000, 2).expect("ctor");
        let mut out = Vec::new();
        r.finish(&mut out).expect("finish");
        assert!(out.is_empty());
    }

    /// 🔴 ring 容量必须在高采样率下仍有足够余量。
    /// 之前写死 `48_000 * 2`，192k 立体声只剩 0.125 秒 —— 一忙就欠载。
    /// 这条按「最高可能配置」验算，防止有人把容量改小。
    #[test]
    fn ring_capacity_has_headroom_at_high_rates() {
        // 192kHz × 2 声道，要求至少 0.5 秒
        let samples_per_sec = 192_000 * 2;
        let secs = super::RING_CAPACITY as f64 / samples_per_sec as f64;
        assert!(
            secs >= 0.5,
            "192k 立体声下 ring 只有 {secs:.3} 秒，至少要 0.5 秒"
        );
        // 48k 立体声下不应过分冗余（超过 10 秒说明白烧内存）
        let secs48 = super::RING_CAPACITY as f64 / (48_000.0 * 2.0);
        assert!(secs48 <= 10.0, "48k 下 ring 有 {secs48:.1} 秒，太浪费");
    }

    /// 直通的 finish 也不能动数据
    #[test]
    fn finish_on_passthrough_adds_nothing() {
        let mut r = Resampler::new(44_100, 44_100, 2).expect("ctor");
        let mut out = vec![0.1f32, 0.2];
        r.finish(&mut out).expect("finish");
        assert_eq!(out, [0.1, 0.2]);
    }
}

#[cfg(test)]
mod swap_producer_tests {
    //! 切输出（独占↔共享）时位置必须**续上**，不能归零。
    //!
    //! 回归背景（2026-12-12，用户报告「开关独占时正在播的歌会从头播」）：
    //! `SwapProducer` 分支只更新了 `frames_at_base`，没更新 `base_ms`，
    //! 于是位置 = 0 + (frames_out − 新基准)/rate = 从 0 重新算。
    //! 下面用「位置公式」直接验证修复前后的差异，不依赖音频设备。

    use super::*;
    use std::sync::atomic::Ordering;

    /// 位置公式（与 `refresh_position` / `live_position_ms` 一致）
    fn pos(base_ms: u64, frames_out: u64, frames_at_base: u64, rate: u64) -> u64 {
        base_ms + frames_out.saturating_sub(frames_at_base) * 1000 / rate
    }

    #[test]
    fn bug_reproducer_without_base_ms_update() {
        // 旧代码的错误行为：只换 frames_at_base，base_ms 保持旧值
        let rate = 48_000;
        let old_base_ms = 0; // 从没 seek 过
        let old_frames_at_base = 35_027_891;
        let frames_now = 44_409_971; // 播到 195460ms

        let before = pos(old_base_ms, frames_now, old_frames_at_base, rate);
        assert_eq!(before, 195_460, "切之前应在 3:15");

        // 旧实现：frames_at_base 换成 frames_now，base_ms 不动
        let after_bug = pos(old_base_ms, frames_now, frames_now, rate);
        assert_eq!(after_bug, 0, "旧实现位置归零 —— 这就是用户看到的「从头播」");

        // 再过 1.33 秒，旧实现读到 1330ms（与真实日志一致）
        let later = frames_now + (rate * 1330 / 1000);
        assert_eq!(pos(old_base_ms, later, frames_now, rate), 1_330);
    }

    #[test]
    fn fix_keeps_position_continuous() {
        let rate = 48_000;
        let old_base_ms = 0;
        let old_frames_at_base = 35_027_891;
        let frames_now = 44_409_971;

        let cur = pos(old_base_ms, frames_now, old_frames_at_base, rate);
        assert_eq!(cur, 195_460);

        // 修复：base_ms = cur，frames_at_base = frames_now
        assert_eq!(pos(cur, frames_now, frames_now, rate), 195_460, "切换瞬间位置不变");

        // 切换后 10 秒，位置应继续前进到 205460ms
        let later = frames_now + rate * 10;
        assert_eq!(pos(cur, later, frames_now, rate), 205_460);
    }

    #[test]
    fn fix_works_when_base_ms_is_not_zero() {
        // 用户 seek 过：base_ms 非 0，也要能正确续上
        let rate = 44_100;
        let base_ms = 60_000;
        let frames_at_base = 2_000_000;
        let frames_now = 2_000_000 + rate * 30; // 又播了 30 秒

        let cur = pos(base_ms, frames_now, frames_at_base, rate);
        assert_eq!(cur, 90_000);
        assert_eq!(pos(cur, frames_now, frames_now, rate), 90_000, "续上不跳");
    }

    #[test]
    fn fix_survives_frames_out_wrapping_past_zero_would_saturate() {
        // 防御性：若 frames_out 因某种原因小于基准（不该发生），
        // saturating_sub 保证位置不出现巨大负数，停在 base_ms
        let rate = 48_000;
        assert_eq!(pos(100_000, 500, 900, rate), 100_000);
    }

    // ---------- 真实 DecodeLoop 级测试（无需声卡、不起输出流、确定性无 sleep） ----------

    fn write_sine_wav(path: &std::path::Path, rate: u32, secs: f32, channels: u16) {
        let frames = (rate as f32 * secs) as u32;
        let data_len = frames * channels as u32 * 2;
        let mut b = Vec::with_capacity(44 + data_len as usize);
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&channels.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
        b.extend_from_slice(&(channels * 2).to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let v = ((i as f32 * 440.0 * 2.0 * std::f32::consts::PI / rate as f32).sin()
                * 0.5
                * i16::MAX as f32) as i16;
            for _ in 0..channels {
                b.extend_from_slice(&v.to_le_bytes());
            }
        }
        std::fs::write(path, b).unwrap();
    }

    fn make_loop(
        producer: rtrb::Producer<f32>,
        out_rate: u32,
        out_channels: usize,
        flags: std::sync::Arc<crate::audio::output::CallbackFlags>,
    ) -> DecodeLoop {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        DecodeLoop {
            producer,
            out_rate,
            out_channels,
            eq: EqProcessor::new(),
            eq_shared: Arc::new(EqShared::new()),
            dynamics: DynamicsProcessor::new(out_rate as f32),
            dyn_params: Arc::new(DynamicsParams::new()),
            spectrum: SpectrumAnalyzer::new(),
            spectrum_on: Arc::new(AtomicBool::new(true)),
            on_spectrum: Box::new(|_, _| {}),
            state: Arc::new(DecodeState::default()),
            file: None,
            resampler: None,
            pending: Vec::with_capacity(8192),
            samples_played: 0,
            drained: false,
            base_ms: 0,
            written_frames: 0,
            frames_at_base: 0,
            flags,
            ended: Arc::new(AtomicBool::new(false)),
            packets_done: 0,
            diag_tick: 0,
            blocked_loops: 0,
        }
    }

    #[test]
    fn load_paused_keeps_paused_and_decodes_nothing_until_resume() {
        let dir = std::env::temp_dir().join(format!("aurora-dec-t1-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("tone.wav");
        write_sine_wav(&wav, 48_000, 2.0, 2);

        let (prod, consumer) = ring_pair();
        let flags = std::sync::Arc::new(crate::audio::output::CallbackFlags::new());
        let mut dl = make_loop(prod, 48_000, 2, flags.clone());
        dl.load_paused(&wav);
        assert!(flags.paused.load(Ordering::Acquire));
        assert!(!dl.state.playing.load(Ordering::Acquire));
        assert_eq!(consumer.slots(), 0, "LoadPaused 后不得往 ring 里写样本");

        // 模拟用户恢复播放（decoder Resume 分支逻辑）
        dl.flags.paused.store(false, Ordering::Release);
        dl.state.playing.store(true, Ordering::Release);
        for _ in 0..20 {
            dl.decode_one();
        }
        assert!(consumer.slots() > 0, "Resume 后解码线程才开始产出样本");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn load_missing_file_pauses_output_and_decodes_nothing() {
        let dir = std::env::temp_dir().join(format!("aurora-dec-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("已移走不存在.flac");
        assert!(!missing.exists());

        let (prod, consumer) = ring_pair();
        let flags = std::sync::Arc::new(crate::audio::output::CallbackFlags::new());
        let mut dl = make_loop(prod, 48_000, 2, flags.clone());
        // 模拟 LoadAndPlay 投递一个已被外部移走的文件
        dl.load(&missing);
        assert!(flags.paused.load(Ordering::Acquire), "装载失败后输出端必须硬暂停");
        assert!(!dl.state.playing.load(Ordering::Acquire), "装载失败后 playing 必须为 false");
        for _ in 0..10 {
            dl.decode_one();
        }
        assert_eq!(consumer.slots(), 0, "装载失败后不得往 ring 写任何样本");

        // 文件恢复后再次 load 能正常装载并解除暂停
        let wav = dir.join("恢复.flac");
        write_sine_wav(&wav, 48_000, 0.5, 2);
        dl.load(&wav);
        assert!(dl.file.is_some(), "恢复存在的文件后应正常装载");
        assert!(!flags.paused.load(Ordering::Acquire));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resume_after_natural_drain_restarts_from_beginning() {
        let dir = std::env::temp_dir().join(format!("aurora-dec-drain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("tone.wav");
        write_sine_wav(&wav, 48_000, 2.0, 2);

        let (prod, _consumer) = ring_pair();
        let flags = std::sync::Arc::new(crate::audio::output::CallbackFlags::new());
        let mut dl = make_loop(prod, 48_000, 2, flags.clone());
        dl.load(&wav);
        // 模拟已自然播完：ring 已排空（保持空 ring，flush_ring 立即返回）、playing=false、drained=true、ended=true
        dl.drained = true;
        flags.paused.store(false, Ordering::Release);
        dl.state.playing.store(false, Ordering::Release);
        dl.ended.store(true, Ordering::Release);

        dl.resume();

        assert!(!dl.drained, "drained 下 Resume 必须清除 drained");
        assert!(dl.state.playing.load(Ordering::Acquire), "Resume 后必须恢复播放态");
        assert!(!flags.paused.load(Ordering::Acquire), "Resume 后输出端不得保持暂停");
        assert!(!dl.ended.load(Ordering::Acquire), "重播后旧 ended 标志必须清除");
        assert!(dl.resampler.is_none() || dl.pending.is_empty() || dl.base_ms == 0);
        let pos = dl.state.live_position_ms(flags.frames_out.load(Ordering::Acquire));
        assert!(pos < 100, "重播位置必须回到 0 附近，实际 {pos}ms");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn swap_producer_updates_actual_rate_channels_and_keeps_pause_and_position() {
        let dir = std::env::temp_dir().join(format!("aurora-dec-t2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("tone48.wav");
        // 10 秒素材，方便定位到 3000ms 测试位置续接
        write_sine_wav(&wav, 48_000, 10.0, 2);

        let (prod1, _consumer1) = ring_pair();
        let flags = std::sync::Arc::new(crate::audio::output::CallbackFlags::new());
        let mut dl = make_loop(prod1, 48_000, 2, flags.clone());
        dl.load(&wav);
        assert!(dl.resampler.is_none(), "48k 源 + 48k 输出应直通");

        // 模拟已播到 3000ms，且用户正处于暂停态
        flags.frames_out.store(144_000, Ordering::Release);
        dl.state.playing.store(false, Ordering::Release);
        flags.paused.store(true, Ordering::Release);

        // 新输出流实际协商成 44100Hz 单声道（与请求的 48000 不一致的场景）
        let (prod2, mut consumer2) = ring_pair();
        dl.swap_producer(prod2, 44_100, 1);

        assert_eq!(dl.out_rate, 44_100, "解码端 out_rate 必须同步成新流实际采样率");
        assert_eq!(dl.out_channels, 1, "解码端声道数必须同步成新流实际声道数");
        assert_eq!(dl.state.out_rate.load(Ordering::Relaxed), 44_100);
        assert!(dl.resampler.is_some(), "48k 源 → 44.1k 输出必须新建重采样器");
        assert!(flags.paused.load(Ordering::Acquire), "切换输出不能解除暂停");
        assert!(!dl.state.playing.load(Ordering::Acquire), "暂停态不能被切输出改成在播");

        let pos_after_swap = dl.state.live_position_ms(flags.frames_out.load(Ordering::Acquire));
        assert!(
            (2_900..=3_100).contains(&pos_after_swap),
            "位置必须续在 3000ms 附近，不能归零或乱跳，实际 {pos_after_swap}ms"
        );

        // 恢复播放并模拟输出端按 44.1kHz 消费 1 秒帧数：位置应恰好前进约 1 秒
        flags.paused.store(false, Ordering::Release);
        dl.state.playing.store(true, Ordering::Release);
        for _ in 0..20 {
            dl.decode_one();
        }
        assert!(consumer2.slots() > 0, "换 ring 后新 producer 应能写入新 ring");
        // 输出端读走数据并累加新流帧数（44.1kHz × 1s = 44100 帧）
        while consumer2.pop().is_ok() {}
        flags.frames_out.fetch_add(44_100, Ordering::Release);
        let pos_after_1s = dl.state.live_position_ms(flags.frames_out.load(Ordering::Acquire));
        assert!(
            (pos_after_swap + 950..=pos_after_swap + 1_050).contains(&pos_after_1s),
            "输出按 44.1kHz 播 44100 帧，位置时钟应前进约 1 秒，实际前进 {}ms",
            pos_after_1s - pos_after_swap
        );

        // 再切回 48k 立体声：重采样器应回到直通（None），声道映射回 2 声道
        let (prod3, _consumer3) = ring_pair();
        dl.swap_producer(prod3, 48_000, 2);
        assert_eq!(dl.out_rate, 48_000);
        assert_eq!(dl.out_channels, 2);
        assert!(dl.resampler.is_none());

        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod live_snapshot_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 回归（2026-12-15 Ctrl+R 刷新后「假在播/进度条定格/无声/点暂停无反应」）：
    /// `Engine::stop_all` 后必须清掉无锁快照，否则 `native_position()` 会一直
    /// 读旧 Arc 返回停止前的 (pos, dur, playing=true)，前端轮询又把 playing
    /// 写回 store。
    #[test]
    fn clear_live_state_removes_stale_snapshot() {
        let s = Arc::new(DecodeState::default());
        s.playing.store(true, Ordering::Release);
        let ended = Arc::new(AtomicBool::new(true));
        publish_state(&s, &ended);
        assert!(live_state().is_some());
        assert!(live_ended().is_some());

        clear_live_state();

        assert!(live_state().is_none());
        assert!(live_ended().is_none());
    }
}
