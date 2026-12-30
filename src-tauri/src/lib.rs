mod audio;
mod audio_meta;
mod boot_sound;
mod charts;
mod commands;
mod download;
mod logger;
mod library_health;
mod login_browser;
mod rename;
mod local_delete;
mod lrc;
mod media;
mod native_playback;
pub mod online;
mod pcm_scale;
mod shutdown;
mod sources;
mod state;
mod tray;
mod tray_icon;

use state::AppState;
use tauri::{Emitter, Manager, WindowEvent};

/// 主窗口出厂默认内框逻辑尺寸（与 tauri.conf.json main.width/height 保持一致）：
/// 新装首次启动、顶部「恢复默认窗口尺寸」按钮共用此口径。
pub const MAIN_WINDOW_DEFAULT_WIDTH: u32 = 1490;
pub const MAIN_WINDOW_DEFAULT_HEIGHT: u32 = 960;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // 单例放最前：第二次启动时把已有窗口拉到前台，避免两个实例同时写同一份 JSON
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        // 音频流协议：支持 Range + CORS，供 Web Audio 做真实频谱
        .register_asynchronous_uri_scheme_protocol("media", |ctx, request, responder| {
            let is_main = ctx.webview_label() == "main";
            let app = ctx.app_handle().clone();
            std::thread::spawn(move || {
                let response = if is_main {
                    media::handle(&request, &app.state::<AppState>())
                } else {
                    media::forbidden_window_response()
                };
                responder.respond(response);
            });
        })
        .setup(|app| {
            // 开发版数据目录在 src-tauri/.devdata（打包动不到）；发布版仍是 %APPDATA%
            let dir = AppState::resolve_data_dir(app.handle());
            let st = AppState::load(dir);
            // 🔴 必须最先 manage：Win11 上 WebView2 启动更快，前端 init() 的
            //    get_snapshot 可能抢在 setup 后半段之前到达；若此时 state 未注册，
            //    会报 "state not managed for field 'state' on command 'get_snapshot'"
            //    → 曲库全空、启动幕布卡住。注册后再做其余耗时初始化。
            app.manage(st);
            let st = app.state::<AppState>();
            logger::init(&st.dir);
            // 凭据 load_all() 在 logger::init 之前跑完，此处回放启动恢复诊断，保证「重启后凭据在不在」有日志可查
            st.credentials.flush_load_logs();
            // 曲库「内嵌标签优先」启动同步：修正已入库歌曲中被文件名长度规则判反/未读标签的字段。
            // 只读文件头标签（后台线程、延迟 1.5s 让前端先拿首屏快照），有改动才写库并发 library-changed。
            {
                let handle = app.handle().clone();
                std::thread::Builder::new()
                    .name("tag-sync-startup".into())
                    .spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                        let st = handle.state::<AppState>();
                        let changed = commands::sync_library_from_tags(&st);
                        if changed > 0 {
                            let _ = handle.emit("library-changed", ());
                        }
                    })
                    .ok();
            }
            // 更新说明缓存：纯本地加载/迁移/内置快照补空桶（零网络），随后启动冷启动检测（每次启动必查）。
            // 迁移成功后清掉旧 settings 键，防止以后旧键复活成僵尸缓存。
            download::updatecache::init(st.dir.clone(), &st.settings_value());
            st.remove_settings(&["lastUpdateNotes", "releaseNotesByVersion"]);
            // 嗅探规则：用户手改 > 远端下发 > 内置默认，校验失败自动回退（写日志）
            download::rules::init(&st.dir);
            // 自定义音源：只加载元数据与副本，不执行任何脚本
            sources::init(&st.dir);
            // L1 规则热更新：后台线程拉一次（延迟 3s，不抢启动带宽）。
            // 🔴 公钥未配置时直接返回；任何失败都静默降级用本地规则，
            //    绝不影响播放与下载 —— 见 rulesync 模块头部的三道闸门说明。
            download::rulesync::spawn_background_sync(st.dir.clone());
            // L2 版本检查：每次冷启动延迟 6s 必查（带 ETag 条件请求，304 复用本地结论；仅 20s 防连点），
            // 软件常驻运行期间每 24h 再自动复查一次。
            // 🔴 只提示不安装；检测到新版本时说明正文直接复用检测结果落盘，0 额外说明请求。
            download::updatecache::spawn_startup_check(app.handle().clone());
            native_playback::init(app.handle());
            // 下载队列：注入 AppHandle 并起常驻调度线程
            st.downloads.set_app(app.handle().clone());
            st.downloads.start();
            online::enforce_cache_limit(&st);
            logger::log(&format!(
                "数据目录 {} · 歌曲 {} 首 · 歌单 {}",
                st.dir.display(),
                st.read(|d| d.songs.len()),
                st.read(|d| d.playlists.len())
            ));

            // 恢复上次窗口尺寸（无历史记录时用默认 1490×960，与 tauri.conf.json main 一致）
            let w = st.get_u64("windowWidth", MAIN_WINDOW_DEFAULT_WIDTH as u64);
            let h = st.get_u64("windowHeight", MAIN_WINDOW_DEFAULT_HEIGHT as u64);
            // 系统托盘：常驻图标 + 菜单（失败只写日志，不影响播放）
            tray::init(app.handle());
            if let Some(win) = app.get_webview_window("main") {
                if (1080..=6000).contains(&w) && (700..=4000).contains(&h) {
                    let _ = win.set_size(tauri::LogicalSize::new(w as f64, h as f64));
                    let _ = win.center();
                }
            }

            // 透明 + 置顶 + 无边框的歌词窗口，某些 Windows 组合下创建即空白，
            // 这里显式关掉窗口阴影/圆角，避免与 DWM 叠加出黑框
            if let Some(lyr) = app.get_webview_window("lyrics") {
                let _ = lyr.set_always_on_top(true);
            }

            // 任务栏迷你歌词条：默认开启，由后端直接决定显示与否（不依赖前端挂载时序）
            let mini_enabled = app
                .state::<AppState>()
                .get_setting("taskbarMiniEnabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if mini_enabled {
                if let Err(e) = commands::open_mini_window(app.handle().clone()) {
                    logger::log(&format!("[任务栏歌词] 启动显示失败（忽略）: {e}"));
                }
            }

            // 强杀兜底：只在退出门闩置位后才计时。
            // 正常优雅退出根本不会触发它。
            shutdown::arm_watchdog(app.handle());

            // 🔴 主窗口看门狗：本项目的 Tauri 2 上窗口事件实测不稳，
            // 轮询"主窗口还在不在"这个**可观测事实**做兜底。
            // 窗口生命周期用 Builder::on_window_event 抓 CloseRequested/Destroyed，
            // 我们两条都留：事件先到就走事件，没到就靠这个轮询。
            {
                let h = app.handle().clone();
                std::thread::Builder::new()
                    .name("aurora-window-watch".into())
                    .spawn(move || loop {
                        std::thread::sleep(std::time::Duration::from_millis(400));
                        if shutdown::quitting() || h.get_webview_window("main").is_some() {
                            continue;
                        }
                        // 主窗口没了，且没人请求过退出 → 补一次。
                        shutdown::request_quit(&h, "主窗口消失（看门狗）");
                    })
                    .ok();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_snapshot,
            commands::get_settings,
            commands::set_setting,
            commands::media_url,
            commands::import_files,
            commands::import_folder,
            commands::rescan_folders,
            commands::probe_durations,
            commands::reparse_titles,
            commands::remove_songs,
            commands::relocate_song,
            commands::resolve_song_for_play,
            commands::delete_local_files,
            commands::health_scan,
            commands::health_detail,
            commands::align_meta_names,
            commands::write_text_file,
            commands::read_text_file,
            commands::read_image_data_url,
            commands::rename_plan,
            commands::rename_apply,
            commands::rename_undo,
            commands::rename_can_undo,
            commands::enrich_scan,
            commands::enrich_run,
            commands::set_current,
            commands::attach_lyric,
            commands::update_song_meta,
            commands::create_playlist,
            commands::rename_playlist,
            commands::delete_playlist,
            commands::add_to_playlist,
            commands::remove_from_playlist,
            commands::reorder_songs,
            commands::read_lyrics,
            commands::find_lyric,
            commands::analyze_energy,
            commands::reveal_path,
            commands::open_data_dir,
            commands::open_lyrics_window,
            commands::close_lyrics_window,
            commands::toggle_lyrics_window,
            commands::lyrics_window_visible,
            commands::open_mini_window,
            commands::close_mini_window,
            commands::toggle_mini_window,
            commands::mini_window_visible,
            commands::mini_begin_drag,
            commands::open_main_window,
            commands::save_window_size,
            commands::reset_main_window_size,
            commands::save_lyrics_geometry,
            commands::quit_app,
            commands::sniffer_rules_get,
            commands::sniffer_endpoints,
            commands::sniffer_diagnose,
            commands::sniffer_rules_validate,
            commands::sniffer_rules_set,
            commands::sniffer_rules_reset,
            commands::sniffer_rules_test,
            commands::sources_list,
            commands::sources_import_file,
            commands::sources_import_url,
            commands::sources_remove,
            commands::sources_set_active,
            commands::sources_script,
            commands::sources_http,
            commands::sources_crypto,
            commands::sources_set_declared,
            commands::sources_health_list,
            commands::sources_health_report,
            commands::sources_probe_audio_url,
            commands::sources_runtime_status,
            commands::sources_bridge_poll,
            commands::sources_bridge_respond,
            commands::sources_bridge_cancel,
            commands::sources_local_lyric,
            commands::sources_local_pic,
            commands::sources_alert_push,
            commands::sources_alert_take,
            commands::sources_set_allow_update_alert,
            commands::achievements_get,
            commands::achievements_set,
            commands::achievements_reset,
            commands::update_check,
            commands::update_download,
            commands::update_cancel_download,
            commands::update_install,
            commands::online_add,
            commands::online_clear_cache,
            commands::online_cache_stats,
            commands::online_remove,
            commands::online_repair,
            commands::app_version,
            commands::get_update_notes_cache,
            commands::resolve_link,
            commands::music_search,
            commands::music_charts,
            commands::open_external,
            commands::credential_status,
            commands::credential_save,
            commands::credential_clear,
            login_browser::credential_login_open,
            login_browser::credential_login_cancel,
            commands::resolve_track,
            commands::download_enqueue,
            commands::download_enqueue_by_ref,
            commands::download_enqueue_batch,
            commands::download_list,
            commands::download_pause,
            commands::download_resume,
            commands::download_cancel,
            commands::download_retry,
            commands::download_remove,
            commands::download_pause_all,
            commands::download_clear_finished,
            commands::download_settings_get,
            commands::download_settings_set,
            commands::download_platforms,
            commands::download_ingest,
            commands::download_quality_list,
            commands::get_track_meta,
            commands::get_track_cover,
            commands::fetch_cover,
            native_playback::native_start,
            native_playback::native_status,
            native_playback::native_diag,
            native_playback::native_log,
            native_playback::native_load,
            native_playback::native_play_file,
            native_playback::native_play,
            native_playback::native_pause,
            native_playback::native_seek,
            native_playback::native_set_volume,
            native_playback::native_position,
            native_playback::native_duration_of,
            native_playback::native_set_eq,
            native_playback::native_eq_state,
            native_playback::native_set_spectrum,
            native_playback::native_stop,
            native_playback::native_devices,
            native_playback::native_set_exclusive,
            native_playback::native_is_eq_bypassed,
            native_playback::native_set_dynamics,
            native_playback::native_ended,
            native_playback::native_probe_rate,
            boot_sound::boot_sound_path,
            boot_sound::import_boot_sound,
            boot_sound::import_boot_sound_wav_b64,
            boot_sound::clear_boot_sound,
            boot_sound::boot_sound_duration,
            boot_sound::boot_sound_src,
        ])
        // 🔴 关键点：窗口事件注册在 Builder 上（不是 run 回调里），
        // 这是 Tauri 唯一保证送达 CloseRequested / Destroyed 的位置。
        // 本项目历史注释说"事件收不到"，真相是旧代码没在这里注册过。
        .on_window_event(|window, event| {
            // 只关心主窗口：歌词窗是 visible:false 的预建窗口，
            // 它的关闭不应触发整个应用退出。
            if window.label() != "main" {
                return;
            }
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    let app = window.app_handle().clone();

                    // 关闭窗口行为设置：tray（默认，最小化到托盘）/ exit（退出）。
                    // 🔴 托盘模式下 **隐藏** 而不是销毁：窗口仍存在 →
                    //    "主窗口消失看门狗" 不会触发误退出，音频线程照常播放。
                    //    歌词浮窗不隐藏（用户 2026-12-15 确认）。
                    let close_action = app.state::<AppState>().get_str("closeAction", "tray");
                    if close_action == "tray" {
                        api.prevent_close();
                        let _ = app.emit("app-hide-to-tray", ());
                        let _ = window.hide();
                        crate::logger::log("[托盘] 关闭窗口 → 最小化到托盘（音乐继续播放）");
                        return;
                    }

                    crate::logger::log("[退出] 收到 CloseRequested，已拦截等待前端 flush");

                    // 🔴 先拦下来，让前端有机会把防抖中的设置写盘。
                    //
                    //    `settings.set()` 有 320ms 尾随防抖（拖滑块时避免
                    //    频繁写盘）。Alt+F4 / 任务栏关闭 / 系统关机走的是
                    //    这条 CloseRequested 直通路径 —— 以前这里直接
                    //    request_quit，防抖里还没落盘的那一次改动就丢了
                    //    （音量、窗口尺寸、刚点的开关）。
                    //
                    //    现在：prevent_close → 通知前端 → 前端 flush 完
                    //    调 `quit_app` 走统一退出入口。
                    //
                    //    兜底：只有前端 5s 内都没调 quit_app（真卡死/无响应）才强行走退出，
                    //    绝不固定 800ms 抢在前端 flush 完成之前退出。
                    api.prevent_close();
                    shutdown::request_flush_then_quit(&app, "close");
                }
                WindowEvent::Destroyed => {
                    // 兜底：万一 CloseRequested 没来（WM_CLOSE 直接销毁），
                    // 这里补一次。门闩保证只执行一次。
                    let app = window.app_handle().clone();
                    let _ = std::thread::Builder::new()
                        .name("aurora-destroyed".into())
                        .spawn(move || shutdown::request_quit(&app, "主窗口 Destroyed"));
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!())
        .expect("Aurora Music 启动失败")
        .run(|_app, event| {
            // 🔴 关键点：RunEvent::Exit 是所有退出方式的唯一汇聚点
            // （含 app.exit / 窗口关闭 / 会话注销）。做最终兜底清理。
            if matches!(event, tauri::RunEvent::Exit) {
                shutdown::on_run_exit();
            }
        });
}
