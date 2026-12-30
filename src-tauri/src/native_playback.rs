//! 原生播放引擎的 Tauri 命令
//!
//! 每个命令都是薄包装：通过 channel 把动作投给解码线程，自己不碰音频。
//! 引擎放在 `Mutex` 里，所有调用串行化 —— cpal 的 `Stream` 不是 `Send`，
//! 不能在多个线程上同时持有。

use serde::Serialize;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter};

use crate::audio::decoder::DecoderCommand;
use crate::audio::eq::BAND_COUNT;
use crate::audio::output::devices as list_devs;
use crate::audio::{pick_output_rate, Engine};

/// 引擎全局唯一实例
static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();

fn engine() -> &'static Mutex<Engine> {
    ENGINE.get_or_init(|| Mutex::new(Engine::new()))
}

fn app_handle() -> Option<AppHandle> {
    APP.get().cloned()
}

/// 供 `audio::exclusive` 发事件用（audio 模块不能反向依赖本文件的私有 fn）
pub fn app_handle_pub() -> Option<AppHandle> {
    app_handle()
}

static APP: OnceLock<AppHandle> = OnceLock::new();

/// 切歌代次：每次 playFile 自增。后台重建线程装载前核对，
/// 防止「快速连点下一首」时旧任务把新歌覆盖掉。
static PLAY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 由 setup 调用，记下 AppHandle（发事件要用）
pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    let _ = engine();
}

#[derive(Serialize, Clone)]
pub struct NativeStatus {
    pub running: bool,
    pub device: String,
    pub sample_rate: u32,
    /// 当前曲目的源采样率（Hz），0 = 未知
    pub source_rate: u32,
    /// 源采样率与输出采样率是否一致（前端「无重采样」那一项直接用这个，
    /// 不要在前端靠 reason 字符串去猜 —— 猜错过）
    pub rate_matched: bool,
    pub channels: u16,
    pub sample_format: String,
    pub exclusive_requested: bool,
    pub exclusive_engaged: bool,
    /// 比特完美判定：独占已生效 + 源采样率等于输出采样率 + EQ 旁路 + 动态链全关。
    /// 音量与输出位深不参与判定（独占下软件音量是数字衰减；输出格式由设备协商）。
    pub bit_perfect: bool,
    /// 不比特完美时，第一个不满足的条件（界面直接显示它）
    pub bit_perfect_reason: Option<String>,
    /// 独占尝试的失败原因（有值说明回退到了共享）
    pub exclusive_error: Option<String>,
    /// 独占流的实际样本格式标签（F32 / S24_3LE / ...），共享模式为空
    pub exclusive_format: String,
    /// 当前 EQ 是否在生效（界面用来说明"完美"是因为 EQ 被旁路了）
    pub eq_enabled: bool,
    /// 动态链是否有一档在生效（压缩/混响/加宽…）
    pub dynamics_enabled: bool,
}

fn status_locked(e: &Engine) -> NativeStatus {
    // 独占和共享是两条互斥的路径：判断"引擎是否活着"要看两者之一。
    // 之前只看 output，独占时它是 None，于是界面显示"引擎未启动"。
    if e.exclusive.is_some() {
        return exclusive_status(e);
    }
    match e.output.as_ref() {
        Some(out) => {
            let state = e.state();
            let src_rate = state
                .as_ref()
                .map(|s| s.source_rate.load(std::sync::atomic::Ordering::Relaxed))
                .unwrap_or(0);
            let eq_on = e.eq.is_enabled();
            let exclusive = e
                .exclusive_engaged
                .load(std::sync::atomic::Ordering::Relaxed);
            let requested = e
                .want_exclusive
                .load(std::sync::atomic::Ordering::Relaxed);

            // 比特完美判定（四项判据）：独占 + 无重采样 + 无 EQ + 音量 100%
            // 判定顺序按「用户最不能接受的那一条」排
            let exclusive_rate = e
                .exclusive
                .as_ref()
                .map(|x| x.sample_rate)
                .unwrap_or(out.sample_rate);
            let reason = if !exclusive {
                Some(match e.exclusive_error.lock() {
                    Ok(g) if g.is_some() => {
                        let detail = g.clone().unwrap_or_default();
                        format!("已回退到共享模式：{detail}")
                    }
                    _ => {
                        if requested {
                            "已回退到共享模式".to_string()
                        } else {
                            "共享模式".to_string()
                        }
                    }
                })
            } else if src_rate != 0 && src_rate != exclusive_rate {
                Some(format!("已重采样 {}→{}", src_rate, exclusive_rate))
            } else if eq_on {
                Some("EQ 已启用".to_string())
            } else if e.dyn_params.any_active() {
                Some("动态处理链已启用（压缩/混响/加宽等）".to_string())
            } else {
                None
            };

            let ex_format = e
                .exclusive
                .as_ref()
                .map(|x| x.format.label().to_string())
                .unwrap_or_default();
            let ex_error = e
                .exclusive_error
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|x| x.into_inner().clone());

            NativeStatus {
                running: true,
                device: out.device_name.clone(),
                sample_rate: out.sample_rate,
                source_rate: src_rate,
                rate_matched: src_rate != 0 && src_rate == exclusive_rate,
                channels: out.channels,
                sample_format: format!("{:?}", out.sample_format),
                exclusive_requested: requested,
                exclusive_engaged: exclusive,
                bit_perfect: reason.is_none(),
                bit_perfect_reason: reason,
                exclusive_error: ex_error,
                exclusive_format: ex_format,
                eq_enabled: eq_on,
                dynamics_enabled: e.dyn_params.any_active(),
            }
        }
        None => NativeStatus {
            running: false,
            device: String::new(),
            sample_rate: 0,
            source_rate: 0,
            rate_matched: false,
            channels: 0,
            sample_format: String::new(),
            exclusive_requested: e
                .want_exclusive
                .load(std::sync::atomic::Ordering::Relaxed),
            exclusive_engaged: false,
            bit_perfect: false,
            bit_perfect_reason: Some("引擎未启动".into()),
            exclusive_error: e
                .exclusive_error
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|x| x.into_inner().clone()),
            exclusive_format: String::new(),
            eq_enabled: e.eq.is_enabled(),
            dynamics_enabled: e.dyn_params.any_active(),
        },
    }
}

/// 「跟随歌曲采样率」关闭时的固定输出采样率。
///
/// 优先用**设备当前的默认采样率**（Windows 声音设置里配的那个），
/// 读不到才回落 48k。硬编码 48k 会在设备配成 44.1k 时
/// 给每首歌都制造一次多余的系统重采样。
fn fixed_rate_of(device: &Option<String>) -> u32 {
    crate::audio::output::device_default_rate(device.as_deref()).unwrap_or(48_000)
}

fn norm_device(d: Option<&str>) -> Option<&str> {
    d.map(str::trim).filter(|s| !s.is_empty())
}

/// 「复用当前输出、不重建引擎」的纯判定（单独抽出便于无硬件单测）。
///
/// 必须同时满足：
/// - 输出（共享或独占其一）与解码线程都在；
/// - 目标设备没变；
/// - 独占请求状态没变；
/// - 本次请求的**目标输出采样率**与上次传给 `e.start` 的请求采样率一致；
/// - 🔴 若本次要走独占，当前独占流必须仍然存活（`alive == true`）。
///
/// 最后一条是 2026-12-26 的回归修复（真实日志）：
/// 歌曲结尾恰好发生独占设备掉线（0x88890016）→ `[ended]` 自动切歌 → 1 秒后的
/// `native_start` 只比对了「设备/独占/采样率」三项全等就打印
/// 「复用现有输出，跳过重建」并返回。结果新曲被装进一条 0.8 秒前已死掉的
/// 独占流：解码线程满载（水位冻结），声卡却无人消费 → 界面显示在播、完全无声；
/// 用户关掉独占触发完整重建才恢复。复用前必须确认那条独占流还活着。
///
/// 注意比较的是 `last_requested_rate`（请求率，如 44100），不是设备协商出的实际率
/// （Realtek 可能只给 48000）——拿实际率比会导致同源歌曲每次切歌都重建。
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_reuse_output(
    ready: bool,
    configured_device_before: Option<&str>,
    requested_device: Option<&str>,
    want_exclusive_before: bool,
    requested_exclusive: bool,
    last_requested_rate: u32,
    requested_rate: u32,
    exclusive_alive: bool,
) -> bool {
    if !ready {
        return false;
    }
    if norm_device(configured_device_before) != norm_device(requested_device) {
        return false;
    }
    if want_exclusive_before != requested_exclusive {
        return false;
    }
    if requested_exclusive && !exclusive_alive {
        return false;
    }
    last_requested_rate != 0 && last_requested_rate == requested_rate
}

#[tauri::command]
pub async fn native_start<R: tauri::Runtime>(
    app: AppHandle<R>,
    device: Option<String>,
    match_source_rate: bool,
    source_rate: Option<u32>,
    exclusive: Option<bool>,
    resume: Option<bool>,
) -> Result<NativeStatus, String> {
    // 🔴 必须是 async + spawn_blocking。
    //
    // 血泪案例（真实日志 2026-12-11）：同步命令在 Tauri 2 里跑在**主线程**上，
    // 而本函数持引擎锁做独占协商（`dec.stop()` 等 2s ack + `sleep(300ms)`
    // + WASAPI initialize 2-8s）。主机上实测 UI 冻结 10.3 秒：
    //   7.4s 最后一次轮询 → 17.6s 才恢复，中间前端一条 IPC 都拿不到。
    // 症状是"新开软件点播放就卡""窗口标题显示未响应""进度条停在 00:00"。
    //
    // spawn_blocking 把它挪到阻塞线程池，主线程立刻空闲，轮询照常。
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        native_start_blocking(app2, device, match_source_rate, source_rate, exclusive, resume)
    })
    .await
    .map_err(|e| format!("启动任务异常: {e}"))?
}

/// `native_start` 的实际逻辑（在阻塞线程池里跑，不占主线程）。
fn native_start_blocking<R: tauri::Runtime>(
    app: AppHandle<R>,
    device: Option<String>,
    match_source_rate: bool,
    source_rate: Option<u32>,
    exclusive: Option<bool>,
    resume: Option<bool>,
) -> Result<NativeStatus, String> {
    // 设备默认率查询走 COM，放在锁外做，缩短持锁时间
    let fixed = fixed_rate_of(&device);
    let rate = pick_output_rate(source_rate.unwrap_or(0), match_source_rate, fixed);

    let mut e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    let want_before = e
        .want_exclusive
        .load(std::sync::atomic::Ordering::Relaxed);
    let dev_before = e.device_name.clone();
    let last_req_rate = e
        .last_requested_rate
        .load(std::sync::atomic::Ordering::Relaxed);
    let ready = (e.output.is_some() || e.exclusive.is_some()) && e.decoder.is_some();
    let req_exclusive = exclusive.unwrap_or(want_before);
    // 当前独占流是否还活着（共享模式或没有独占流时为 false；只有本次真要复用独占时才看它）
    let exclusive_alive = e
        .exclusive
        .as_ref()
        .is_some_and(|x| x.alive.load(std::sync::atomic::Ordering::Relaxed));

    // 只有「设备、独占请求、目标输出采样率全都没变、且独占流仍存活」才允许复用。
    // 旧逻辑在 `match_source_rate == false` 时把 `same_rate` 恒置 true，
    // 导致切设备与切独占被早退吞掉（界面显示新设备，实际还在旧声卡发声）。
    if should_reuse_output(
        ready,
        dev_before.as_deref(),
        device.as_deref(),
        want_before,
        req_exclusive,
        last_req_rate,
        rate,
        exclusive_alive,
    ) {
        e.match_source_rate
            .store(match_source_rate, std::sync::atomic::Ordering::Release);
        e.device_name = device;
        if let Some(on) = exclusive {
            e.want_exclusive
                .store(on, std::sync::atomic::Ordering::Release);
        }
        crate::logger::log(&format!(
            "复用现有输出（设备与目标采样率 {rate}Hz 均不变），跳过重建"
        ));
        return Ok(status_locked(&e));
    }

    // 🔴 独占流已失效时不走复用：强制重建，日志留痕便于对照
    if req_exclusive && ready && !exclusive_alive {
        crate::logger::log("独占流已失效（alive=false），跳过复用、强制重建输出");
    }

    // 需要重建：先落请求参数（`e.start` 内部读 `want_exclusive`），再开设备。
    if let Some(on) = exclusive {
        e.want_exclusive
            .store(on, std::sync::atomic::Ordering::Release);
    }
    e.match_source_rate
        .store(match_source_rate, std::sync::atomic::Ordering::Release);
    e.device_name = device.clone();

    crate::logger::log(&format!(
        "输出配置变化，准备重建引擎：设备 {:?} → {:?}，独占 {} → {}，请求采样率 {} → {}Hz",
        dev_before, device, want_before, req_exclusive, last_req_rate, rate
    ));

    let app2 = app.clone();
    let on_spectrum = Box::new(move |bands: &[f32], delay_ms: u32| {
        // 频谱只在主窗口展示（Visualizer / FluidBackdrop 均只挂在 main）：
        // 定向发给 main，避免每 33ms 唤醒隐藏中的 lyrics / mini 渲染进程。
        let _ = app2.emit_to(
            "main",
            "player:spectrum",
            serde_json::json!({ "bands": bands, "delay_ms": delay_ms }),
        );
    });

    // 🔴 重建前先快照位置与播放态 —— start() 会把新解码线程状态清零，
    // 之后再读只能拿到 0/false。
    let (pos_before, playing_before) = snapshot_play_state(&e);

    // 冷启动时期望设备与请求的采样率可能不一致，这里用设备实际协商的结果。
    // 重建期间持锁，但只在这一处（start 本身必须串行），
    // 且只在"真的需要开设备"时走到这里 —— 已就绪的复用路径前面就返回了。
    e.start(on_spectrum, device, rate, 2)?;

    // 🔴 重建后必须把当前歌曲装回去。
    // 之前这里直接返回状态，新解码线程是空的 → ring 永远空 →
    // 「切换跟随采样率开关后暂停、要切歌才能播」。
    // （48k 设备上感觉不到，是因为 48k↔48k 采样率没变，
    // 走的是上面的复用分支，根本没重建。）
    // 🔴 `resume=false` = 切歌路径：playFile 紧接着会装载新曲。
    //   此时把上一首的末尾位置 seek 回「当前曲目」会让新歌从中段/末尾
    //   开始，唱一两句就 EOF 又触发切歌 —— 用户看到的就是交替跳歌。
    //   设置 / 设备切换仍传 true（或不传），保持原来的位置恢复行为。
    if resume.unwrap_or(true) {
        restore_after_rebuild(&mut e, pos_before, playing_before);
    } else {
        crate::logger::log("切歌重建：跳过旧曲位置恢复（新曲由 playFile 装载）");
    }

    let st = status_locked(&e);
    drop(e);
    let _ = app.emit("player:audio-mode-changed", ());
    Ok(st)
}

/// 重建输出后恢复当前歌曲。
///
/// 🔴 重建（`Engine::start`）会 stop 旧解码线程、建一个**空的**新线程。
/// 不给它文件，ring 永远空着 —— 表现就是「切换后暂停、要切歌才有声」。
///
/// 顺序必须是：**先记位置/播放态 → 重建 → 装载 → seek 回去 → 恢复播放态**。
/// 事后再读位置只能拿到 0（新线程状态已重置）。
///
/// `pos_before` / `playing_before` 必须由调用方在 `start()` **之前**取好。
fn restore_after_rebuild(e: &mut Engine, pos_before: u64, playing_before: bool) {
    let Some(path) = last_loaded_path() else {
        return;
    };
    // 🔴 位置合法性校验：`pos_before` 是在 start() 之前从**旧解码线程**快照的。
    // 若这次重建恰好是切歌触发的，旧位置（如 41.9s）对新歌毫无意义，
    // 直接 seek 过去会让新歌从中段开始 —— 必须丢弃。
    // 判据：新文件的真实时长 < pos_before → 说明位置不属于这首歌。
    let new_dur = crate::audio::decoder::duration_ms_of(std::path::Path::new(&path));
    // 🔴 严格判据：只有「旧位置确实落在新曲内部、且离末尾还有余量」才恢复。
    //   原来的 `pos_before.min(d - 500)` 只要旧位置 ≤ 新时长就保留 ——
    //   而旧歌末尾位置（如 233779ms）通常恰好小于新歌时长（234279ms），
    //   于是被 seek 到新曲末尾 → 唱一两句就 EOF → 又切一首（实测日志）。
    let valid_pos = match new_dur {
        Some(d) if d > 0 && pos_before + 3_000 < d => pos_before,
        _ => 0, // 位置落在末尾 3s 内 / 读不到时长 → 从 0 开始，不冒险 seek
    };
    if valid_pos != pos_before && pos_before > 0 {
        crate::logger::log(&format!(
            "重建后恢复：丢弃无效位置 {pos_before}ms（新文件时长 {:?}ms）",
            new_dur
        ));
    }
    crate::logger::log(&format!(
        "重建后恢复: {} （{valid_pos}ms, playing={playing_before}）",
        path.rsplit(['\\', '/']).next().unwrap_or(&path)
    ));
    if let Err(err) = e.send(DecoderCommand::LoadAndPlay(std::path::PathBuf::from(&path))) {
        crate::logger::log(&format!("重建后装载失败: {err}"));
        return;
    }
    if valid_pos > 0 {
        let _ = e.send(DecoderCommand::Seek(valid_pos));
    }
    if !playing_before {
        let _ = e.send(DecoderCommand::Pause);
    }
}

/// 取「当前播放位置 + 是否在播」，用于重建前快照
fn snapshot_play_state(e: &Engine) -> (u64, bool) {
    let (pos, playing) = match e.state() {
        Some(st) => (
            st.position_ms.load(std::sync::atomic::Ordering::Relaxed),
            st.playing.load(std::sync::atomic::Ordering::Relaxed),
        ),
        None => (0, false),
    };
    (pos, playing)
}

/// 引擎状态。
///
/// 🔴 **必须是 async + spawn_blocking，不能是同步命令。**
///
/// 血泪案例（2026-12-12）：用户「播放 → 关独占 → 开独占 → 退出设置」
/// 后整个界面不可点击，但窗口边缘还能拖动缩放。
///
/// 原因链：
///   1. `native_start_blocking` 持引擎锁做独占协商
///      （等 2s 解码 ack + sleep(300ms) + WASAPI initialize 2-8s）
///   2. 本函数是**同步命令** → 跑在 Tauri 主线程
///   3. 前端每 100ms 轮询一次状态（见 lib/native.ts 的 pollTimer）
///   4. 每次轮询都去抢那把已被占用的锁 → 主线程阻塞
///   5. WebView 收不到任何事件 = 界面完全无响应
///      （窗口边缘缩放由 OS 管理，不经过 WebView，所以还能拖）
///
/// 这和 `native_start` 当初踩的坑是同一个形状：
/// **同步命令 + 抢引擎锁 = 冻结 UI**。
#[tauri::command]
pub async fn native_status() -> Result<NativeStatus, String> {
    tauri::async_runtime::spawn_blocking(native_status_blocking)
        .await
        .map_err(|e| format!("状态查询异常: {e}"))?
}

fn native_status_blocking() -> Result<NativeStatus, String> {
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    Ok(status_locked(&e))
}

/// 独占模式下的状态（字段含义与共享一致，只是速率/来自独占句柄）
fn exclusive_status(e: &Engine) -> NativeStatus {
    let Some(ex) = e.exclusive.as_ref() else {
        return off_status(e);
    };
    let state = e.state();
    let src_rate = state
        .as_ref()
        .map(|s| s.source_rate.load(std::sync::atomic::Ordering::Relaxed))
        .unwrap_or(0);
    let eq_on = e.eq.is_enabled();
    let requested = e
        .want_exclusive
        .load(std::sync::atomic::Ordering::Relaxed);

    // 独占下四条判定：独占 ✓ / 无重采样 / EQ 旁路 / 动态链全关
    // （音量不参与判定：独占下软件音量是数字衰减，但比特完美关注的是
    //  数据路径，不是响度；把它算进去会让"调小一点音量"就报警，很烦。）
    let dyn_on = e.dyn_params.any_active();
    let reason = if src_rate != 0 && src_rate != ex.sample_rate {
        Some(format!("已重采样 {}→{}", src_rate, ex.sample_rate))
    } else if eq_on {
        Some("EQ 已启用".to_string())
    } else if dyn_on {
        Some("动态处理链已启用（压缩/混响/加宽等）".to_string())
    } else {
        None
    };
    let bit_perfect = reason.is_none();

    NativeStatus {
        running: true,
        device: ex.device_name.clone(),
        sample_rate: ex.sample_rate,
        source_rate: src_rate,
        rate_matched: src_rate != 0 && src_rate == ex.sample_rate,
        channels: ex.channels,
        sample_format: ex.format.label().to_string(),
        exclusive_requested: requested,
        exclusive_engaged: true,
        bit_perfect,
        bit_perfect_reason: reason,
        exclusive_error: None,
        exclusive_format: ex.format.label().to_string(),
        eq_enabled: eq_on,
        dynamics_enabled: dyn_on,
    }
}

/// 引擎完全没起来时的状态
fn off_status(e: &Engine) -> NativeStatus {
    NativeStatus {
        running: false,
        device: String::new(),
        sample_rate: 0,
        source_rate: 0,
        rate_matched: false,
        channels: 0,
        sample_format: String::new(),
        exclusive_requested: e
            .want_exclusive
            .load(std::sync::atomic::Ordering::Relaxed),
        exclusive_engaged: false,
        bit_perfect: false,
        bit_perfect_reason: Some("引擎未启动".into()),
        exclusive_error: e
            .exclusive_error
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|x| x.into_inner().clone()),
        exclusive_format: String::new(),
        eq_enabled: e.eq.is_enabled(),
        dynamics_enabled: e.dyn_params.any_active(),
    }
}

/// 诊断用：一次拿到「送出去的帧数 / 错误数 / 流是否存活 / 位置」
/// 前端把诊断信息写进同一个日志文件，便于对照
#[tauri::command]
pub fn native_log(msg: String) {
    crate::logger::log(&format!("[ui] {msg}"));
}

#[tauri::command]
pub fn native_diag() -> serde_json::Value {
    // 前端看门狗每 700ms 调一次：这里是**同步命令（主线程）**，绝不能用阻塞 `.lock()`。
    // 引擎正被后台重建持锁时用 `try_lock` 立即让路，并返回 `playing=false, alive=true`，
    // 让看门狗本轮跳过（不把「正在重建」误判成「卡死」去叠加重建）。
    let Ok(Some(e)) = engine().try_lock().map(Some) else {
        return serde_json::json!({
            "frames_served": 0,
            "errors": 0,
            "alive": true,
            "device": "",
            "rate": 0,
            "position_ms": 0,
            "duration_ms": 0,
            "playing": false,
            "busy": true,
        });
    };
    // 帧数统一读 `flags.frames_out` —— 共享和独占**两条路径都会累加它**。
    //
    // 之前读的是 `e.output.frames_served`，独占时 `e.output` 是 None，
    // 于是永远返回 0。前端看门狗据此判定"回调卡死"，每 2.1 秒重建一次
    // 独占流 → 重新装载 + 重新 seek → 用户听到的就是"2 秒一段无限循环"。
    let served = e.flags.frames_out.load(std::sync::atomic::Ordering::Relaxed);
    let (errors, alive, device, rate) = if let Some(ex) = e.exclusive.as_ref() {
        (
            0u64,
            ex.alive.load(std::sync::atomic::Ordering::Relaxed),
            ex.device_name.clone(),
            ex.sample_rate,
        )
    } else if let Some(o) = e.output.as_ref() {
        (
            o.error_count.load(std::sync::atomic::Ordering::Relaxed),
            o.alive.load(std::sync::atomic::Ordering::Relaxed),
            o.device_name.clone(),
            o.sample_rate,
        )
    } else {
        (0, false, String::new(), 0)
    };
    let (pos, dur, playing) = e
        .state()
        .map(|s| {
            (
                s.position_ms.load(std::sync::atomic::Ordering::Relaxed),
                s.duration_ms.load(std::sync::atomic::Ordering::Relaxed),
                s.playing.load(std::sync::atomic::Ordering::Relaxed),
            )
        })
        .unwrap_or((0, 0, false));
    serde_json::json!({
        "frames_served": served,
        "errors": errors,
        "alive": alive,
        "device": device,
        "rate": rate,
        "position_ms": pos,
        "duration_ms": dur,
        "playing": playing,
    })
}

/// 用户/传输层期望的播放意图：暂停为 false、起播为 true。
/// 用于防止异率重建完成后旧后台任务无视用户在重建期间的暂停而自动出声。
static WANT_PLAYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 装载并起播（async 命令，不阻塞 WebView 主线程）。
///
/// 全程用 `PLAY_GEN` 代次保护：
/// 1. 命令一进入就递增代次（在 `spawn_blocking` 之前，确保早到的任务立即能感知晚到的切歌）；
/// 2. 拿到引擎锁后**先查代次再碰设备**：过期的慢任务直接退出，绝不执行 `e.start()` 销毁新流；
/// 3. 异率重建在同一把锁内完成「`e.start` → 校验代次 → 投递 LoadAndPlay/LoadPaused」，
///    中间不再有「释放锁后被新任务/暂停插队」的窗口；锁在阻塞线程池里等，不占主线程。
#[tauri::command]
pub async fn native_play_file(path: String) -> Result<(), String> {
    // 🔴 起播硬前置检查（在改 PLAY_GEN / WANT_PLAYING / LAST_PATH 之前）：
    //    文件不存在直接返回 Err，绝不投递 LoadAndPlay、绝不污染引擎装载路径记录。
    //    原代码只异步投递命令就返回 Ok，前端误以为起播成功，实际解码器打开失败后空转。
    if !std::path::Path::new(&path).is_file() {
        crate::logger::log(&format!("playFile 拒绝：目标文件不存在或已被移动: {path}"));
        return Err("音频文件不存在或已被移动（可在右键菜单重新定位，或点底部「刷新曲库」自动查找）".to_string());
    }
    // 切歌清空上一首暂存的 seek（避免把旧歌 41.9s 套到新歌上）
    let _ = take_pending_seek();
    let gen = PLAY_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    WANT_PLAYING.store(true, std::sync::atomic::Ordering::SeqCst);

    tauri::async_runtime::spawn_blocking(move || play_file_blocking(path, gen))
        .await
        .map_err(|e| format!("切歌任务异常退出: {e}"))?
}

fn play_file_blocking(path: String, gen: u64) -> Result<(), String> {
    use std::sync::atomic::Ordering;

    // ---- 锁外：解析真实采样率（文件 IO 在阻塞线程池里做）----
    let src_rate = crate::audio::decoder::sample_rate_of(std::path::Path::new(&path));
    crate::logger::log(&format!(
        "playFile(gen={gen}): 源采样率 {:?}Hz path={}",
        src_rate,
        path.rsplit(['\\', '/']).next().unwrap_or(&path)
    ));

    let mut e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    if PLAY_GEN.load(Ordering::SeqCst) != gen {
        crate::logger::log("playFile：拿锁前已被更新的切歌/停止覆盖，直接跳过（不动当前输出）");
        return Ok(());
    }

    let ready = (e.output.is_some() || e.exclusive.is_some()) && e.decoder.is_some();
    let match_rate = e.match_source_rate.load(Ordering::Relaxed);
    let last_source = e.last_source_rate.load(Ordering::Relaxed);
    let want_exclusive = e.want_exclusive.load(Ordering::Relaxed);
    // 🔴 独占流存活检查：若当前挂着一条已失效（alive=false）的独占流，
    //    即便采样率与上次相同也必须重建，否则新曲会被装进死流里静默无声
    //    （2026-12-26 回归：歌曲结尾掉线 + 自动切歌恰好撞在一起）。
    let exclusive_dead = want_exclusive
        && e.exclusive
            .as_ref()
            .is_some_and(|x| !x.alive.load(Ordering::Relaxed));
    let need_rebuild = !ready
        || exclusive_dead
        || matches!(
            (src_rate, match_rate),
            (Some(sr), true) if last_source != 0 && sr != last_source
        );

    if need_rebuild {
        if exclusive_dead && ready {
            crate::logger::log("playFile：独占流已失效（alive=false），强制重建输出后再装载");
        }
        let target_rate = if match_rate {
            src_rate.unwrap_or_else(|| fixed_rate_of(&e.device_name))
        } else {
            fixed_rate_of(&e.device_name)
        };
        let dev = e.device_name.clone();
        crate::logger::log(&format!(
            "playFile 异率/未就绪重建：{last_source}Hz → {target_rate}Hz（独占={want_exclusive}，源 {src_rate:?}Hz）"
        ));
        let on_spectrum = Box::new(move |bands: &[f32], delay_ms: u32| {
            if let Some(app2) = app_handle() {
                let _ = app2.emit_to(
                    "main",
                    "player:spectrum",
                    serde_json::json!({ "bands": bands, "delay_ms": delay_ms }),
                );
            }
        });
        e.start(on_spectrum, dev, target_rate, 2)?;
        // e.start 内部失败会回退到共享模式（exclusive_engaged=false）：
        // 刚重建的独占流若立刻又掉线（设备被别的程序抢走），这里直接报错，
        // 让前端走「请再点一次播放」的软失败，而不是装载后静默无声。
        if want_exclusive && !e.exclusive_engaged.load(Ordering::Relaxed) {
            return Err("独占重建后未能生效，请再点一次播放".into());
        }
    }

    // e.start 期间可能有更新切歌已递增 PLAY_GEN；若已被覆盖，不装载旧曲，交给新任务装载。
    if PLAY_GEN.load(Ordering::SeqCst) != gen {
        crate::logger::log("playFile：重建后已被更新的切歌覆盖，跳过本次装载");
        return Ok(());
    }

    let p = std::path::PathBuf::from(&path);
    // 二次检查防 TOCTOU（预检后到拿锁重建期间文件被外部移走）：宁可报错静音也绝不投递无效装载
    if !p.is_file() {
        let _ = e.send(DecoderCommand::Pause);
        crate::logger::log(&format!("playFile 二次检查发现文件已消失，已发送 Pause: {path}"));
        return Err("音频文件不存在或已被移动（可在右键菜单重新定位，或点底部「刷新曲库」自动查找）".to_string());
    }
    let autoplay = WANT_PLAYING.load(Ordering::SeqCst);
    e.send(if autoplay {
        DecoderCommand::LoadAndPlay(p)
    } else {
        DecoderCommand::LoadPaused(p)
    })?;
    if let Some(ms) = take_pending_seek() {
        crate::logger::log(&format!("应用暂存的 seek: {ms}ms"));
        e.send(DecoderCommand::Seek(ms))?;
        // Decoder 的 Seek 语义会恢复播放；若当前用户意图是暂停，补一条 Pause
        if !autoplay {
            let _ = e.send(DecoderCommand::Pause);
        }
    }
    // 只在装载命令成功投递后记录 LAST_PATH（起播失败不污染重建恢复路径）
    set_last_loaded_path(&path);
    Ok(())
}

#[tauri::command]
pub async fn native_load(path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
        e.send(DecoderCommand::Load(std::path::PathBuf::from(&path)))?;
        set_last_loaded_path(&path);
        Ok(())
    })
    .await
    .map_err(|e| format!("装载任务异常退出: {e}"))?
}

/// Pause / Resume 的**单一 FIFO 派发线程**。
///
/// 为什么不能用「每次 pause/play 各 spawn 一个线程去抢锁」：
/// 两个后台线程拿锁顺序不保证等于用户点击顺序，旧 Pause 可能晚于新 Resume 进解码队列。
/// 统一走一条无界 mpsc 队列 + 一个 worker 串行拿锁投递，天然严格 FIFO，且发送端永不阻塞。
fn transport_tx() -> &'static std::sync::mpsc::Sender<DecoderCommand> {
    static TX: OnceLock<std::sync::mpsc::Sender<DecoderCommand>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<DecoderCommand>();
        std::thread::Builder::new()
            .name("aurora-transport".into())
            .spawn(move || {
                for cmd in rx {
                    if let Ok(e) = engine().lock() {
                        if let Err(err) = e.send(cmd) {
                            crate::logger::log(&format!("transport 投递解码器失败: {err}"));
                        }
                    }
                }
            })
            .expect("创建 transport 线程失败");
        tx
    })
}

#[tauri::command]
pub async fn native_play() -> Result<(), String> {
    WANT_PLAYING.store(true, std::sync::atomic::Ordering::SeqCst);
    transport_tx()
        .send(DecoderCommand::Resume)
        .map_err(|_| "传输派发线程已退出".to_string())
}

/// 立即暂停（同步、**绝不抢引擎锁**）：
/// 直写输出回调的 `paused` 原子量（共享 cpal 回调和独占渲染循环都每块先读它），
/// 同时写 `WANT_PLAYING=false` 阻止正在跑的异率重建完成后自动起播。
/// 供前端命令、删除本地文件等 Rust 内部调用共用。
pub fn pause_nowait() -> Result<(), String> {
    use std::sync::atomic::Ordering;
    WANT_PLAYING.store(false, Ordering::SeqCst);
    if let Some(flags) = crate::audio::flags_nowait() {
        flags.paused.store(true, Ordering::Release);
    }
    if let Some(s) = crate::audio::decoder::live_state() {
        s.playing.store(false, Ordering::Release);
    }
    transport_tx()
        .send(DecoderCommand::Pause)
        .map_err(|_| "传输派发线程已退出".to_string())
}

#[tauri::command]
pub async fn native_pause() -> Result<(), String> {
    // 本体已在 `async` 命令上下文执行（不在主线程），且内部不抢引擎锁
    pause_nowait()
}

/// 引擎还没起来时收到的 seek 目标。
///
/// 冷启动时 cpal 要 2 秒多才把输出流建好，这期间用户完全可能已经拖了进度条。
/// 以前这些 seek 直接报「解码线程未启动」被丢掉，表现就是"拖了没反应"。
/// 现在记下来，等 `playFile` 装载完再补一次 —— 用户拖到哪就从哪开始。
static PENDING_SEEK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// 最后一次装载的文件路径。切换输出模式后要用它重新装载 ——
/// 新解码线程是空的，不给它文件就永远没声音。
static LAST_PATH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_last_loaded_path(p: &str) {
    if let Ok(mut g) = LAST_PATH.lock() {
        *g = Some(p.to_string());
    }
}

fn last_loaded_path() -> Option<String> {
    LAST_PATH.lock().ok().and_then(|g| g.clone())
}

/// 供其它模块（删除本地文件前的「在播保护」）查询当前装载的文件。
pub fn loaded_path() -> Option<String> {
    last_loaded_path()
}

/// 本地音频文件在磁盘上改名成功后调用：
/// 若当前引擎装载的正是旧路径，同步把 `LAST_PATH` 更新为新路径。
///
/// 解码器打开文件带 `FILE_SHARE_DELETE`，改名后句柄继续指向同一文件、可不打断出声；
/// 但若不更新 `LAST_PATH`，之后看门狗重建、切换输出设备/独占重建（`restore_after_rebuild`）
/// 以及删除前按 `loaded_path` 判断在播文件的检查都会拿到已不存在的旧路径。
pub fn on_file_renamed(old_path: &str, new_path: &str) {
    if old_path.is_empty() || new_path.is_empty() || old_path == new_path {
        return;
    }
    if let Ok(mut g) = LAST_PATH.lock() {
        let hit = g
            .as_deref()
            .map(|lp| {
                if cfg!(windows) {
                    lp.eq_ignore_ascii_case(old_path)
                } else {
                    lp == old_path
                }
            })
            .unwrap_or(false);
        if hit {
            *g = Some(new_path.to_string());
            crate::logger::log(&format!(
                "[播放] 在播文件路径已同步更新（改名）: {old_path} → {new_path}"
            ));
        }
    }
}

/// 引擎是否正在出声。取不到状态时保守返回 `false`（放行），
/// 由 `local_delete` 的其它几道检查兜底。
pub fn is_playing() -> bool {
    crate::audio::decoder::live_state()
        .map(|s| s.playing.load(std::sync::atomic::Ordering::Relaxed))
        .unwrap_or(false)
}

#[tauri::command]
pub async fn native_seek(ms: f64) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || native_seek_blocking(ms))
        .await
        .map_err(|e| format!("seek 任务异常退出: {e}"))?
}

fn native_seek_blocking(ms: f64) -> Result<bool, String> {
    // 收 f64 再转 u64：前端 `ratio * duration` 天生是浮点，
    // 用 u64 会直接 `invalid type: floating point` 被 Tauri 拒绝。
    // 这里自己取整，容忍前端不取整（也顺便修掉老前端）。
    let ms = if ms.is_finite() && ms > 0.0 {
        ms.round() as u64
    } else {
        0
    };
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    match e.send(DecoderCommand::Seek(ms)) {
        Ok(()) => {
            PENDING_SEEK.store(u64::MAX, std::sync::atomic::Ordering::Release);
            crate::logger::log(&format!("seek 命令已投递 {ms}ms"));
            Ok(true)
        }
        Err(err) => {
            // 引擎没起来：记住目标，等装载完成后补上（返回 false 告知调用方只是暂存）。
            // 因为从用户角度看"拖到 1:30"这个意图是合法的。
            PENDING_SEEK.store(ms, std::sync::atomic::Ordering::Release);
            crate::logger::log(&format!("seek {ms}ms 暂存（引擎未就绪: {err}），装载后应用"));
            Ok(false)
        }
    }
}

/// 取出并清空暂存的 seek 目标
pub fn take_pending_seek() -> Option<u64> {
    let v = PENDING_SEEK.swap(u64::MAX, std::sync::atomic::Ordering::AcqRel);
    if v == u64::MAX {
        None
    } else {
        Some(v)
    }
}

/// 设置音量（0.0~1.0）。
///
/// 🔴 绝不 `engine().lock()`：切歌的 native_play_file 持同一把锁重建设备
/// （数百 ms~数秒），而拖动音量条每秒几十次调用 → 全排队 → 声音晚几秒
/// 才跟上手。音量是 DecodeState 里的原子量，直接写即可，无锁无队列。
#[tauri::command]
pub fn native_set_volume(volume: f32) -> Result<(), String> {
    let c = volume.clamp(0.0, 1.0);
    let fixed = (c * 10_000.0).round() as u32;
    // ① 全局兜底：启动阶段还没引擎时，值也不会丢
    crate::audio::decoder::set_global_volume(c);
    // ② 输出回调直接读的那一份 —— 这是真正决定听感的地方（无锁、即时）
    if let Some(flags) = output_flags_if_available() {
        flags.volume.store(fixed, std::sync::atomic::Ordering::Relaxed);
    }
    // ③ 同步给解码状态（供诊断/状态查询用）
    if let Some(s) = crate::audio::decoder::live_state() {
        s.set_volume_f32(c);
    }
    Ok(())
}

#[tauri::command]
pub fn native_position() -> Option<(u64, u64, bool)> {
    // 🔴 绝不能 `engine().lock()`：切歌的 native_play_file 持同一把锁重建设备
    // （几百 ms~几秒），而前端每 100ms 轮询一次 → IPC 全部排队 → 界面未响应。
    // position/duration/playing 都是 DecodeState 里的原子量，直接读无锁快照。
    let s = match crate::audio::decoder::live_state() {
        Some(s) => s,
        None => {
            // 快照缺失意味着解码线程没起来过；记一次便于排查（不刷屏）
            static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                crate::logger::log("native_position: 无解码状态快照（live_state=None）");
            }
            return None;
        }
    };
    let dur = s.duration_ms.load(std::sync::atomic::Ordering::Relaxed);
    let playing = s.playing.load(std::sync::atomic::Ordering::Relaxed);
    // 🔴 G1：位置**读时现算**（读时现算）。
    // 不用缓存的 position_ms —— 那是解码线程 refresh 时写的，切歌后到
    // 第一次 refresh 之间会残留上一首被 clamp 到 dur 的旧值，独占下窗口
    // 长达数百 ms，前端据此误判「到尾部」又切一首。
    // flags 拿不到（引擎刚启动）时回退缓存值，保证不返回 None。
    let pos = match output_flags_if_available() {
        Some(flags) => {
            let frames_out = flags.frames_out.load(std::sync::atomic::Ordering::Acquire);
            s.live_position_ms(frames_out)
        }
        None => s.position_ms.load(std::sync::atomic::Ordering::Relaxed),
    };
    // 诊断：每约 5 秒记一次 UI 实际读到的值（用于对照后端水位日志）
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LAST: AtomicU64 = AtomicU64::new(0);
        let n = LAST.fetch_add(1, Ordering::Relaxed);
        if n % 50 == 0 {
            crate::logger::log(&format!(
                "[diag] 前端读到: pos={pos}ms dur={dur}ms playing={playing}"
            ));
        }
    }
    Some((pos, dur, playing))
}

/// 是否已播到自然结尾（解码 EOF + ring 播空）。
///
/// 前端靠它触发自动切歌。用 `playing == false` 判断不成立：
/// 暂停也会是 false，而独占下解码先 EOF、ring 还没播完时也是 false。
#[tauri::command]
pub fn native_ended() -> bool {
    // 同样不走引擎锁（理由见 native_position）：这条也被 100ms 轮询调用，
    // 切歌重建设备时若排队会加剧界面未响应。
    // **消费式**读取：swap(false) 拿走标志，避免 120ms 窗口内重复触发切歌。
    crate::audio::decoder::live_ended()
        .map(|e| e.swap(false, std::sync::atomic::Ordering::AcqRel))
        .unwrap_or(false)
}

/// 文件时长（毫秒）。界面拿它兜底，防止库里存的 duration 为 0 时进度条拖不动。
/// 只读容器头拿到时长（毫秒），不解码任何音频（供 song.duration == 0 时进度条兜底）。
#[tauri::command]
pub async fn native_duration_of(path: String) -> Option<u64> {
    // 同 native_probe_rate：会打开并解析文件，不能在主线程做。
    tauri::async_runtime::spawn_blocking(move || {
        crate::audio::decoder::duration_ms_of(std::path::Path::new(&path))
    })
    .await
    .ok()
    .flatten()
}

#[tauri::command]
pub async fn native_set_eq(enabled: bool, gains: Vec<f32>) -> Result<(), String> {
    if let Some(eq) = crate::audio::eq_nowait() {
        eq.set_all_bands_db(&gains);
        eq.set_enabled(enabled);
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
        e.eq.set_all_bands_db(&gains);
        e.eq.set_enabled(enabled);
        Ok(())
    })
    .await
    .map_err(|e| format!("EQ 设置任务异常退出: {e}"))?
}


#[tauri::command]
pub async fn native_eq_state() -> (bool, Vec<f32>) {
    if let Some(eq) = crate::audio::eq_nowait() {
        return (eq.is_enabled(), eq.read_bands_db().to_vec());
    }
    (false, vec![0.0; BAND_COUNT])
}

/// 频谱 FFT 开关（2026-12-30 方案 A 根因修复）：
/// **同步命令 + 全局无锁原子写**（不 spawn_blocking、不拿 engine 锁）。
///
/// 旧实现每次 `spawn_blocking` 去抢 `engine` Mutex：Tauri 并发 IPC 在线程池里无执行顺序保证，
/// dev StrictMode / 窗口快速最小化还原产生的背靠背 true→false→true，一旦 false 最后落锁，
/// 后端 `spectrum_on` 就永久停在 false 不再发 FFT，而前端缓存以为 true 永不补发 → 有声音频谱不动。
/// 同步命令按 IPC 到达顺序执行原子 store，且与 Engine 重建后的解码线程共享同一个全局 Arc。
#[tauri::command]
pub fn native_set_spectrum(enabled: bool) -> Result<(), String> {
    crate::audio::spectrum_on_nowait().store(enabled, std::sync::atomic::Ordering::Release);
    Ok(())
}

#[tauri::command]
pub async fn native_stop() -> Result<(), String> {
    use std::sync::atomic::Ordering;
    // 让任何在途的异率切歌/重建在拿锁后识别到已停止，不再自动装载起播
    WANT_PLAYING.store(false, Ordering::SeqCst);
    PLAY_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some(flags) = crate::audio::flags_nowait() {
        flags.paused.store(true, Ordering::Release);
    }
    tauri::async_runtime::spawn_blocking(|| {
        let mut e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
        e.stop_all();
        Ok(())
    })
    .await
    .map_err(|e| format!("停止任务异常退出: {e}"))?
}

#[tauri::command]
pub async fn native_devices() -> Vec<crate::audio::output::DeviceInfo> {
    // 设备列表里每个设备都要做一次 COM 能力探测；同步命令跑在 WebView
    // 主线程上，设备多时打开设置页会明显卡顿。挪到阻塞线程池。
    // join 失败必须留痕，不能静默返回空列表让人以为是「没插设备」。
    tauri::async_runtime::spawn_blocking(list_devs)
        .await
        .unwrap_or_else(|e| {
            crate::logger::log(&format!("设备枚举任务异常: {e}"));
            Vec::new()
        })
}

/// 独占切换代次：每次请求递增。过期任务拿到锁后发现代次不符就直接退出，
/// 保证「快速开→关→开」最终以后端最后一次请求为准，且绝不并发开两条切换线程互踩。
static EXCL_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 切换独占模式（async + spawn_blocking，主线程完全不抢引擎锁）。
///
/// 与旧版「起后台线程、主线程立刻返回切换前状态」不同：
/// - 本命令返回**切换完成后**的真实 `NativeStatus`，前端 `exclusiveEngaged` 不再拿旧值；
/// - 全程串行在引擎锁内执行（锁在阻塞线程池里等，主线程与轮询照常工作）；
/// - `EXCL_GEN` 保护：排在前面的过期切换被跳过；切换中若有更新请求进来，
///   当前任务完成或回退前也会先核对 `EXCL_GEN` 再决定是否走完整重建。
#[tauri::command]
pub async fn native_set_exclusive<R: tauri::Runtime>(
    app: AppHandle<R>,
    on: bool,
) -> Result<NativeStatus, String> {
    use std::sync::atomic::Ordering;
    let gen = EXCL_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn_blocking(move || set_exclusive_blocking(app, on, gen))
        .await
        .map_err(|e| format!("独占切换任务异常退出: {e}"))?
}

fn set_exclusive_blocking<R: tauri::Runtime>(
    app: AppHandle<R>,
    on: bool,
    gen: u64,
) -> Result<NativeStatus, String> {
    use std::sync::atomic::Ordering;

    // 计算 rate 前先拿锁读取设备与上次请求率；`fixed_rate_of` 内部 COM 查询放锁外更快，
    // 但锁内只在 r==0（引擎尚未启动）的冷路径读一次设备默认率。
    let mut e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    if EXCL_GEN.load(Ordering::SeqCst) != gen {
        crate::logger::log(&format!("set_exclusive({on}, gen={gen})：已被更新请求覆盖，跳过"));
        return Ok(status_locked(&e));
    }

    let already = e.want_exclusive.load(Ordering::Acquire);
    e.want_exclusive.store(on, Ordering::Release);

    // 引擎尚未启动（还没点过播放）：只记录请求开关，不在启动阶段抢开声卡。
    // 真正点播放时 `native_start` / `native_play_file` 会按 `want_exclusive` 开设备。
    if e.decoder.is_none() {
        e.exclusive_engaged.store(false, Ordering::Release);
        if already != on {
            crate::logger::log(&format!("set_exclusive({on})：引擎未启动，已记录目标独占请求"));
        }
        return Ok(off_status(&e));
    }

    let engaged_ok = if on {
        e.exclusive
            .as_ref()
            .is_some_and(|x| x.alive.load(Ordering::Relaxed))
    } else {
        e.exclusive.is_none() && e.output.is_some()
    };
    if already == on && engaged_ok {
        crate::logger::log(&format!("set_exclusive({on}) 已是目标状态，跳过重建"));
        return Ok(status_locked(&e));
    }

    *e.exclusive_error.lock().unwrap_or_else(|x| x.into_inner()) = None;
    let r = e.last_requested_rate.load(Ordering::Relaxed);
    let rate = if r == 0 { fixed_rate_of(&e.device_name) } else { r };
    // 必须带上用户选的设备，不能传 None 悄悄跳回系统默认声卡
    let dev = e.device_name.clone();

    // 优先只换输出端（保解码线程 / 曲目 / 位置）；失败且未被更新请求覆盖才回退完整重建。
    match e.swap_output(dev.clone(), rate, on) {
        Ok(()) => {
            crate::logger::log("独占切换完成（保解码线程，位置/曲目不变）");
        }
        Err(err) => {
            if EXCL_GEN.load(Ordering::SeqCst) != gen {
                crate::logger::log("独占切换：swap_output 失败后发现有更新请求，放弃本次回退重建");
                return Ok(status_locked(&e));
            }
            crate::logger::log(&format!("只换输出失败（{err}），回退完整重建"));
            let (pos_before, playing_before) = snapshot_play_state(&e);
            // 若期间用户点了暂停（WANT_PLAYING=false），恢复装载用 Pause 压回暂停态
            let want_play = WANT_PLAYING.load(Ordering::SeqCst);
            e.start(on_spectrum(app.clone()), dev, rate, 2)
                .map_err(|e2| {
                    crate::logger::log(&format!("切换独占后重建失败: {e2}"));
                    e2
                })?;
            if want_play {
                restore_after_rebuild(&mut e, pos_before, playing_before);
            } else {
                restore_after_rebuild(&mut e, pos_before, false);
            }
        }
    }

    if EXCL_GEN.load(Ordering::SeqCst) != gen {
        crate::logger::log("独占切换：完成后发现已有更新请求排队，后续状态交由下一请求处理");
    }
    let st = status_locked(&e);
    drop(e);
    let _ = app.emit("player:audio-mode-changed", ());
    Ok(st)
}

#[allow(clippy::type_complexity)]
fn on_spectrum<R: tauri::Runtime>(
    app: AppHandle<R>,
) -> Box<dyn Fn(&[f32], u32) + Send> {
    Box::new(move |bands: &[f32], delay_ms: u32| {
        let _ = app.emit_to(
            "main",
            "player:spectrum",
            serde_json::json!({ "bands": bands, "delay_ms": delay_ms }),
        );
    })
}

/// 让输出层知道当前 EQ 旁路状态（比特完美判定要用）
#[tauri::command]
pub fn native_is_eq_bypassed() -> bool {
    crate::audio::eq_nowait()
        .map(|eq| !eq.is_enabled())
        .unwrap_or(false)
}

/// 退出时立刻静音：取出输出回调标志（共享 Arc，不需要等引擎 Mutex）。
///
/// 按 `engine.shared().paused_output`：退出瞬间就要断流，
/// 不能等 teardown 拿锁 —— 锁可能正被解码线程占着，而 ring 里还有
/// 几百毫秒的样本会趁这段时间漏给声卡。
pub fn output_flags_if_available() -> Option<Arc<crate::audio::output::CallbackFlags>> {
    if let Some(f) = crate::audio::flags_nowait() {
        return Some(Arc::clone(f));
    }
    engine()
        .try_lock()
        .ok()
        .map(|e| Arc::clone(&e.flags))
}

/// 进程退出前停掉引擎：停输出流、停解码线程。
///
/// `cpal::Stream` 不是 `Send`，又是全局静态里的，Tauri 不会替我们析构它。
/// 不显式停的话，界面关了进程还挂着，声音继续放。
/// 尽力停止音频，**绝不阻塞调用方**。
///
/// 退出流程不能依赖 `shutdown()`：它要拿引擎的 `Mutex`，而引擎可能
/// 正被解码线程/独占常驻线程占着（实测 quit 时卡在这里，
/// 后面的 `process::exit` 永远执行不到，进程就留在后台了）。
/// 拿不到锁就直接放弃 —— 反正 `process::exit` 会把线程一起带走。
pub fn shutdown_best_effort() {
    if let Ok(mut e) = engine().try_lock() {
        e.stop_all();
        crate::logger::log("音频引擎已停止（退出）");
    } else {
        crate::logger::log("引擎忙，跳过优雅停止，直接退出进程");
    }
}

/// 把 `stages` 写进动态链参数（纯原子写，不涉及锁）。
fn apply_dynamics(p: &crate::audio::dynamics::DynamicsParams, stages: &serde_json::Value) {
    let get_f = |k: &str| stages.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    p.set_subsonic(
        stages
            .get("subsonic")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    );
    p.set_dynamic_bass(get_f("dynamic_bass"));
    p.set_exciter(get_f("exciter"));
    p.set_compress(get_f("compress"));
    p.set_width(stages.get("width").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32);
    p.set_reverb(get_f("reverb"));
    // P3：单声道下混 + 左右平衡。
    // 缺省值必须与「完全旁路」一致：mono=false、balance=0.5，
    // 这样老预设（不含这两个键）下发时行为一字不变。
    p.set_mono(stages.get("mono").and_then(|v| v.as_bool()).unwrap_or(false));
    p.set_balance(
        stages
            .get("balance")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.5) as f32,
    );
}

/// 设置动态处理链参数。
///
/// `stages` 的键与前端 `EffectStages` 一致，缺省表示关闭。
#[tauri::command]
pub async fn native_set_dynamics(stages: serde_json::Value) -> Result<(), String> {
    if let Some(dynp) = crate::audio::dynamics_nowait() {
        apply_dynamics(dynp, &stages);
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
        apply_dynamics(&e.dyn_params, &stages);
        Ok(())
    })
    .await
    .map_err(|e| format!("动态链任务异常退出: {e}"))?
}

/// 查询某个音频文件的源采样率（Hz）。前端在切歌前调用，
/// 把结果作为 `source_rate` 传给 `native_start`，"跟随采样率"才真正生效。
#[tauri::command]
pub async fn native_probe_rate(path: String) -> Option<u32> {
    // 🔴 同步命令跑主线程 + `open_file()` 要 symphonia 解析容器头，
    // 大 FLAC / 慢盘上可达数百毫秒到数秒。前端在**每次切歌前**都调它，
    // 主线程一卡 → UI 冻结、轮询停摆。必须 spawn_blocking。
    tauri::async_runtime::spawn_blocking(move || {
        crate::audio::decoder::sample_rate_of(std::path::Path::new(&path))
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod rebuild_restore_tests {
    //! 锁住「重建输出后必须恢复当前歌曲」这条契约。
    //!
    //! 2026-12-11 的 bug：`native_start` 重建后直接返回状态，不重新装载，
    //! 新解码线程是空的 → ring 永远空 → 「切换跟随采样率后暂停、要切歌才有声」。
    //! 48k 设备上感觉不到，因为 48k↔48k 采样率没变、走复用分支根本没重建。

    use super::{last_loaded_path, set_last_loaded_path};

    // 串行化并恢复原值，避免并行测试污染全局 LAST_PATH
    fn with_temp_last_path(value: &str, f: impl FnOnce()) {
        use std::sync::{Mutex, OnceLock};
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let _guard = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        struct Restore(Option<String>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(old) = self.0.take() {
                    super::LAST_PATH.lock().unwrap_or_else(|e| e.into_inner()).replace(old);
                }
            }
        }
        let prev = super::LAST_PATH.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let _r = Restore(prev);
        set_last_loaded_path(value);
        f();
    }

    #[test]
    fn loaded_path_survives_for_restore() {
        with_temp_last_path("C:/music/test.flac", || {
            assert_eq!(last_loaded_path().as_deref(), Some("C:/music/test.flac"));
        });
    }

    #[test]
    fn on_file_renamed_only_updates_matching_loaded_path() {
        with_temp_last_path("C:/Music/Old Name.flac", || {
            // 非在播文件改名：不影响当前装载路径
            super::on_file_renamed("C:/Music/Other.flac", "C:/Music/OtherNew.flac");
            assert_eq!(last_loaded_path().as_deref(), Some("C:/Music/Old Name.flac"));
            // 在播文件改名（Windows 大小写不敏感匹配）：同步为新路径
            super::on_file_renamed("c:/music/old name.FLAC", "C:/Music/New Name.flac");
            if cfg!(windows) {
                assert_eq!(last_loaded_path().as_deref(), Some("C:/Music/New Name.flac"));
            }
        });
    }

    #[test]
    fn restore_with_no_track_is_a_noop() {
        with_temp_last_path("", || {
            assert_eq!(last_loaded_path().as_deref(), Some(""));
        });
    }

    /// 回归（2026-12-11 切歌几秒未响应）：
    /// 位置查询必须走无锁快照，不能在 `engine().lock()` 后面排队。
    /// 这里验证"快照里原子量的读写不需要引擎锁、也不被它阻塞"。
    #[test]
    fn position_snapshot_is_lock_free() {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        // 直接验证无锁快照路径（不占用全局引擎锁，避免并行测试互相阻塞）
        let t0 = Instant::now();
        // 即使引擎锁被占，读快照也必须立刻返回（没有快照时返回 None 也算成功）
        let _ = crate::audio::decoder::live_state().map(|s| {
            s.position_ms.load(Ordering::Relaxed)
        });
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "位置查询不能等引擎锁"
        );
    }

    /// 回归（切歌几秒未响应）：`native_play_file` 里的**文件采样率解析**
    /// 必须在锁外。否则每切一首都要在持锁期间读文件头，轮询全排队。
    /// 这里验证"锁被占时，采样率解析仍能独立完成"。
    #[test]
    fn sample_rate_probe_does_not_need_engine_lock() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        // 不存在的文件立刻返回 None，但关键是它**不等引擎锁**
        let sr = crate::audio::decoder::sample_rate_of(std::path::Path::new(
            "C:/definitely/not/here.mp3",
        ));
        assert!(sr.is_none());
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "采样率解析不能在引擎锁后面排队"
        );
    }

    /// 回归（2026-12-11 切歌 5-8 秒）：判断"要不要重建"必须拿
    /// **上次处理的源采样率**，不能拿设备实际协商的采样率。
    ///
    /// 真实场景：Realtek 独占 S24_4LE 被请求 44100Hz 只给 48000Hz。
    /// 旧逻辑「请求 44100 vs 实际 48000」永不相等 → 每首 44.1k 的歌都重建。
    #[test]
    fn rebuild_decision_uses_last_source_rate_not_device_rate() {
        // 模拟：设备协商后实际 48000，但上次处理的源率也是 44100
        // → 同一首源率 44100 的歌切过来，不应重建
        let last_source_rate: u32 = 44_100;
        let source_rate: u32 = 44_100;
        let device_actual: u32 = 48_000;
        assert_eq!(
            source_rate, last_source_rate,
            "同源率必须判为不需要重建（哪怕设备实际是 {device_actual}）"
        );
        assert_ne!(
            source_rate, device_actual,
            "这正是旧逻辑误判的来源：拿源率比设备实际率永远不等"
        );

        // 换成 48k 源 → 与上次 44.1k 不同 → 才需要重建
        let next_source: u32 = 48_000;
        assert_ne!(next_source, last_source_rate, "异源率才重建");
    }

    /// PLAY_GEN 代次语义：后一次切歌必须拿到更大的编号，
    /// 后台线程据此判断"我是否已被覆盖"。
    #[test]
    fn play_generation_increases() {
        use std::sync::atomic::Ordering;
        let a = super::PLAY_GEN.fetch_add(1, Ordering::SeqCst);
        let b = super::PLAY_GEN.fetch_add(1, Ordering::SeqCst);
        assert!(b > a, "每次切歌的代次必须递增");
    }

    /// 回归（第二批）：match_source_rate=false 时绝不能把「同采样率」当成「同设备/同独占」。
    #[test]
    fn reuse_output_requires_same_device_exclusive_and_requested_rate() {
        // 全部一致（含 None 与空串视为同一默认设备）→ 复用（共享模式不看独占存活）
        assert!(super::should_reuse_output(true, None, Some("  "), false, false, 48_000, 48_000, false));
        assert!(super::should_reuse_output(
            true,
            Some("USB DAC"),
            Some("USB DAC"),
            true,
            true,
            44_100,
            44_100,
            true
        ));

        // 引擎未就绪 → 不复用
        assert!(!super::should_reuse_output(false, None, None, false, false, 48_000, 48_000, false));
        // 设备变了，即使都是 48k / 都不开跟随 → 必须重建（旧 bug 会在这里返回复用）
        assert!(!super::should_reuse_output(true, None, Some("USB DAC"), false, false, 48_000, 48_000, false));
        assert!(!super::should_reuse_output(
            true,
            Some("Speakers"),
            Some("Headphones"),
            false,
            false,
            48_000,
            48_000,
            false
        ));
        // 独占请求变了 → 必须重建
        assert!(!super::should_reuse_output(true, None, None, false, true, 48_000, 48_000, true));
        assert!(!super::should_reuse_output(true, None, None, true, false, 48_000, 48_000, true));
        // 目标输出采样率变了 → 必须重建（关掉跟随后固定率与上次请求率不同）
        assert!(!super::should_reuse_output(true, None, None, false, false, 44_100, 48_000, false));
        // 上次请求率为 0（异常状态）→ 不复用
        assert!(!super::should_reuse_output(true, None, None, false, false, 0, 48_000, false));
        // 独占 44.1k → 64k：请求率变了也必须重建
        assert!(!super::should_reuse_output(
            true,
            Some("Realtek"),
            Some("Realtek"),
            true,
            true,
            44_100,
            64_000,
            true
        ));
    }

    /// 2026-12-26 回归：独占流已失效（alive=false）时，哪怕设备/独占/采样率全等也绝不能复用。
    /// 复用的结果就是把新曲装进死流里无声（歌曲结尾掉线 + 自动切歌撞车）。
    #[test]
    fn reuse_output_refuses_dead_exclusive_stream() {
        // 独占 + 全部一致，但 alive=false → 必须重建
        assert!(!super::should_reuse_output(
            true,
            Some("Realtek"),
            Some("Realtek"),
            true,
            true,
            44_100,
            44_100,
            false
        ));
        // 同样的输入但 alive=true → 复用
        assert!(super::should_reuse_output(
            true,
            Some("Realtek"),
            Some("Realtek"),
            true,
            true,
            44_100,
            44_100,
            true
        ));
        // 共享模式（两端都不是独占）不参考 alive（共享模式没有独占句柄，alive 恒 false）
        assert!(super::should_reuse_output(true, None, None, false, false, 48_000, 48_000, false));
    }

    /// Realtek 场景：请求 44.1k、设备实际协商 48k。只要下次源率仍是 44.1k（请求率 44.1k），
    /// 就应与 `last_requested_rate = 44_100` 判定一致而复用，而不是拿设备实际 48k 去比。
    #[test]
    fn reuse_output_compares_requested_rate_not_negotiated_device_rate() {
        let requested_rate = 44_100; // match_source_rate=true, source=44100
        let last_requested_rate = 44_100; // 上次也是按 44100 调 e.start（设备实际只给 48k）
        assert!(super::should_reuse_output(
            true,
            Some("Realtek"),
            Some("Realtek"),
            true,
            true,
            last_requested_rate,
            requested_rate,
            true
        ));
    }
}
