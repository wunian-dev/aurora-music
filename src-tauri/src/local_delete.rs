//! 删除本地文件 —— 全项目唯一会碰用户磁盘文件的模块。
//!
//! 设计原则（2026-12-11 用户拍板放宽，改之前先问）：
//!
//! **只有两项是硬性约束**：
//!   ① 在播文件先暂停（命令层 `pause_nowait` 立即静音并暂停解码；文件句柄靠 Rust 共享删除权限交还）→ 再移入回收站
//!   ⑤ 必须走回收站 → 删不掉就报错，**绝不退化成永久删除**
//!
//! **另外三项只是软提示**（`warnings`），照删不拦，只在结果里告诉用户：
//!   · 时长与库内记录不符（可能是同目录同名替换）
//!   · 不在导入目录里（`rescan_folders` 可能把它补回来）
//!   · 位于桌面 / 文档 / 系统目录
//!
//! 用户原话：「限制太多了」→ ②③④ 直接放行，只保留提示。
//! 之前的口径是「五道全过才删」，日常使用里真正会误伤的只有时长核对，
//! 其余在正常流程下根本不会触发，拦下来只是增加摩擦。
//!
//! 🔴 本模块不做 UI 提示、不写音乐库 —— 只负责「这个路径能不能删」，删完把
//! 结果交给命令层。

use std::path::Path;

use serde::Serialize;

/// 时长核对容差（毫秒）。
///
/// 库里的时长可能来自文件名猜测或旧版本解析，给 3 秒余量；
/// 超过说明文件可能换了内容（同目录同名替换）—— 仅记入 `warnings` 软提示，不拦截。
const DURATION_TOLERANCE_MS: u64 = 3000;

/// 一次删除请求里的一首
#[derive(Debug, Clone)]
pub struct Target {
    pub id: String,
    pub path: String,
    /// 音乐库里记录的时长（毫秒），0 = 未知（跳过核对）
    pub duration: u64,
    /// 在线歌（filepath 是 stream/ 缓存文件）→ 删除走「清缓存」分支，不进回收站
    pub online: bool,
}

/// 单条结果。`ok` 为真表示文件已进回收站（或本来就不存在）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteItem {
    pub id: String,
    pub path: String,
    pub ok: bool,
    /// 结果说明（成功/失败/文件本就不存在）
    pub reason: String,
    /// 软提示：不影响删除，只是让用户知道「这一条有点异常」
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteReport {
    /// 真正进了回收站的数量
    pub trashed: usize,
    /// 文件本来就不存在、顺手把索引清掉的数量
    pub missing: usize,
    /// 被拦住的数量（这些只会从音乐库移出，文件保留）
    pub skipped: usize,
    pub items: Vec<DeleteItem>,
}

// ---------------------------------------------------------------- 路径判定

/// 规范化路径用于比较：Windows 下去掉 `\\?\` 前缀、统一反斜杠、转小写。
fn norm(p: &Path) -> String {
    let s = if let Ok(c) = std::fs::canonicalize(p) {
        let t = c.to_string_lossy().to_string();
        t.strip_prefix(r"\\?\").map(|x| x.to_string()).unwrap_or(t)
    } else {
        p.to_string_lossy().to_string()
    };
    let s = s.replace('/', "\\");
    if cfg!(windows) {
        s.trim_end_matches('\\').to_lowercase()
    } else {
        s.trim_end_matches('/').to_string()
    }
}

/// `child` 是否在 `parent` 目录内部（含自身）
fn inside(child: &str, parent: &str) -> bool {
    if parent.is_empty() {
        return false;
    }
    if child == parent {
        return true;
    }
    // 直接前缀判断会误判：`C:\Music2` 也以 `C:\Music` 开头。
    // 必须带上分隔符。
    let mut prefix = parent.to_string();
    if !prefix.ends_with('\\') && !prefix.ends_with('/') {
        prefix.push('\\');
    }
    child.starts_with(&prefix)
}

/// 危险目录：桌面 / 文档 / 系统目录等。
///
/// 按 2026-12-11 用户拍板口径只记入 `warnings` 软提示，不拒绝删除；
/// 判定用「目录本身或其祖先」，供提示与审计定位使用。
fn is_dangerous(path: &Path) -> bool {
    let target = norm(path);
    let mut guards: Vec<String> = Vec::new();
    if let Some(home) = dirs_home() {
        guards.push(home.clone());
        for sub in [
            "Desktop",
            "Documents",
            "Downloads",
            "Music",
            "Pictures",
            "Videos",
            "桌面",
            "文档",
            "下载",
            "音乐",
            "图片",
            "视频",
        ] {
            guards.push(format!("{}\\{}", home, sub));
        }
    }
    for g in guards {
        let gn = norm(Path::new(&g));
        if !gn.is_empty() && inside(&target, &gn) {
            return true;
        }
    }
    // 系统盘根目录 / Windows 目录
    if let Some(root) = std::env::var_os("SystemDrive") {
        let root = root.to_string_lossy().to_string();
        if inside(&target, &norm(Path::new(&root))) {
            // 盘根下第一层的音频文件也拦：`D:\song.mp3`
            let rest = target
                .strip_prefix(&norm(Path::new(&root)))
                .unwrap_or("")
                .trim_start_matches('\\');
            if !rest.contains('\\') {
                return true;
            }
        }
    }
    if let Some(windir) = std::env::var_os("SystemRoot") {
        if inside(&target, &norm(Path::new(&windir.to_string_lossy().to_string()))) {
            return true;
        }
    }
    false
}

fn dirs_home() -> Option<String> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|v| v.to_string_lossy().to_string())
}

/// 路径是否落在用户导入过的目录内
fn in_imported_dir(path: &str, imported: &[String]) -> bool {
    let target = norm(Path::new(path));
    imported.iter().any(|dir| {
        let d = norm(Path::new(dir));
        inside(&target, &d)
    })
}

// ---------------------------------------------------------------- 放行判定

/// 单条前置检查。
///
/// 返回 `Err(原因)` **只用于「这条根本没法删」**（路径不是文件）。
/// 其它异常一律进 `warnings` 照删 —— 用户已明确要求放宽 ②③④。
///
/// `playing_path` / `playing` 保留在签名里是为了向后兼容调用方，
/// 真正的「在播保护」由命令层先 `native_pause()` 完成，不再在这里拦。
pub fn precheck(
    t: &Target,
    imported: &[String],
    _playing_path: &str,
    _playing: bool,
) -> Result<Vec<String>, String> {
    let p = Path::new(&t.path);
    let mut warnings: Vec<String> = Vec::new();

    // 文件已经不在了：不是失败，直接算「清理索引」
    if !p.exists() {
        return Ok(warnings);
    }
    if !p.is_file() {
        return Err("这个路径不是一个文件".into());
    }

    // ② 时长核对 —— 只提示
    if t.duration > 0 {
        let actual = crate::audio_meta::read_duration_ms(&t.path);
        if actual > 0 {
            let diff = actual.abs_diff(t.duration);
            if diff > DURATION_TOLERANCE_MS {
                warnings.push(format!(
                    "文件名与音乐库记录时长不符（库里 {}s，实际 {}s），可能是同目录同名替换",
                    t.duration / 1000,
                    actual / 1000
                ));
            }
        }
    }

    // ③ 导入目录 —— 只提示
    if imported.is_empty() {
        warnings.push("没有记录过导入目录，下次自动扫描可能把它补回来".into());
    } else if !in_imported_dir(&t.path, imported) {
        warnings.push("不在你导入过的音乐文件夹里，下次自动扫描可能把它补回来".into());
    }

    // ④ 危险目录 —— 只提示
    if is_dangerous(p) {
        warnings.push("位于桌面/文档/系统目录等位置".into());
    }

    Ok(warnings)
}

/// 执行：把文件送进回收站。
///
/// 返回 `Ok(true)` = 进了回收站；`Ok(false)` = 文件本就不存在；
/// `Err(msg)` = 失败（**绝不退化成永久删除**）。
pub fn trash(path: &str) -> Result<bool, String> {
    let p = Path::new(path);
    if !p.exists() {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        trash_windows(p)?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        // 非 Windows 暂不实现：明确失败比悄悄永久删除安全
        let _ = p;
        Err("当前平台暂只支持 Windows 回收站删除".into())
    }
}

#[cfg(windows)]
fn trash_windows(p: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FO_DELETE, SHFILEOPSTRUCTW,
    };

    // SHFileOperationW 要求双 \0 结尾的宽字符串表
    let mut wide: Vec<u16> = p.as_os_str().encode_wide().collect();
    wide.push(0);
    wide.push(0);

    let mut op = SHFILEOPSTRUCTW {
        hwnd: Default::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        pTo: PCWSTR::null(),
        // NOCONFIRMATION：确认已经在我们自己的弹窗里做过了
        // NOERRORUI：失败由我们统一汇总，不弹系统框
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        fAnyOperationsAborted: Default::default(),
        hNameMappings: Default::default(),
        lpszProgressTitle: PCWSTR::null(),
    };

    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(format!("回收站删除失败（系统错误码 {rc}），文件未改动"));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err("回收站操作被中断，文件未改动".into());
    }
    // 双保险：真删成功的话文件应该不在了
    if Path::new(&p).exists() {
        return Err("文件仍在原位，删除未生效".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_needs_separator() {
        assert!(inside(r"c:\music\a.mp3", r"c:\music"));
        assert!(inside(r"c:\music", r"c:\music"));
        // 经典误判：Music2 不是 Music 的子目录
        assert!(!inside(r"c:\music2\a.mp3", r"c:\music"));
    }

    #[test]
    fn imported_dir_check() {
        let imported = vec![r"D:\Songs".to_string()];
        assert!(in_imported_dir(r"D:\Songs\五年\雨.flac", &imported));
        assert!(!in_imported_dir(r"D:\SongsBackup\雨.flac", &imported));
    }

    #[test]
    fn missing_file_is_ok() {
        let t = Target {
            id: "1".into(),
            path: std::env::temp_dir()
                .join("aurora_no_such_song_xyz.mp3")
                .to_string_lossy()
                .to_string(),
            duration: 1000,
            online: false,
        };
        assert!(precheck(&t, &[], "", false).is_ok());
    }

    #[test]
    fn playing_file_is_no_longer_blocked() {
        let path = std::env::temp_dir().join("aurora_playing.mp3");
        std::fs::write(&path, b"x").unwrap();
        let t = Target {
            id: "1".into(),
            path: path.to_string_lossy().to_string(),
            duration: 0,
            online: false,
        };
        let dir = std::env::temp_dir().to_string_lossy().to_string();
        let res = precheck(&t, &[dir], &t.path, true);
        assert!(res.is_ok(), "在播文件应放行（由命令层先暂停）");
        let _ = std::fs::remove_file(path);
    }

    /// 不在导入目录里只给提示，照样放行（用户 2026-12-11 拍板放宽）
    #[test]
    fn outside_imported_dirs_warns_but_passes() {
        let path = std::env::temp_dir().join("aurora_outside.mp3");
        std::fs::write(&path, b"x").unwrap();
        let t = Target {
            id: "1".into(),
            path: path.to_string_lossy().to_string(),
            duration: 0,
            online: false,
        };
        let res = precheck(&t, &[r"D:\SomewhereElse".to_string()], "", false);
        let warnings = res.expect("应放行，只给警告");
        assert!(
            warnings.iter().any(|w| w.contains("导入")),
            "应提示不在导入目录，实际: {warnings:?}"
        );
        let _ = std::fs::remove_file(path);
    }

    /// 危险目录判定本身仍然有效（只是不再拦删除，只提示）
    #[test]
    fn dangerous_dir_is_still_detected() {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\Users\x".into());
        let fake = format!("{home}\\Documents\\aurora_danger_test.mp3");
        assert!(is_dangerous(Path::new(&fake)), "文档目录应判为危险");
        assert!(!is_dangerous(Path::new(r"D:\Music\a.mp3")));
    }
}
