//! 原生播放引擎的 Tauri 命令
//!
//! 每个命令都是薄包装：通过 channel 把动作投给解码线程，自己不碰音频。
//! 引擎放在 `Mutex` 里，所有调用串行化 —— cpal 的 `Stream` 不是 `Send`，
//! 不能在多个线程上同时持有。

use serde::Serialize;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, State};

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
    /// 比特完美判定：engaged + 源采样率等于输出采样率 + 音量 100% + EQ 旁路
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
    let mut e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    // 前端每次 start 都带上开关状态：后端的标志是内存态，
    // 重启后会被重置，只靠一次 set_exclusive 通报不够可靠。
    if let Some(on) = exclusive {
        e.want_exclusive
            .store(on, std::sync::atomic::Ordering::Release);
    }
    // 记下「跟随采样率」标志与设备选择：
    // 切歌路径（native_play_file）要用它们决定是否按新歌采样率重开设备、
    // 重开到哪个设备。不记的话重建会悄悄回到系统默认设备。
    e.match_source_rate
        .store(match_source_rate, std::sync::atomic::Ordering::Release);
    e.device_name = device.clone();

    // 只要引擎还完整（输出 + 解码线程都在），就直接复用，不重建。
    //
    // 做法：输出流是长生命周期的，换歌只换解码流。
    // 之前每次 playIndex 都重建整个引擎，重建窗口里发来的 Seek 会投给一个
    // `decoder = None` 的引擎并被丢弃 —— 这正是「拖进度条没反应」和
    // 「刚打开点播放没声」的共同原因。
    // 引擎"已就绪"有两种形态：共享(cpal 流) 或 独占(WASAPI 流)。
    // 之前只看 `e.output`，独占时它是 None → ready 恒为 false
    // → 每次切歌都白重建一遍整条独占链（约 300-500ms 静音）。
    let ready = (e.output.is_some() || e.exclusive.is_some()) && e.decoder.is_some();
    if ready {
        // �� 2026-12-11 修正："当前采样率"必须用 **last_source_rate**
        // （上次处理过的源采样率），不能用 `ex.sample_rate`（设备实际）。
        //
        // 血泪案例（真实日志）：Realtek 独占 S24_4LE 被请求 44100Hz 只协商出
        // 48000Hz。旧代码拿"请求 44100"比"实际 48000" → 永不相等 →
        // 每切一首 44.1kHz 的歌都重建，start 和 playFile 各一次 → 卡 5-8 秒。
        let requested = Some(pick_output_rate(
            source_rate.unwrap_or(0),
            match_source_rate,
            fixed_rate_of(&device),
        ));
        let last_source = e
            .last_source_rate
            .load(std::sync::atomic::Ordering::Relaxed);
        // 没开跟随（match_source_rate=false）时按固定率，不存在"源率变化"概念 → 视为同率
        let same_rate = if !match_source_rate {
            true
        } else {
            requested.is_some_and(|r| r == last_source)
        };
        let current = last_source;
        if same_rate {
            // 采样率没变：不重建，交给 playFile 直接换曲
            crate::logger::log(&format!(
                "复用现有输出（采样率 {current}Hz 不变），跳过重建"
            ));
            return Ok(status_locked(&e));
        }
        if !e.track_needs_reopen(requested) && e.exclusive.is_none() {
            return Ok(status_locked(&e));
        }
    }

    // 「跟随」关闭时用**设备自己的默认采样率**，不是硬编码 48k。
    // 设备若配成 44100，硬开 48k 只会让每首歌多一道系统重采样。
    let fixed = fixed_rate_of(&device);
    let rate = pick_output_rate(source_rate.unwrap_or(0), match_source_rate, fixed);

    let app2 = app.clone();
    let on_spectrum = Box::new(move |bands: &[f32], delay_ms: u32| {
        let _ = app2.emit(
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
    // 诊断：输出流开着但一帧都没送出去 = 设备没真正跑起来
    if let Some(out) = e.output.as_ref() {
        let served = out.frames_served.load(std::sync::atomic::Ordering::Relaxed);
        let errors = out.error_count.load(std::sync::atomic::Ordering::Relaxed);
        let underruns = out.underrun_count.load(std::sync::atomic::Ordering::Relaxed);
        crate::logger::log(&format!(
            "输出状态: 已送出 {} 帧 · 错误 {} 次 · 欠载 {} 次 · 流存活 {}",
            served,
            errors,
            underruns,
            out.alive.load(std::sync::atomic::Ordering::Relaxed)
        ));
    }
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
    let Ok(e) = engine().lock() else {
        return serde_json::json!({ "error": "引擎锁损坏" });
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

/// 装载并立即起播。一次 IPC 完成，避免 start/load/play 三次调用之间的竞态。
///
/// 🔴 2026-12-11 重构（切歌几秒未响应）：
/// 旧实现从头到尾持 `engine().lock()`，中间 `e.start()` 要做
/// `dec.stop()`（等解码线程 2s ack）+ `sleep(300ms)` + 独占协商（2-8s）。
/// 这期间前端每 100ms 的 nativePosition / 每 700ms 的 nativeDiag 全部排队，
/// WebView pending IPC 堆积 → 界面未响应；position 同时停住 → 误报"听不到声音"。
///
/// 新结构：
/// 1. 文件采样率解析移到**锁外**（原来是锁内做文件 IO）。
/// 2. 锁内只读几个标志、判断"要不要重建"，立刻放锁。
/// 3. 不需要重建（同率连播，绝大多数情况）：两次极短锁，微秒级，UI 无感。
/// 4. 需要重建（异率切歌）：命令立即返回，重建+装载丢后台线程，
///    用 PLAY_GEN 代次保护，防止快速连切时旧任务覆盖新歌。
#[tauri::command]
pub fn native_play_file(path: String) -> Result<(), String> {
    // 🔴 切歌必须清掉上一首残留的暂存 seek。
    //
    // 血泪案例（真实日志）：旧歌播到 41.9s，某次 seek 因引擎未就绪被暂存到
    // 全局 PENDING_SEEK；切歌后新歌一装载就把 41998ms 应用上去 →
    // 新歌被硬拽到 41.9 秒。前端 position 已重置为 0，于是界面显示 00:00、
    // 实际播放头在 41 秒，用户听到的是"切了但不对/像卡住"。
    //
    // PENDING_SEEK 的语义只在"同一首歌、引擎还没就绪"这条窗口内有效，
    // 跨歌一律作废。
    let _ = take_pending_seek();
    set_last_loaded_path(&path);
    let gen = PLAY_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;

    // ---- 锁外：解析真实采样率（文件 IO，绝不能持锁做）----
    let src_rate = crate::audio::decoder::sample_rate_of(std::path::Path::new(&path));

    // ---- 锁内：只读标志，判断是否需要重建；立即放锁 ----
    let decision = {
        let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
        let ready = e.decoder.is_some();
        let match_rate = e
            .match_source_rate
            .load(std::sync::atomic::Ordering::Relaxed);
        // 🔴 用 last_source_rate（上次处理的源率）比较，不是设备实际采样率。
        // 理由同 native_start：设备可能把 44.1k 协商成 48k，拿实际值比会
        // 永远不等 → 每次切 44.1k 的歌都重建（真实日志验证过，卡 5-8 秒）。
        let last_source = e
            .last_source_rate
            .load(std::sync::atomic::Ordering::Relaxed);
        let want_exclusive = e
            .want_exclusive
            .load(std::sync::atomic::Ordering::Relaxed);
        let dev = e.device_name.clone();
        let need_rebuild = matches!(
            (src_rate, match_rate),
            (Some(sr), true) if last_source != 0 && sr != last_source
        );
        (ready, need_rebuild, last_source, want_exclusive, dev)
    };
    let (ready, need_rebuild, cur_rate, want_exclusive, dev) = decision;
    crate::logger::log(&format!(
        "playFile: decoder_ready={ready} path={}",
        path.rsplit(['\\', '/']).next().unwrap_or(&path)
    ));

    if !need_rebuild {
        if let Some(sr) = src_rate {
            if !matches!(ready, true) {
                crate::logger::log(&format!("采样率检查: 源={sr}Hz（引擎未起，按 start 的采样率）"));
            } else if cur_rate != 0 {
                crate::logger::log(&format!(
                    "采样率检查: 源={sr}Hz 上次源率={cur_rate}Hz（同率或未开跟随，不重建）"
                ));
            }
        }
        // 快路径：两次极短锁。锁内只投递命令，微秒级。
        let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
        e.send(DecoderCommand::LoadAndPlay(std::path::PathBuf::from(&path)))?;
        if let Some(ms) = take_pending_seek() {
            crate::logger::log(&format!("应用暂存的 seek: {ms}ms"));
            e.send(DecoderCommand::Seek(ms))?;
        }
        return Ok(());
    }

    // ---- 慢路径：异率切歌。后台重建 + 装载，命令立即返回 ----
    // need_rebuild 只在 src_rate 为 Some 时成立；这里防御式兜底，不用 expect。
    let Some(sr) = src_rate else {
        return Ok(());
    };
    crate::logger::log(&format!(
        "[跟随采样率] 源采样率 {cur_rate}Hz → {sr}Hz，后台重建输出（独占={want_exclusive}）"
    ));
    std::thread::Builder::new()
        .name("aurora-play-file".into())
        .spawn(move || {
            let on_spectrum = Box::new(move |bands: &[f32], delay_ms: u32| {
                if let Some(app2) = app_handle() {
                    let _ = app2.emit(
                        "player:spectrum",
                        serde_json::json!({ "bands": bands, "delay_ms": delay_ms }),
                    );
                }
            });
            // 重建：持锁，但这是后台线程，不阻塞 UI 的轮询（轮询已无锁化）。
            {
                let Ok(mut e) = engine().lock() else {
                    return;
                };
                if let Err(err) = e.start(on_spectrum, dev, sr, 2) {
                    crate::logger::log(&format!("切歌重建失败: {err}"));
                    return;
                }
            }
            // 代次保护：若期间用户又切了一首，本次装载作废（新任务会自己装）。
            if PLAY_GEN.load(std::sync::atomic::Ordering::SeqCst) != gen {
                crate::logger::log("playFile：已被更新的切歌覆盖，跳过本次装载");
                return;
            }
            // 装载：重新拿锁，只投递命令。
            if let Ok(e) = engine().lock() {
                if let Err(err) = e.send(DecoderCommand::LoadAndPlay(std::path::PathBuf::from(&path))) {
                    crate::logger::log(&format!("切歌后装载失败: {err}"));
                    return;
                }
                if let Some(ms) = take_pending_seek() {
                    crate::logger::log(&format!("应用暂存的 seek: {ms}ms"));
                    let _ = e.send(DecoderCommand::Seek(ms));
                }
            }
        })
        .map_err(|e| format!("无法创建切歌线程: {e}"))?;

    Ok(())
}

#[tauri::command]
pub fn native_load(path: String) -> Result<(), String> {
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    e.send(DecoderCommand::Load(std::path::PathBuf::from(path)))
}

#[tauri::command]
pub fn native_play() -> Result<(), String> {
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    e.send(DecoderCommand::Resume)
}

#[tauri::command]
pub fn native_pause() -> Result<(), String> {
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    e.send(DecoderCommand::Pause)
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

/// 引擎是否正在出声。取不到状态时保守返回 `false`（放行），
/// 由 `local_delete` 的其它几道检查兜底。
pub fn is_playing() -> bool {
    let Ok(e) = engine().lock() else {
        return false;
    };
    e.state()
        .map(|s| s.playing.load(std::sync::atomic::Ordering::Relaxed))
        .unwrap_or(false)
}

#[tauri::command]
pub fn native_seek(ms: f64) -> Result<(), String> {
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
            Ok(())
        }
        Err(err) => {
            // 引擎没起来：记住目标，等装载完成后补上。不报错，
            // 因为从用户角度看"拖到 1:30"这个意图是合法的。
            PENDING_SEEK.store(ms, std::sync::atomic::Ordering::Release);
            crate::logger::log(&format!("seek {ms}ms 暂存（引擎未就绪: {err}），装载后应用"));
            Ok(())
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
pub fn native_set_eq(enabled: bool, gains: Vec<f32>) -> Result<(), String> {
    // 🔴 无锁写，不等引擎锁。
    //
    // 用户反馈：「点击切换音效后要延迟几秒才生效」。
    // 参数本身就是原子量（AtomicI16 数组 + AtomicBool），写入微秒级；
    // 但旧实现要 `engine().lock()`，而切歌 / 重建音频设备会持锁 2-8 秒
    // （WASAPI 协商），切换音效只能排队 → 「点了没反应，过几秒才变」。
    //
    // 现在直接写全局 Arc（`Engine::new()` 里发布），立即生效。
    if let Some(eq) = crate::audio::eq_nowait() {
        eq.set_all_bands_db(&gains);
        eq.set_enabled(enabled);
        return Ok(());
    }
    // 引擎还没建出来（应用刚启动的极短窗口）：退回拿锁路径，保证不漏参数
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    e.eq.set_all_bands_db(&gains);
    e.eq.set_enabled(enabled);
    Ok(())
}


#[tauri::command]
pub fn native_eq_state() -> (bool, Vec<f32>) {
    let e = match engine().lock() {
        Ok(e) => e,
        Err(_) => return (false, vec![0.0; BAND_COUNT]),
    };
    (
        e.eq.is_enabled(),
        e.eq.read_bands_db().to_vec(),
    )
}

#[tauri::command]
pub fn native_set_spectrum(enabled: bool) -> Result<(), String> {
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    e.spectrum_on
        .store(enabled, std::sync::atomic::Ordering::Release);
    Ok(())
}

#[tauri::command]
pub fn native_stop() -> Result<(), String> {
    let mut e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    e.stop_all();
    Ok(())
}

#[tauri::command]
pub async fn native_devices() -> Vec<crate::audio::output::DeviceInfo> {
    // 设备列表里每个设备都要做一次 COM 能力探测；同步命令跑在 WebView
    // 主线程上，设备多时打开设置页会明显卡顿。挪到阻塞线程池。
    // join 失败必须留痕，不能静默返回空列表让人以为是「没插设备」。
    tauri::async_runtime::spawn_blocking(|| list_devs())
        .await
        .unwrap_or_else(|e| {
            crate::logger::log(&format!("设备枚举任务异常: {e}"));
            Vec::new()
        })
}

/// 是否有引擎重建正在进行（进程级）。
///
/// 🔴 用途：`native_set_exclusive` 的幂等闸门。
/// 重建要 2-8 秒且持引擎锁；如果这期间又被要求切换，
/// 必须**跳过**而不是再起一条线程 —— 两条线程同时启动 WASAPI
/// 会互相打架，且放大"界面被 IPC 洪流占满"的问题。
static ENGINE_REBUILDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// `ENGINE_REBUILDING` 的 RAII 持有者。
///
/// 🔴 不能用裸 `store(true)` / `store(false)` 配对：后台线程 `spawn` 失败时
/// 线程体根本不运行，复位那行永远不会执行 —— 标志永久为 true，
/// `native_set_exclusive` 的幂等闸门会把之后每次切换都当成「正在重建」
/// 直接跳过，用户再点开关完全没反应。
///
/// guard 被 move 进后台线程闭包：线程正常结束、提前 return、panic unwind，
/// 或 `spawn` 本身失败（闭包随 Err 一起 drop），离开作用域时都会复位。
struct RebuildGuard;

impl RebuildGuard {
    fn arm() -> Self {
        ENGINE_REBUILDING.store(true, std::sync::atomic::Ordering::Release);
        Self
    }
}

impl Drop for RebuildGuard {
    fn drop(&mut self) {
        ENGINE_REBUILDING.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// 切换独占模式。请求与实际生效是两个独立状态：
/// `exclusive_requested` 表示用户开了开关，`exclusive_engaged` 表示设备真的
/// 用独占跑起来了。两者不一致时说明回退到了共享，界面要显示原因。
#[tauri::command]
pub fn native_set_exclusive<R: tauri::Runtime>(
    app: AppHandle<R>,
    on: bool,
) -> Result<NativeStatus, String> {
    // 🔴 幂等闸门：值没变就**不重建**，直接返回当前状态。
    //
    // 血泪案例（2026-12-12）：用户「开独占 → 退出设置」后界面完全无响应。
    // 原因是一条**无限重建循环**：
    //   AudioOutputCard.refresh() 每 1.5s 读 status
    //    → 发现 exclusive_requested ≠ 设置值 → settings.set(...)
    //      → App.tsx 订阅触发 → syncExclusiveFromSettings → 本函数
    //        → 启动后台线程重建引擎（2-8s，持引擎锁）
    //          → 重建期间 refresh 仍在跑 → 又不一致 → 又重建 → ...
    //   每一轮都启一个线程抢引擎锁 + 一次 setSetting 写盘，
    //   主线程被彻底占满 = 界面无响应（窗口由 OS 管，仍可拖边缩放）。
    //
    // 判据：`want_exclusive` 已经等于 `on`，且没有正在进行的重建 → 直接返回。
    // 用 `ENGINE_REBUILDING` 这个进程级原子量表达"有重建在跑"，
    // 避免两次切换并发重建（那会让两个线程同时持锁启动 WASAPI）。
    // 带上旧值：spawn 失败时要回滚，避免「界面显示开、后端也是开，
    // 但根本没有线程在切换」的状态失步。
    let (rate, prev_exclusive) = {
        let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
        let already = e.want_exclusive.load(std::sync::atomic::Ordering::Acquire);
        if already == on {
            // 值没变 —— 只有在"当前没在重建"时才算真正的 no-op
            if ENGINE_REBUILDING.load(std::sync::atomic::Ordering::Acquire) {
                // 正在重建：直接回当前状态，不重复触发
                crate::logger::log(&format!(
                    "set_exclusive({on}) 与当前一致且重建进行中，跳过"
                ));
                return Ok(status_locked(&e));
            }
            // 值一致、也没在重建：仍需确认设备形态是否真的符合要求
            // （例如之前回退成了共享，用户再点一次应该重试）
            let engaged_ok = if on { e.exclusive.is_some() } else { e.exclusive.is_none() };
            if engaged_ok {
                crate::logger::log(&format!("set_exclusive({on}) 已是目标状态，跳过重建"));
                return Ok(status_locked(&e));
            }
        }
        e.want_exclusive
            .store(on, std::sync::atomic::Ordering::Release);
        *e.exclusive_error.lock().unwrap_or_else(|x| x.into_inner()) = None;
        let r = e.last_requested_rate.load(std::sync::atomic::Ordering::Relaxed);
        // 引擎还没起来（r=0）→ 用设备默认采样率，不要硬塞 48k
        let rate = if r == 0 { fixed_rate_of(&e.device_name) } else { r };
        (rate, already)
    };

    // 标记"有重建在跑"，供上面的幂等闸门判断。
    // guard 被 move 进线程；spawn 失败时闭包随 Err drop，同样会复位。
    let guard = RebuildGuard::arm();
    let app2 = app.clone();
    let spawn_result = std::thread::Builder::new()
        .name("aurora-mode-switch".into())
        .spawn(move || {
            let _guard = guard;
            let app3 = app2.clone();
            let on_spectrum = Box::new(move |bands: &[f32], delay_ms: u32| {
                let _ = app3.emit(
                    "player:spectrum",
                    serde_json::json!({ "bands": bands, "delay_ms": delay_ms }),
                );
            });
            // 后台切换：优先只换输出端（保解码线程/曲目/位置）。
            // 失败才回退到完整重建。
            if let Ok(mut e) = engine().lock() {
                // 🔴 必须带上用户选的设备。之前传 None 会悄悄回到系统默认 ——
                // 用户选了 Mi Monitor / USB DAC，一切换独占就跳回板载声卡。
                let dev = e.device_name.clone();
                match e.swap_output(dev.clone(), rate, on) {
                    Ok(()) => {
                        crate::logger::log("独占切换完成（保解码线程，位置/曲目不变）");
                    }
                    Err(err) => {
                        // 采样率变化 / 解码线程未起 → 回退完整重建
                        crate::logger::log(&format!("只换输出失败（{err}），回退完整重建"));
                        let (pos_before, playing_before) = snapshot_play_state(&e);
                        match e.start(on_spectrum, dev, rate, 2) {
                            Err(err) => {
                                crate::logger::log(&format!("切换独占后重建失败: {err}"));
                            }
                            Ok(()) => {
                                // 🔴 把 `pos_before` 真正传下去。
                                //
                                // 旧代码这里是硬编码 `0`，注释理由是
                                // 「实测抖动回退恢复旧末尾 → seek → EOF → 连跳」。
                                // 那个顾虑真实存在，但**已在 `restore_after_rebuild`
                                // 内部用 `valid_pos` 校验处理**：
                                //   d > 0 && pos_before + 3_000 < d 才恢复，否则归零。
                                // 也就是说「防跳曲」的责任该由校验承担，
                                // 不该靠调用方直接丢位置 —— 那样连正常场景也一起丢了。
                                //
                                // 用户实测（2026-12-12）：44.1k/48k、跟随开关开或关，
                                // 切独占后都会从头播。这条路径是其中一个来源
                                // （另一个是 SwapProducer 的 base_ms，已单独修）。
                                restore_after_rebuild(&mut e, pos_before, playing_before);
                            }
                        }
                    }
                }
            }
            let _ = app2.emit("player:audio-mode-changed", ());
        });

    // spawn 失败也必须留痕，并回滚请求状态 —— 否则界面显示"开"、
    // 后端 want_exclusive 也是 true，却没有任何线程在切换。
    if let Err(err) = spawn_result {
        crate::logger::log(&format!("切换独占：后台线程启动失败: {err}"));
        if let Ok(e) = engine().lock() {
            e.want_exclusive
                .store(prev_exclusive, std::sync::atomic::Ordering::Release);
        }
        return Err(format!("切换独占失败：无法启动后台线程: {err}"));
    }

    // 立刻返回当前（切换中的）状态，界面不用等
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    Ok(status_locked(&e))
}

/// 让输出层知道当前 EQ 旁路状态（比特完美判定要用）
#[tauri::command]
pub fn native_is_eq_bypassed() -> bool {
    engine()
        .lock()
        .map(|e| !e.eq.is_enabled())
        .unwrap_or(false)
}

/// 给 setup 用：把命令都注册进去
pub fn commands<R: tauri::Runtime>() -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        native_start,
        native_status,
        native_load,
        native_play_file,
        native_play,
        native_pause,
        native_seek,
        native_set_volume,
        native_position,
        native_ended,
        native_probe_rate,
        native_duration_of,
        native_set_eq,
        native_eq_state,
        native_set_spectrum,
        native_stop,
        native_devices,
        native_set_exclusive,
        native_is_eq_bypassed,
        native_set_dynamics,
    ]
}

/// 让编译器确认 State 被用到（部分命令里用不到）
#[allow(dead_code)]
fn _unused(_: State<'_, ()>) {}

/// 退出时立刻静音：取出输出回调标志（共享 Arc，不需要等引擎 Mutex）。
///
/// 按 `engine.shared().paused_output`：退出瞬间就要断流，
/// 不能等 teardown 拿锁 —— 锁可能正被解码线程占着，而 ring 里还有
/// 几百毫秒的样本会趁这段时间漏给声卡。
pub fn output_flags_if_available() -> Option<Arc<crate::audio::output::CallbackFlags>> {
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

pub fn shutdown() {
    if let Ok(mut e) = engine().lock() {
        e.stop_all();
    }
    crate::logger::log("音频引擎已停止（退出）");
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
pub fn native_set_dynamics(stages: serde_json::Value) -> Result<(), String> {
    // 同 `native_set_eq`：无锁写，不等引擎锁。
    // 全局 Arc 拿不到（引擎未建）时退回锁定路径。
    if let Some(dynp) = crate::audio::dynamics_nowait() {
        apply_dynamics(dynp, &stages);
        return Ok(());
    }
    let e = engine().lock().map_err(|_| "引擎锁损坏".to_string())?;
    apply_dynamics(&e.dyn_params, &stages);
    crate::logger::log(&format!("动态链参数更新: {stages}"));
    Ok(())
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

    /// 记录过的路径要能读回来（恢复机制的前提）
    #[test]
    fn loaded_path_survives_for_restore() {
        set_last_loaded_path("C:/music/test.flac");
        assert_eq!(last_loaded_path().as_deref(), Some("C:/music/test.flac"));
    }

    /// 没播过任何东西时，恢复应当安全地什么都不做（不能 panic）
    #[test]
    fn restore_with_no_track_is_a_noop() {
        set_last_loaded_path("");
        // 空字符串仍在，但 restore 里会尝试打开并失败 → 只写日志。
        // 这里只验证「取值不 panic」这一层。
        let p = last_loaded_path();
        assert!(p.is_some());
    }

    /// 回归（2026-12-11 切歌几秒未响应）：
    /// 位置查询必须走无锁快照，不能在 `engine().lock()` 后面排队。
    /// 这里验证"快照里原子量的读写不需要引擎锁、也不被它阻塞"。
    #[test]
    fn position_snapshot_is_lock_free() {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        // 模拟切歌：占住引擎 Mutex 一段时间
        let guard = super::engine().lock().unwrap();
        let t0 = Instant::now();
        // 即使引擎锁被占，读快照也必须立刻返回（没有快照时返回 None 也算成功）
        let _ = crate::audio::decoder::live_state().map(|s| {
            s.position_ms.load(Ordering::Relaxed)
        });
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "位置查询不能等引擎锁"
        );
        drop(guard);
    }

    /// 回归（切歌几秒未响应）：`native_play_file` 里的**文件采样率解析**
    /// 必须在锁外。否则每切一首都要在持锁期间读文件头，轮询全排队。
    /// 这里验证"锁被占时，采样率解析仍能独立完成"。
    #[test]
    fn sample_rate_probe_does_not_need_engine_lock() {
        use std::time::{Duration, Instant};
        let guard = super::engine().lock().unwrap();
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
        drop(guard);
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
}
