//! 系统托盘：常驻图标 + 右键菜单（显示主窗口 / 播放暂停 / 上一首 / 下一首 / 退出）。
//!
//! - 左键单击托盘图标：显示并聚焦主窗口（`show_menu_on_left_click(false)`，左键不弹菜单）。
//! - 播放控制菜单项只是把命令发回给主窗口前端（`tray-control` 事件），
//!   由前端调 `usePlayer` 的 toggle/prev/next —— 播放状态本来就归前端管。
//! - 「退出」与标题栏 X 一致：先发 `app-close-requested` 让前端 flush 写盘并调 `quit`，
//!   5s 内前端未发起退出才由看门狗兜底，不留死进程也不在写盘中途抢退。
//!
//! 🔴 关闭窗口到托盘的行为（`closeAction = "tray"`）在 `lib.rs` 的
//!    `CloseRequested` 里处理（隐藏主窗口，不退出）。托盘只负责重新显示。

use base64::Engine;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Runtime};


#[cfg(target_os = "windows")]
mod win32_show {
    use core::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        pub fn ShowWindow(hwnd: *mut c_void, ncmdshow: i32) -> i32;
        pub fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        pub fn BringWindowToTop(hwnd: *mut c_void) -> i32;
    }
    pub const SW_SHOW: i32 = 5;
    pub const SW_RESTORE: i32 = 9;
}

/// 显示并聚焦主窗口（隐藏 / 最小化都能拉回来；Tauri show + Win32 ShowWindow 双保险，托盘与单实例共用）。
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window("main") {
        #[cfg(target_os = "windows")]
        if let Ok(h) = win.hwnd() {
            let raw = h.0 as *mut core::ffi::c_void;
            unsafe {
                win32_show::ShowWindow(raw, win32_show::SW_SHOW);
                win32_show::ShowWindow(raw, win32_show::SW_RESTORE);
                win32_show::BringWindowToTop(raw);
            }
        }
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        #[cfg(target_os = "windows")]
        if let Ok(h) = win.hwnd() {
            let raw = h.0 as *mut core::ffi::c_void;
            unsafe { win32_show::SetForegroundWindow(raw); }
        }
    }
}

/// 托盘「退出」：flush → 前端调 quit → 5s 未响应由看门狗兜底。
fn quit_from_tray(app: &AppHandle) {
    crate::logger::log("[托盘] 点击退出，通知前端写盘并等待 quit");
    crate::shutdown::request_flush_then_quit(app, "tray");
}

/// 启动时创建托盘图标（失败只写日志，不影响播放器运行）。
pub fn init(app: &AppHandle) {
    if let Err(e) = build(app) {
        crate::logger::log(&format!("[托盘] 初始化失败（不影响播放）: {e}"));
    }
}

fn build(app: &AppHandle) -> tauri::Result<()> {
    let show_i = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let play_i = MenuItem::with_id(app, "toggle", "播放 / 暂停", true, None::<&str>)?;
    let prev_i = MenuItem::with_id(app, "prev", "上一首", true, None::<&str>)?;
    let next_i = MenuItem::with_id(app, "next", "下一首", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_i = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[&show_i, &play_i, &prev_i, &next_i, &sep, &quit_i],
    )?;

    // 图标：32×32 原始 RGBA（base64 嵌入，来自 icons/32x32.png）。
    // 不启用 tauri 的 image-png feature —— 避免额外引入 image crate。
    let rgba = base64::engine::general_purpose::STANDARD
        .decode(crate::tray_icon::RGBA_B64)
        .unwrap_or_default();
    let icon = tauri::image::Image::new_owned(rgba, crate::tray_icon::W, crate::tray_icon::H);

    TrayIconBuilder::with_id("aurora-tray")
        .icon(icon)
        .tooltip("Aurora Music")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_main(app),
            "toggle" | "prev" | "next" => {
                let _ = app.emit_to("main", "tray-control", event.id().as_ref());
            }
            "quit" => quit_from_tray(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;

    crate::logger::log("[托盘] 托盘图标已创建（左键显示窗口，右键菜单）");
    Ok(())
}
