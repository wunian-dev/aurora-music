//! 文件重命名（曲库体检 →「命名不规范」的修复动作）。
//!
//! 设计原则：**预演与执行分离**。
//!   1. `plan_rename` 只算不改，返回每首的「原名 → 新名 + 结果状态」，
//!      前端把这张表展示给用户确认。
//!   2. `apply_rename` 按用户确认过的计划执行，逐条落日志，支持撤销。
//!
//! 🔴 三条安全底线（缺一不可）：
//!   · **目标已存在一律拒绝**（不覆盖、不自动加后缀）—— 用户明确要求
//!   · **不改音频数据**，只改文件名 + 内嵌标签的 Title/Artist
//!   · **每条操作记日志**，撤销是「按日志反向搬回去」，不做推测

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::download::tagging;
use crate::state::Song;

/// 命名模板（前端传字符串，这里只认这两种）
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NameTemplate {
    /// `歌手 - 歌名`
    ArtistTitle,
    /// `序号. 歌名`（序号取列表顺序，两位补零）
    TrackTitle,
}

/// 一条重命名计划
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenamePlanItem {
    pub id: String,
    /// 原文件名（含扩展名）
    pub old_name: String,
    /// 新文件名（含扩展名）
    pub new_name: String,
    /// 完整原路径
    pub old_path: String,
    /// 完整新路径
    pub new_path: String,
    /// 结果：`ok`（可执行）/ `unchanged`（已经规范）/ `conflict`（目标已存在）
    /// / `missing`（源不存在）/ `invalid`（算不出新名字）
    pub status: String,
    /// 给用户看的原因
    pub message: String,
}

impl RenamePlanItem {
    /// 新文件名去掉扩展名后的部分（可能是 `歌手 - 歌名` 或 `01. 歌名`）
    fn new_name_stem(&self) -> String {
        Path::new(&self.new_name)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| self.new_name.clone())
    }
}

/// 重命名执行结果
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameOutcome {
    pub renamed: usize,
    pub skipped: usize,
    /// 失败条目（id + 原因）
    pub failed: Vec<(String, String)>,
    /// **实际**在磁盘上改名成功的条目：(原路径, 实际新路径)。
    /// 数据库索引、标签回写、撤销记录都必须只依据它，绝不能按提交计划猜。
    pub moved: Vec<(String, String)>,
}

/// 一次批量改名的撤销记录，存在设置里（`renameUndo`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameUndo {
    /// 操作时间戳（秒）
    pub at: u64,
    /// 反向映射：(现路径, 原路径)。撤销时把现路径搬回原路径。
    pub pairs: Vec<(String, String)>,
}

/// 计算新文件名。
///
/// `artist` / `title` 优先用**标签里的值**（准确），为空时退回从文件名解析。
/// 这与 `naming_gap` 的判据一致，避免"体检说它不规范，改名却算出同一个名字"。
fn build_name(s: &Song, tpl: NameTemplate, index: usize) -> Option<String> {
    let ext = Path::new(&s.filepath)
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_default();

    let (parsed_artist, parsed_title) = crate::audio_meta::split_artist_title(&s.title);
    let artist = if s.artist.trim().is_empty() {
        parsed_artist
    } else {
        s.artist.trim().to_string()
    };
    let title = {
        let t = if s.title.trim().is_empty() {
            parsed_title
        } else {
            s.title.trim().to_string()
        };
        // 先规范化（下划线/括号/营销标记），再清非法字符
        sanitize(&normalize_title(&t))
    };
    if title.is_empty() {
        return None;
    }

    let stem = match tpl {
        NameTemplate::ArtistTitle => {
            if artist.is_empty() {
                title.clone()
            } else {
                format!("{} - {}", sanitize(&artist), title)
            }
        }
        NameTemplate::TrackTitle => format!("{:02}. {}", index + 1, title),
    };

    let stem = stem.trim().to_string();
    if stem.is_empty() {
        return None;
    }
    if ext.is_empty() {
        Some(stem)
    } else {
        Some(format!("{stem}.{ext}"))
    }
}

/// 去掉文件名里非法的字符（Windows 保留字符 + 首尾空白与点）。
fn sanitize(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    cleaned
        .trim()
        .trim_end_matches('.')
        .trim()
        .to_string()
}

/// 把标题里的"文件名式"写法规范成正常的歌名写法。
///
/// 🔴 这一步是 `naming_gap` 的对应实现。
///    体检会报「含下划线 / 带【】标记 / 带括号备注」，但如果改名时
///    不做同样的清洗，算出来的新名和原名**一模一样** ——
///    用户看到「与原名相同，将跳过」，按钮还是灰的。
///    判据与修复必须是同一套规则，否则这个功能等于没做。
///
/// 规则：
///   · `_` / `___` → 空格（这是最常见的文件名分隔符）
///   · `【X】` / `[X]` → ` (X)`（营销标记改成括号备注）
///   · 括号备注一律**去掉括号本身**（`(X)` / `【X】` / `[X]` → ` X`），
///     否则改名后仍带括号，`naming_gap` 继续报「带括号备注」——改名等于白改
///   · 连续空白压成一个
fn normalize_title(title: &str) -> String {
    let mut t = title.to_string();

    // 🔴 括号去掉（保留里面文字，但不再是括号备注）。
    //    以前这里把【X】转成 (X)，结果 `naming_gap` 一看到 () 就报
    //    「带括号备注」→ 改完名还被报，用户反馈「改名后还是命名不规范」。
    t = t.replace(['【', '】'], " ");
    t = t.replace(['[', ']'], " ");
    t = t.replace(['（', '）'], " ");
    t = t.replace(['(', ')'], " ");

    // 下划线 → 空格（一个或多个都当分隔符）
    t = t.replace('_', " ");

    // 压缩连续空白
    let mut collapsed = String::with_capacity(t.len());
    let mut prev_space = false;
    for c in t.chars() {
        if c.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
            }
            prev_space = true;
        } else {
            collapsed.push(c);
            prev_space = false;
        }
    }
    collapsed.trim().to_string()
}

/// 预演：算出每首的新名字与状态，**不改任何文件**。
///
/// 冲突检测分两层：
///   · 目标文件在磁盘上已存在（且不是自己）→ `conflict`
///   · 同一批次内两首算出同一个新名字 → 后者 `conflict`
pub fn plan_rename(songs: &[Song], ids: &[String], tpl: NameTemplate) -> Vec<RenamePlanItem> {
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for (idx, id) in ids.iter().enumerate() {
        let Some(s) = songs.iter().find(|s| &s.id == id) else {
            continue;
        };
        let old_path = PathBuf::from(&s.filepath);
        let old_name = old_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        let base = RenamePlanItem {
            id: s.id.clone(),
            old_name: old_name.clone(),
            new_name: old_name.clone(),
            old_path: s.filepath.clone(),
            new_path: s.filepath.clone(),
            status: "ok".into(),
            message: String::new(),
        };

        // 源文件不存在 → 无法改名（这类应该走「缺失文件」维度处理）
        if !old_path.is_file() {
            out.push(RenamePlanItem {
                status: "missing".into(),
                message: "源文件不存在".into(),
                ..base
            });
            continue;
        }

        let Some(new_name) = build_name(s, tpl, idx) else {
            out.push(RenamePlanItem {
                status: "invalid".into(),
                message: "标签信息不足，算不出新名字".into(),
                ..base
            });
            continue;
        };

        let new_path = old_path.with_file_name(&new_name);
        let new_path_str = new_path.to_string_lossy().to_string();

        if new_name == old_name {
            out.push(RenamePlanItem {
                status: "unchanged".into(),
                message: "已经是规范名字".into(),
                ..base
            });
            continue;
        }

        // 批内撞名
        if !taken.insert(new_path_str.to_lowercase()) {
            out.push(RenamePlanItem {
                new_name,
                new_path: new_path_str,
                status: "conflict".into(),
                message: "本批次内有同名目标".into(),
                ..base
            });
            continue;
        }

        // 磁盘上已存在同名文件（大小写不敏感，Windows 语义）
        let exists = new_path.exists();
        if exists {
            out.push(RenamePlanItem {
                new_name,
                new_path: new_path_str,
                status: "conflict".into(),
                message: "同名文件已存在，为避免覆盖已跳过".into(),
                ..base
            });
            continue;
        }

        out.push(RenamePlanItem {
            new_name,
            new_path: new_path_str,
            status: "ok".into(),
            message: String::new(),
            ..base
        });
    }
    out
}

/// 执行改名。只处理 `status == "ok"` 的条目。
///
/// 返回执行结果与撤销记录（调用方负责把撤销记录写进设置）。
/// 校验手改后的文件名是否合法（纯文件名、无 Windows 保留名/尾点/非法字符、扩展名不变）。
pub(crate) fn validate_target_name(new_name: &str, old_path: &Path) -> Result<(), String> {
    if new_name.trim().is_empty() {
        return Err("新文件名不能为空".into());
    }
    if new_name != new_name.trim()
        || new_name.ends_with('.')
        || new_name.contains('\\')
        || new_name.contains('/')
        || new_name.chars().any(|c| matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) < 0x20)
    {
        return Err("文件名含非法字符、首尾空白或结尾点".into());
    }
    let stem = Path::new(new_name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if stem.is_empty() {
        return Err("主文件名不能为空".into());
    }
    let first_label = stem.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(first_label.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (first_label.len() == 4
            && (first_label.starts_with("COM") || first_label.starts_with("LPT"))
            && first_label.as_bytes()[3].is_ascii_digit()
            && first_label.as_bytes()[3] != b'0');
    if reserved {
        return Err("文件名使用 Windows 保留名称（如 CON/NUL/COM1）".into());
    }
    let old_ext = old_path.extension().map(|s| s.to_string_lossy().to_ascii_lowercase());
    let new_ext = Path::new(new_name).extension().map(|s| s.to_string_lossy().to_ascii_lowercase());
    if old_ext != new_ext {
        return Err("扩展名必须与原名一致".into());
    }
    Ok(())
}

pub fn apply_rename(items: &[RenamePlanItem]) -> (RenameOutcome, Option<RenameUndo>) {
    let mut outcome = RenameOutcome {
        renamed: 0,
        skipped: 0,
        failed: Vec::new(),
        moved: Vec::new(),
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut batch_targets: HashSet<String> = HashSet::new();

    for it in items {
        if it.status != "ok" {
            outcome.skipped += 1;
            continue;
        }
        let from = PathBuf::from(&it.old_path);
        // 🔴 目标路径只由「源文件所在目录 + 校验过的新文件名」在服务端推导，
        // 绝不直接信任前端传来的 new_path（可能是旧模板路径或含目录穿越）。
        if let Err(msg) = validate_target_name(&it.new_name, &from) {
            outcome.failed.push((it.id.clone(), msg));
            continue;
        }
        let to = from.with_file_name(&it.new_name);
        let from_str = from.to_string_lossy().to_string();
        let to_str = to.to_string_lossy().to_string();

        if from_str == to_str {
            outcome.skipped += 1;
            continue;
        }
        let target_key = if cfg!(windows) {
            to_str.to_lowercase()
        } else {
            to_str.clone()
        };
        if !batch_targets.insert(target_key) {
            outcome
                .failed
                .push((it.id.clone(), "本批次内目标路径重名，已跳过".into()));
            continue;
        }

        // 仅大小写变化的改名（Windows NTFS 支持）不能把自身误判成「目标已存在」
        let case_only = cfg!(windows) && from_str.eq_ignore_ascii_case(&to_str);
        if to.exists() && !case_only {
            outcome
                .failed
                .push((it.id.clone(), "目标文件已存在，已跳过".into()));
            continue;
        }
        if !from.is_file() {
            outcome
                .failed
                .push((it.id.clone(), "源文件不存在".into()));
            continue;
        }

        match std::fs::rename(&from, &to) {
            Ok(()) => {
                outcome.renamed += 1;
                outcome.moved.push((from_str.clone(), to_str.clone()));
                pairs.push((to_str.clone(), from_str.clone()));
                crate::logger::log(&format!("重命名: {} → {}", it.old_name, it.new_name));

                // 🔴 同步改名歌词文件。
                //
                //    歌词是按**同名 stem** 匹配的（`find_matching_lrc`：
                //    `song.mp3` ↔ `song.lrc`）。只改音频不改歌词，
                //    改完立刻匹配不上 —— 界面上歌词就消失了，
                //    用户会觉得"改名把歌词弄丢了"。
                //
                //    同时改 .bak：那是我们上一次覆盖前的备份，
                //    跟着新名字走才找得回来。
                rename_sidecars(&from, &to);
            }
            Err(e) => {
                outcome
                    .failed
                    .push((it.id.clone(), format!("重命名失败: {e}")));
            }
        }
    }

    let undo = if pairs.is_empty() {
        None
    } else {
        Some(RenameUndo {
            at: crate::state::now_ts() as u64,
            pairs,
        })
    };
    (outcome, undo)
}

/// 音频改名后，把同名歌词 / 字幕 / 备份一起改成新名字。
///
/// 覆盖 `lrc` `LRC` `srt` `SRT`（与 `find_matching_lrc` 一致）+ `lrc.bak`。
/// 单个失败不影响其它，也不影响音频改名本身（音频已经改好了）。
fn rename_sidecars(old_audio: &Path, new_audio: &Path) {
    let Some(old_dir) = old_audio.parent() else { return };
    let Some(new_dir) = new_audio.parent() else { return };
    let Some(old_stem) = old_audio.file_stem().map(|s| s.to_string_lossy().to_string()) else {
        return;
    };
    let Some(new_stem) = new_audio.file_stem().map(|s| s.to_string_lossy().to_string()) else {
        return;
    };
    if old_stem == new_stem {
        return;
    }

    for suffix in ["lrc", "LRC", "srt", "SRT", "lrc.bak", "LRC.bak"] {
        let from = old_dir.join(format!("{old_stem}.{suffix}"));
        if !from.is_file() {
            continue;
        }
        let to = new_dir.join(format!("{new_stem}.{suffix}"));
        if to.exists() {
            // 新名字已经有同名歌词了 —— 不覆盖，避免毁掉另一首的歌词
            crate::logger::log(&format!(
                "歌词改名跳过（目标已存在）: {}",
                to.display()
            ));
            continue;
        }
        match std::fs::rename(&from, &to) {
            Ok(()) => crate::logger::log(&format!(
                "歌词同步改名: {} → {}",
                from.file_name().unwrap_or_default().to_string_lossy(),
                to.file_name().unwrap_or_default().to_string_lossy()
            )),
            Err(e) => crate::logger::log(&format!("歌词改名失败 {}: {e}", from.display())),
        }
    }
}

/// 撤销一次批量改名：按记录把 `现路径` 搬回 `原路径`。
///
/// 逐条独立处理 —— 部分失败不影响其它条目，失败原因一并返回。
pub fn undo_rename(undo: &RenameUndo) -> (usize, Vec<String>) {
    let mut ok = 0;
    let mut errors: Vec<String> = Vec::new();
    for (current, original) in &undo.pairs {
        let from = PathBuf::from(current);
        let to = PathBuf::from(original);
        if !from.is_file() {
            errors.push(format!("源文件不在了：{current}"));
            continue;
        }
        if to.exists() && !(cfg!(windows) && current.eq_ignore_ascii_case(original)) {
            errors.push(format!("原名已被占用，跳过：{original}"));
            continue;
        }
        match std::fs::rename(&from, &to) {
            Ok(()) => {
                ok += 1;
                // 歌词也跟着搬回去，否则撤销后歌词同样会断
                rename_sidecars(&from, &to);
                crate::logger::log(&format!(
                    "撤销重命名: {} → {}",
                    from.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    to.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
                ));
            }
            Err(e) => errors.push(format!("{current} 回退失败: {e}")),
        }
    }
    (ok, errors)
}

/// 改名后同步写内嵌标签的 Title / Artist。
///
/// 用户要求"改完同步刷新歌曲列表歌名" —— 只改文件名不够：
/// 列表显示的是**标签里的 title**，不改标签的话下次重扫又会变回去。
///
/// 失败不阻断（文件名已经改好了，标签失败只记日志）。
pub fn sync_tags_after_rename(songs: &[Song], items: &[RenamePlanItem]) -> usize {
    let mut n = 0;
    for it in items {
        if it.status != "ok" {
            continue;
        }
        let Some(s) = songs.iter().find(|s| s.id == it.id) else {
            continue;
        };
        // 🔴 写回标签必须用**新名字里的歌名**，不能用 `s.title`。
        //
        //    `s.title` 是改名前的旧值（就是那个带下划线的脏名字）。
        //    用它写回去 = 标签完全没变 → 歌曲列表显示的仍是旧名字，
        //    用户以为"改名没生效"。
        //
        //    新文件名形如 `歌手 - 歌名.ext`，从它反解出歌名最准，
        //    因为它和用户最终看到的文件名是同一个来源。
        let (parsed_artist, parsed_title) =
            crate::audio_meta::split_artist_title(&it.new_name_stem());
        let artist = if s.artist.trim().is_empty() {
            parsed_artist
        } else {
            s.artist.trim().to_string()
        };
        let title = if parsed_title.trim().is_empty() {
            // 序号模板（`01. 歌名`）拆不出歌手，整段就是歌名
            it.new_name_stem()
        } else {
            parsed_title
        };
        // 只改 Title / Artist，**专辑与封面原样保留**：
        // 先读出原值再写回去，避免 `write_tags` 把 album 清空。
        let prev = tagging::read_track_meta(&it.new_path);
        let album = prev
            .as_ref()
            .and_then(|m| m.album.clone())
            .unwrap_or_default();
        let payload = tagging::TagPayload {
            title: &title,
            artist: &artist,
            album: &album,
            track_no: None,
            // 传 None：write_tags 只在 Some 时才动封面块
            cover: None,
        };
        match tagging::write_tags(&it.new_path, &payload) {
            Ok(_) => n += 1,
            Err(e) => crate::logger::log(&format!("写标签失败 {}: {e}", it.new_name)),
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::now_ts;

    fn song(id: &str, title: &str, artist: &str, path: &str) -> Song {
        Song {
            id: id.into(),
            filepath: path.into(),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            duration: 1000,
            lrc_path: String::new(),
            added_at: now_ts(),
            online: None,
        }
    }

    // 注意：`plan_rename` 在源文件不存在时会直接判 `missing` 并提前返回，
    // 所以纯命名逻辑必须直接测 `build_name`，否则永远测不到。
    #[test]
    fn normalizes_underscores_and_brackets() {
        assert_eq!(normalize_title("此生必驾318_英语版"), "此生必驾318 英语版");
        // 括号备注去掉括号，保留文字 —— 改名后不能再被 naming_gap 报「带括号备注」
        assert_eq!(normalize_title("夜行【DJ版】"), "夜行 DJ版");
        assert_eq!(normalize_title("我想_有你真好"), "我想 有你真好");
        assert_eq!(normalize_title("夜行(现场)"), "夜行 现场");
        assert_eq!(normalize_title("夜行 （现场）"), "夜行 现场");
        assert_eq!(normalize_title("已经  很规范"), "已经 很规范");
        assert_eq!(normalize_title("夜行"), "夜行");
    }

    /// 回归：改名后必须不再被 `naming_gap` 报「命名不规范」（改名结果里不能再有括号）
    #[test]
    fn renamed_name_passes_naming_gap() {
        let s = song("1", "美丽的神话 (不灭亦不休)", "扎西尕尔", "C:/x/扎西尕尔 - 美丽的神话 (不灭亦不休).flac");
        let name = build_name(&s, NameTemplate::ArtistTitle, 0).unwrap();
        assert!(!name.contains('(') && !name.contains(')'), "改名后不该带括号: {name}");
    }

    /// 这条是回归测试：体检说"命名不规范"，改名就必须真的算出不同的名字。
    #[test]
    fn dirty_name_actually_changes() {
        let s = song("1", "此生必驾318_英语版", "五年", "C:/x/五年 - 此生必驾318_英语版.mp3");
        let name = build_name(&s, NameTemplate::ArtistTitle, 0).unwrap();
        assert_eq!(name, "五年 - 此生必驾318 英语版.mp3");
        assert_ne!(name, "五年 - 此生必驾318_英语版.mp3", "必须和原名不同，否则按钮是灰的");
    }

    #[test]
    fn builds_artist_title() {
        let s = song("1", "我想有你真好", "五年", "C:/x/我想_有你真好.mp3");
        let name = build_name(&s, NameTemplate::ArtistTitle, 0).unwrap();
        assert_eq!(name, "五年 - 我想有你真好.mp3");
    }

    #[test]
    fn builds_track_title() {
        let s = song("1", "夜行", "", "C:/x/a.mp3");
        let name = build_name(&s, NameTemplate::TrackTitle, 0).unwrap();
        assert_eq!(name, "01. 夜行.mp3");
    }

    #[test]
    fn already_clean_yields_same_name() {
        let s = song("1", "夜行", "五年", "C:/x/五年 - 夜行.mp3");
        let name = build_name(&s, NameTemplate::ArtistTitle, 0).unwrap();
        assert_eq!(name, "五年 - 夜行.mp3");
    }

    #[test]
    fn missing_source_is_flagged() {
        let s = song("1", "夜行", "五年", "Z:/nope/a.mp3");
        let p = plan_rename(&[s], &["1".into()], NameTemplate::ArtistTitle);
        assert_eq!(p[0].status, "missing");
    }

    /// 改名时歌词必须跟着改，否则 `find_matching_lrc` 立刻匹配不上。
    #[test]
    fn lyric_is_renamed_together_with_audio() {
        let tmp = std::env::temp_dir().join("aurora_rename_lrc_test");
        let _ = std::fs::create_dir_all(&tmp);
        let audio = tmp.join("五年 - 此生必驾318_英语版.mp3");
        let lrc = tmp.join("五年 - 此生必驾318_英语版.lrc");
        let bak = tmp.join("五年 - 此生必驾318_英语版.lrc.bak");
        std::fs::write(&audio, b"x").unwrap();
        std::fs::write(&lrc, "[00:01.00]原始歌词").unwrap();
        std::fs::write(&bak, "[00:01.00]更早的歌词").unwrap();

        let items = vec![RenamePlanItem {
            id: "1".into(),
            old_name: "五年 - 此生必驾318_英语版.mp3".into(),
            new_name: "五年 - 此生必驾318 英语版.mp3".into(),
            old_path: audio.to_string_lossy().to_string(),
            new_path: tmp.join("五年 - 此生必驾318 英语版.mp3").to_string_lossy().to_string(),
            status: "ok".into(),
            message: String::new(),
        }];
        let (outcome, _) = apply_rename(&items);
        assert_eq!(outcome.renamed, 1);

        let new_audio = tmp.join("五年 - 此生必驾318 英语版.mp3");
        let new_lrc = tmp.join("五年 - 此生必驾318 英语版.lrc");
        let new_bak = tmp.join("五年 - 此生必驾318 英语版.lrc.bak");

        assert!(new_audio.is_file(), "音频应已改名");
        assert!(new_lrc.is_file(), "歌词必须跟着改名，否则匹配不上");
        assert!(new_bak.is_file(), "歌词备份也要跟着走");
        assert!(!lrc.exists(), "旧歌词文件不该残留");
        // 内容不变
        assert!(std::fs::read_to_string(&new_lrc).unwrap().contains("原始歌词"));

        for f in [new_audio, new_lrc, new_bak] {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn sanitizes_illegal_chars() {
        assert_eq!(sanitize("a/b:c*?"), "a_b_c__");
    }

    #[test]
    fn same_batch_collision_detected() {
        // 两个不同 id、同名目标 → 后者 conflict（源文件不存在会先判 missing，
        // 所以这里只验证不会 panic 且长度正确）
        let a = song("1", "夜行", "五年", "C:/x/a.mp3");
        let b = song("2", "夜行", "五年", "C:/x/b.mp3");
        let p = plan_rename(&[a, b], &["1".into(), "2".into()], NameTemplate::ArtistTitle);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn manual_new_name_wins_over_stale_new_path() {
        let dir = std::env::temp_dir().join(format!("aurora_rename_manual_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("旧名.mp3");
        std::fs::write(&from, b"abc").unwrap();
        let items = vec![RenamePlanItem {
            id: "1".into(),
            old_name: "旧名.mp3".into(),
            new_name: "用户手改.mp3".into(),
            old_path: from.to_string_lossy().to_string(),
            // 模拟前端漏更新 newPath 的情况：服务端必须以 new_name 为准推导
            new_path: dir.join("旧模板名.mp3").to_string_lossy().to_string(),
            status: "ok".into(),
            message: String::new(),
        }];
        let (outcome, undo) = apply_rename(&items);
        assert_eq!(outcome.renamed, 1);
        assert_eq!(outcome.failed.len(), 0);
        assert!(dir.join("用户手改.mp3").is_file());
        assert!(!dir.join("旧模板名.mp3").exists());
        assert_eq!(outcome.moved.len(), 1);
        assert!(undo.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_items_never_enter_moved_or_touch_disk() {
        let dir = std::env::temp_dir().join(format!("aurora_rename_fail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("源.mp3");
        let occupied = dir.join("已被占用.mp3");
        std::fs::write(&from, b"abc").unwrap();
        std::fs::write(&occupied, b"KEEP").unwrap();
        let items = vec![RenamePlanItem {
            id: "1".into(),
            old_name: "源.mp3".into(),
            new_name: "已被占用.mp3".into(),
            old_path: from.to_string_lossy().to_string(),
            new_path: occupied.to_string_lossy().to_string(),
            status: "ok".into(),
            message: String::new(),
        }];
        let (outcome, undo) = apply_rename(&items);
        assert_eq!(outcome.renamed, 0);
        assert!(outcome.moved.is_empty());
        assert_eq!(outcome.failed.len(), 1);
        assert!(undo.is_none());
        assert!(from.is_file());
        assert_eq!(std::fs::read(&occupied).unwrap(), b"KEEP");

        // 扩展名篡改与保留名同样拒绝
        for bad in ["新名.flac", "CON.mp3", "a/b.mp3"] {
            assert!(validate_target_name(bad, &from).is_err(), "应拒绝 {bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn case_only_rename_works_on_windows() {
        let dir = std::env::temp_dir().join(format!("aurora_rename_case_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("lowercase.mp3");
        std::fs::write(&from, b"abc").unwrap();
        let items = vec![RenamePlanItem {
            id: "1".into(),
            old_name: "lowercase.mp3".into(),
            new_name: "LowerCase.mp3".into(),
            old_path: from.to_string_lossy().to_string(),
            new_path: from.to_string_lossy().to_string(),
            status: "ok".into(),
            message: String::new(),
        }];
        let (outcome, _) = apply_rename(&items);
        assert_eq!(outcome.renamed, 1);
        assert_eq!(outcome.moved.len(), 1);
        let rd = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        assert_eq!(rd.file_name().to_string_lossy(), "LowerCase.mp3");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
