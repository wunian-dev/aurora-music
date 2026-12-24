//! 开场主题音 · 自定义音频导入
//! ---------------------------------------------------------------------------
//! 让用户把自己喜欢的音频当作启动页主题音。
//!
//! ## 存放位置
//!
//! `%APPDATA%\com.fiveyears.auroramusic\boot-theme.<ext>`
//!
//! 🔴 **绝不能写进 `public/`**：那是 Vite 打包资源，Tauri 装进
//! `Program Files` 后既没有写权限，升级时还会被覆盖。
//!
//! ## 与内置音频的关系
//!
//! 用户拍板（2026-12-12）：**内置和导入的没有区别，只是存放位置不同**。
//! 所以这里不区分"是不是自定义"——一旦用户导入过，就统一走用户文件；
//! 没导入过就用打包内置的那份。前端只问"该播哪个路径"，不关心来源。
//!
//! 🔴 因此也**取消了原先"从 3.4 秒起播"的特殊逻辑**：两条路径都从头播。
//!
//! ## 校验
//!
//! 时长 3~20 秒，格式限 mp3 / m4a / m4r / aac / wav。
//! 校验用 `lofty` 读容器头（不是解码整条音频，百毫秒级）。
//! 超限直接返回 Err，错误信息里带**具体秒数**，前端原样显示给用户 ——
//! 只说"文件不合适"会让用户反复试。

use std::path::{Path, PathBuf};

use lofty::file::AudioFile;
use lofty::probe::Probe;

/// 允许的最短时长（秒）。太短听不出效果。
pub const MIN_SECONDS: f64 = 3.0;
/// 允许的最长时长（秒）。够放一段完整品牌音，又不至于变成背景音乐。
pub const MAX_SECONDS: f64 = 20.0;

/// 支持的扩展名。
///
/// 🔴 只收 WebView2 的 `<audio>` 能稳定解码的容器。
/// flac / ogg 在部分 WebView2 版本上会静默失败（能读到 duration，播放无输出），
/// 与其让用户遇到"导入了但没声音"，不如在选择时就拒掉并说明原因。
const ALLOWED_EXT: &[&str] = &["mp3", "m4a", "m4r", "aac", "wav"];

/// 自定义音频的文件名（不含扩展名）。
/// 导入时统一改名为这个，这样换格式只需要删旧文件，不会残留两份。
const STEM: &str = "boot-theme";

fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
}

/// 在数据目录里找已有的自定义音频（任意受支持扩展名）。
fn find_existing(dir: &Path) -> Option<PathBuf> {
    for ext in ALLOWED_EXT {
        let p = dir.join(format!("{STEM}.{ext}"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 读音频真实时长（秒）。失败返回 None。
fn duration_seconds(path: &Path) -> Option<f64> {
    let tagged = Probe::open(path).ok()?.read().ok()?;
    let props = tagged.properties();
    let secs = props.duration().as_secs_f64();
    if secs.is_finite() && secs > 0.0 {
        Some(secs)
    } else {
        None
    }
}

/// 清理掉数据目录里所有旧的 `boot-theme.*`（换格式/移除时用）。
fn remove_all(dir: &Path) {
    for ext in ALLOWED_EXT {
        let p = dir.join(format!("{STEM}.{ext}"));
        if p.is_file() {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// 数据目录。
///
/// 🔴 由后端自己从 `AppHandle` 取，不接受前端传参 ——
///    前端 `dataDir` 来自 `snapshot`，启动早期还是空字符串，
///    传空会让文件写到进程当前目录去。后端取 `app_data_dir()` 永远是对的。
fn data_dir<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<PathBuf, String> {
    // 与 AppState 共用同一套解析：开发版 → src-tauri/.devdata，发布版 → %APPDATA%
    Ok(crate::state::AppState::resolve_data_dir(app))
}

/// 当前该用的主题音路径。
///
/// 有自定义就返回自定义，否则返回 `None`（前端回落到打包内置的 `/boot-theme.mp3`）。
#[tauri::command]
pub fn boot_sound_path<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> Option<String> {
    let dir = data_dir(&app).ok()?;
    find_existing(&dir).map(|p| p.to_string_lossy().to_string())
}

/// 同步返回开场主题音的播放地址（`media://` 或 `None` = 用内置）。
///
/// 启动时一次 IPC 同时拿到「有没有自定义」和「地址」，
/// 前端据此只装**一个**音源 —— 避免先播内置再换源自定义时漏出内置的前 1~2 秒。
#[tauri::command]
pub fn boot_sound_src<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> Option<String> {
    let dir = data_dir(&app).ok()?;
    find_existing(&dir).map(|p| crate::media::media_url(&p.to_string_lossy()))
}

/// 导入自定义主题音。
///
/// 返回导入后的**绝对路径**，前端直接交给 `media_url` 播放。
///
/// 失败一律返回可读的中文原因（前端原样显示）：
/// - 格式不支持 → 列出支持的格式
/// - 时长不符 → 带上实际秒数和允许区间
/// - 读写失败 → 带系统错误
#[tauri::command]
pub fn import_boot_sound<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    src: String,
) -> Result<String, String> {
    let src_path = Path::new(&src);
    if !src_path.is_file() {
        return Err(format!("找不到文件：{src}"));
    }

    let ext = ext_of(src_path);
    if !ALLOWED_EXT.contains(&ext.as_str()) {
        return Err(format!(
            "不支持的格式「{}」。\n请改用 mp3 / m4a / wav（这几种最稳）。",
            if ext.is_empty() { "未知" } else { &ext }
        ));
    }

    // 🔴 先校验时长，再碰磁盘 —— 校验失败时绝不覆盖已有的自定义音频。
    let secs = duration_seconds(src_path).ok_or_else(|| {
        format!(
            "读不出这段音频的时长，文件可能已损坏。\n（文件名：{}）",
            src_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        )
    })?;

    if secs < MIN_SECONDS {
        return Err(format!(
            "太短了：这段音频只有 {:.1} 秒，最短需要 {} 秒。",
            secs, MIN_SECONDS as u32
        ));
    }
    if secs > MAX_SECONDS {
        return Err(format!(
            "太长了：这段音频有 {:.1} 秒，最长只能 {} 秒。\n可以先用剪辑工具截取一段。",
            secs, MAX_SECONDS as u32
        ));
    }

    let dir = data_dir(&app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建数据目录：{e}"))?;

    let dest = dir.join(format!("{STEM}.{ext}"));

    // 先拷到 `.part`，成功后再改名。中途失败不会破坏已有的自定义音频。
    let tmp = dir.join(format!("{STEM}.{ext}.part"));
    std::fs::copy(src_path, &tmp).map_err(|e| format!("复制失败：{e}"))?;

    // 改名到目标位置。若已有别的扩展名的旧文件，先清掉（换格式场景）。
    remove_all(&dir);
    std::fs::rename(&tmp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存失败：{e}")
    })?;

    crate::logger::log(&format!(
        "开场主题音已导入: {} · {:.1}s · {}",
        dest.display(),
        secs,
        ext
    ));

    Ok(dest.to_string_lossy().to_string())
}

/// 移除自定义主题音，回落到内置那份。
#[tauri::command]
pub fn clear_boot_sound<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> Result<(), String> {
    let dir = data_dir(&app)?;
    remove_all(&dir);
    crate::logger::log("开场主题音已恢复为内置默认");
    Ok(())
}

/// 导入前端裁切好的音频（base64 PCM WAV）。
///
/// 用途：选到的音频超过 20 秒时，前端弹裁切弹窗，用户拖选片段后用
/// OfflineAudioContext 切片并编码成 16-bit WAV（纯前端零依赖），
/// 再把 base64 传给这里落盘为 `boot-theme.wav`。
///
/// 校验口径与 `import_boot_sound` 完全一致（时长 3~20 秒、格式只收 wav），
/// 失败返回可直接展示的中文原因。
#[tauri::command]
pub fn import_boot_sound_wav_b64<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    data_url: String,
) -> Result<String, String> {
    // 接受纯 base64 或 data:audio/wav;base64,... 形式
    let b64 = data_url
        .rsplit_once("base64,")
        .map(|(_, rest)| rest)
        .unwrap_or(&data_url)
        .trim();
    if b64.is_empty() {
        return Err("裁切后的音频为空".into());
    }

    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("音频数据解码失败：{e}"))?;

    // 必须在落盘前校验：先写临时文件，读出时长校验通过才改名替换。
    // 🔴 临时文件后缀必须是 `.wav`：`lofty::Probe::open` 按**扩展名**识别格式，
    //    用 `.wav.part` 会直接「读不出时长」。所以用 `boot-theme.tmp.wav`，
    //    校验通过后再 rename 到 `boot-theme.wav`（校验失败时删掉临时文件，
    //    不会破坏已有的自定义音频）。
    let dir = data_dir(&app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建数据目录：{e}"))?;
    let tmp = dir.join(format!("{STEM}.tmp.wav"));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("写入失败：{e}"))?;

    let secs = duration_seconds(&tmp).ok_or_else(|| {
        let _ = std::fs::remove_file(&tmp);
        "读不出这段音频的时长，文件可能已损坏。".to_string()
    })?;

    let bad = |msg: String| -> String {
        let _ = std::fs::remove_file(&tmp);
        msg
    };
    if secs < MIN_SECONDS {
        return Err(bad(format!(
            "太短了：这段音频只有 {:.1} 秒，最短需要 {} 秒。",
            secs, MIN_SECONDS as u32
        )));
    }
    if secs > MAX_SECONDS {
        return Err(bad(format!(
            "太长了：这段音频有 {:.1} 秒，最长只能 {} 秒。",
            secs, MAX_SECONDS as u32
        )));
    }

    let dest = dir.join(format!("{STEM}.wav"));
    remove_all(&dir);
    std::fs::rename(&tmp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存失败：{e}")
    })?;

    crate::logger::log(&format!(
        "开场主题音已导入（裁切片段）: {} · {:.1}s · wav",
        dest.display(),
        secs
    ));

    Ok(dest.to_string_lossy().to_string())
}

/// 读一段音频的时长（秒）。供前端在导入**之前**做即时提示：
/// 用户选完文件就能立刻看到"18.4 秒"，不必等真正导入。
#[tauri::command]
pub fn boot_sound_duration(path: String) -> Option<f64> {
    duration_seconds(Path::new(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsupported_extension() {
        // 只测扩展名分支：它在意的是后缀，不碰 AppHandle，所以用一个
        // 能构造出的临时文件 + 直接调内部逻辑即可。
        let dir = std::env::temp_dir();
        let fake = dir.join("aurora-boot-test.ogg");
        let _ = std::fs::write(&fake, b"x");
        let ext = ext_of(&fake);
        assert!(!ALLOWED_EXT.contains(&ext.as_str()), "ogg 不该在允许列表");
        assert_eq!(ext, "ogg");
        let _ = std::fs::remove_file(&fake);
    }

    #[test]
    fn ext_is_lowercased() {
        assert_eq!(ext_of(Path::new("a/b/C.MP3")), "mp3");
        assert_eq!(ext_of(Path::new("noext")), "");
    }

    #[test]
    fn existing_lookup_finds_any_supported_ext() {
        let dir = std::env::temp_dir().join("aurora-boot-lookup-test");
        let _ = std::fs::create_dir_all(&dir);
        for ext in ALLOWED_EXT {
            let _ = std::fs::remove_file(dir.join(format!("{STEM}.{ext}")));
        }
        assert!(find_existing(&dir).is_none());
        let p = dir.join(format!("{STEM}.m4a"));
        let _ = std::fs::write(&p, b"x");
        assert_eq!(find_existing(&dir), Some(p.clone()));
        remove_all(&dir);
        assert!(find_existing(&dir).is_none(), "remove_all 应清空全部扩展名");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod boundary_tests {
    //! 用真实音频文件验证时长边界。
    //! 测试文件由 ffmpeg 生成（见 .tmp-audio/），缺失时自动跳过 —— 
    //! 不让单测依赖机器上装没装 ffmpeg。
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(".tmp-audio")
            .join(name)
    }

    #[test]
    fn duration_reads_real_files() {
        for (f, want) in [("exact-8s.mp3", 8.0), ("too-short.mp3", 2.0), ("too-long.mp3", 25.0)] {
            let p = tmp(f);
            if !p.is_file() {
                eprintln!("跳过 {f}（测试音频不存在）");
                continue;
            }
            let s = duration_seconds(&p).unwrap_or_else(|| panic!("{f} 读不出时长"));
            assert!((s - want).abs() < 0.5, "{f} 期望约 {want}s，实际 {s}s");
        }
    }

    #[test]
    fn ogg_is_rejected_by_extension() {
        let p = tmp("wrong-format.ogg");
        if !p.is_file() {
            eprintln!("跳过（测试音频不存在）");
            return;
        }
        assert!(!ALLOWED_EXT.contains(&ext_of(&p).as_str()));
    }
}
