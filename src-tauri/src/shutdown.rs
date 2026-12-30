//! 退出流程。
//!
//! 做法是**把"想退出"和"真退出"分开**：
//!
//! 1. `QuitGate`（一个 AtomicBool）是所有退出入口的唯一真相源。
//!    X 按钮 / 托盘 Quit / 任务管理器关窗 / 看门狗，谁先到谁把它置位，
//!    后来者直接返回 —— 从根上杜绝"两条路径同时 teardown"。
//! 2. `app.exit(0)` 是优雅退出的请求。它让 Tauri 走 `RunEvent::Exit`，
//!    那才是所有退出方式（含托盘 Quit，它根本不碰窗口）的**唯一汇聚点**。
//!    `std::process::exit` 恰好相反：它不跑任何 RunEvent、不跑析构。
//! 3. 清理分两层，且**先静音**：退出瞬间把 `paused` 置位，输出回调立刻
//!    写静音，避免 ring 里几百毫秒的残余样本在 teardown 期间漏出去。
//!    然后才发 `AudioCmd::Shutdown`、停 cpal 流。
//! 4. 清理是**有界的**：
//!    拿不到引擎锁就放弃，绝不无限等 —— 但绝不因此提前 `process::exit`。
//!    只有"已经请求退出、过了宽限期还没走掉"才强杀兜底。
//!
//! 本项目的额外历史背景：`lyrics` 窗口在 `tauri.conf` 里 `visible:false`，
//! 从启动就存在。主窗关掉后它仍在 → Tauri 认为"还有窗口"就不结束事件
//! 循环，界面没了、歌还在放、进程留着（2026-12-11 用户报告）。
//! 若歌词窗是运行时创建/销毁的，就没有这个坑；我们必须在退出时显式
//! `destroy()` 它。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

/// 所有退出入口共享的门闩。置位后不可撤销。
static QUIT_GATE: AtomicBool = AtomicBool::new(false);

pub fn quitting() -> bool {
    QUIT_GATE.load(Ordering::Acquire)
}

/// 把门闩置位。第一个返回 true，后续全部返回 false。
pub fn arm() -> bool {
    !QUIT_GATE.swap(true, Ordering::SeqCst)
}

fn log(msg: &str) {
    crate::logger::log(msg);
}

/// Step 1 — 立刻静音，不等锁、不阻塞。
/// 退出路径里做的
/// `engine.shared().paused_output.store(true, Ordering::Release)`。
pub fn silence_immediately() {
    // flags 是 Arc<CallbackFlags>，取它不需要引擎 Mutex。
    // 这里用 try_lock 拿一次引擎，只为取到 Arc；拿不到就算了 —— 真在
    // 播放时引擎锁被解码线程占着是常态，退出的静音交给 stop_all 兜底。
    if let Some(flags) = crate::native_playback::output_flags_if_available() {
        flags.paused.store(true, Ordering::Release);
        log("退出：输出已置静音");
    }
}

/// Step 2 — 收掉歌词与任务栏迷你窗。必须在 app.exit 之前：
/// 它们是 `visible:false` 的预建窗口，不 destroy 掉 Tauri 不会结束循环。
pub fn destroy_lyrics_window(app: &AppHandle) {
    for label in ["lyrics", "mini"] {
        if let Some(w) = app.get_webview_window(label) {
            match w.destroy() {
                Ok(()) => log(&format!("退出：{label} 窗口已销毁")),
                Err(e) => log(&format!("退出：{label} 窗口销毁失败（忽略）: {e}")),
            }
        }
    }
}

/// Step 3 — 尽力停音频。有界：只 try_lock，拿不到就放弃。
/// 对应的动作 —— 它们等解码线程最多 2 秒，
/// 我们这里更保守（不阻塞 webview 命令线程），交给进程退出带走线程。
pub fn stop_audio_best_effort() {
    crate::native_playback::shutdown_best_effort();
}

/// 请求优雅退出。所有入口（命令 / 窗口事件 / 看门狗）都走这里。
///
/// 🔴 关键顺序：先 arm 门闩 → 做能做的清理 → `app.exit(0)`。
/// `app.exit` 才能让 Tauri 走 `RunEvent::Exit`，那里有最终清理。
/// 强杀兜底单独放在 `arm_watchdog`，且只在宽限期后用。
pub fn request_quit(app: &AppHandle, reason: &str) {
    if !arm() {
        return;
    }
    log(&format!("退出软件（{reason}）"));

    silence_immediately();
    destroy_lyrics_window(app);
    stop_audio_best_effort();
    // 退出前把下载队列最新状态（含最后几秒的进度）原子落盘
    if let Some(st) = app.try_state::<crate::state::AppState>() {
        st.downloads.persist_now();
    }

    // 优雅请求：Tauri 会收敛到 RunEvent::Exit。
    app.exit(0);
}

/// 前端「收到关窗/退出请求 → 正在 flush」的去重锁（防止多个看门狗重复刷事件）。
static CLOSE_FLUSH_INFLIGHT: AtomicBool = AtomicBool::new(false);

/// 统一「先发 `app-close-requested` 让前端 flush → 前端自己调 `quit_app` → 5s 未响应才兜底」。
///
/// 旧实现固定 sleep 800ms 后无条件 `request_quit`，前端 flush 稍慢就会被抢跑，
/// 把刚写一半的设置/成就抛在后面。现在：前端正常响应时秒退；5s 内真没发起退出才兜底。
pub fn request_flush_then_quit(app: &AppHandle, source: &'static str) {
    if quitting() {
        return;
    }
    if CLOSE_FLUSH_INFLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let _ = app.emit("app-close-requested", ());
        log(&format!("[退出] 已通知前端 flush 写盘（{source}），等待前端调 quit"));
    }
    let h = app.clone();
    let _ = std::thread::Builder::new()
        .name(format!("aurora-{source}-quit-watch"))
        .spawn(move || {
            for _ in 0..50 {
                if quitting() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if quitting() {
                return;
            }
            log(&format!("[退出] 前端 5s 内未发起退出（{source}），走看门狗兜底"));
            request_quit(&h, "前端写盘超时兜底");
        });
}

/// 强杀兜底：只在 setup 里装一次。
///
/// 只在退出门闩已置位后生效，且**绝不在后台写盘队列仍有任务时强杀**：
/// - 先给优雅退出 10s 自然收尾；
/// - 10s 后若写盘队列仍在忙，继续等它排空（最长 40s 硬上限）再强杀。
pub fn arm_watchdog(app: &AppHandle) {
    let _ = app;
    let _ = std::thread::Builder::new()
        .name("aurora-exit-watchdog".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(200));
            if !quitting() {
                continue;
            }
            let start = std::time::Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(200));
                let elapsed = start.elapsed();
                let busy = crate::state::save_queue_busy();
                if elapsed >= Duration::from_millis(10_000) && !busy {
                    break;
                }
                if elapsed >= Duration::from_secs(40) {
                    log(&format!(
                        "退出等待超过 40s（写盘仍在进行={busy}），强制结束进程"
                    ));
                    std::process::exit(0);
                }
            }
            log("退出宽限期已过且写盘队列已排空，强制结束残留进程");
            std::process::exit(0);
        });
}

/// `RunEvent::Exit` 的最终清理，作为唯一汇聚点：
/// 无论 X 按钮、托盘 Quit 还是会话注销，都会走到这里。
///
/// 这里**不再调 request_quit**（门闩可能不是从这里 arm 的，比如系统
/// 注销），只做不依赖门闩的兜底清理，绝不能阻塞退出。
pub fn on_run_exit() {
    silence_immediately();
    stop_audio_best_effort();
    // 🔴 必须等后台写盘队列排空：save_library 改成异步了，
    // 用户最后一次改歌单可能还在队列里，不等就会丢数据。
    crate::state::AppState::flush_pending_saves();
    log("RunEvent::Exit：最终清理完成");
}

