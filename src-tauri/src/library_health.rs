//! 曲库体检 —— 只读扫描，不改动任何文件。
//!
//! 六个维度，**按需计算**：前端点哪个维度才算哪个。
//! 全量预扫（几十个文件读标签）会在大曲库上卡几秒，没有必要 ——
//! 用户真正关心的是"点开某一类，看到具体是哪几首"。
//!
//! 所有判据都在这里，前端只负责展示与筛选。

use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use crate::download::tagging;
use crate::state::{Song, LIBRARY_ID};

/// 低码率门槛（kbps）。低于它算"码率偏低"。
const LOW_BITRATE: u32 = 128;
/// 假无损门槛：标称无损但码率低于它，基本是转码出来的
const FAKE_LOSSLESS_BITRATE: u32 = 700;

/// 维度键（与前端一致）
/// 「无歌词」「无封面」拆成两个独立维度：可以分别处理，互不牵连。
pub const DIMENSIONS: [(&str, &str); 7] = [
    ("missing", "缺失文件"),
    ("duplicate", "重复曲目"),
    ("tags", "标签残缺"),
    ("quality", "低码率 / 假无损"),
    ("lyric", "无歌词"),
    ("cover", "无封面"),
    ("naming", "命名不规范"),
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub path: String,
    /// 问题描述（中文，直接显示）
    pub detail: String,
    /// 建议动作：`remove`（移除索引）/ `enrich`（补全）/ `none`
    pub action: String,
    /// 文件大小（字节）。取不到为 0。
    /// 重复曲目要靠它判断"留哪个"（通常留大的、也就是音质好的）。
    pub size: u64,
    /// 时长（毫秒），来自索引。重复曲目靠它区分版本。
    pub duration: u64,
    /// 是否在线收听（缓存到本地的在线歌）—— 体检行上标「在线」，删除时删缓存
    pub online: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DimensionResult {
    pub key: String,
    pub label: String,
    pub count: usize,
    pub items: Vec<Issue>,
}

/// 全库概览：每个维度的计数（不返回明细，用于左侧列表）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthOverview {
    pub total: usize,
    pub dims: Vec<DimensionResult>,
}

/// 计数概览。`duplicate` 需要遍历全部，其它都很轻。
pub fn overview(songs: &[Song]) -> HealthOverview {
    let mut dims: Vec<DimensionResult> = Vec::new();
    for (key, label) in DIMENSIONS {
        let items = if key == "duplicate" {
            duplicates(songs)
        } else {
            Vec::new()
        };
        let count = if key == "duplicate" {
            items.len()
        } else {
            count_light(key, songs)
        };
        dims.push(DimensionResult {
            key: key.to_string(),
            label: label.to_string(),
            count,
            items,
        });
    }
    HealthOverview {
        total: songs.len(),
        dims,
    }
}

/// 轻量维度的计数（不构造明细，避免大曲库上做无谓的字符串拼接）
fn count_light(key: &str, songs: &[Song]) -> usize {
    match key {
        "missing" => songs
            .iter()
            .filter(|s| !Path::new(&s.filepath).is_file())
            .count(),
        "tags" => songs.iter().filter(|s| tag_gap(s).is_some()).count(),
        "quality" => songs.iter().filter(|s| quality_gap(s).is_some()).count(),
        "lyric" => songs.iter().filter(|s| lyric_gap(s).is_some()).count(),
        "cover" => songs.iter().filter(|s| cover_gap(s).is_some()).count(),
        "naming" => songs
            .iter()
            .filter(|s| s.online.is_none() && naming_gap(&s.filepath).is_some())
            .count(),
        _ => 0,
    }
}

/// 某个维度的完整明细
pub fn detail(key: &str, songs: &[Song]) -> DimensionResult {
    let label = DIMENSIONS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, l)| *l)
        .unwrap_or("未知维度");
    let items: Vec<Issue> = if key == "duplicate" {
        duplicates(songs)
    } else {
        songs
            .iter()
            .filter_map(|s| single_issue(key, s))
            .collect()
    };
    DimensionResult {
        key: key.to_string(),
        label: label.to_string(),
        count: items.len(),
        items,
    }
}

fn single_issue(key: &str, s: &Song) -> Option<Issue> {
    let (detail, action) = match key {
        "missing" => {
            if Path::new(&s.filepath).is_file() {
                return None;
            }
            ("文件不存在（可能已被移动或删除）".to_string(), "remove")
        }
        "tags" => (tag_gap(s)?, "enrich"),
        "quality" => (quality_gap(s)?, "none"),
        "lyric" => (lyric_gap(s)?, "enrich"),
        "cover" => (cover_gap(s)?, "enrich"),
        "naming" => {
            if s.online.is_some() {
                return None;
            }
            (naming_gap(&s.filepath)?, "none")
        }
        _ => return None,
    };
    Some(Issue {
        id: s.id.clone(),
        title: s.title.clone(),
        artist: s.artist.clone(),
        path: s.filepath.clone(),
        detail,
        action: action.to_string(),
        size: file_size(&s.filepath),
        duration: s.duration,
        online: s.online.is_some(),
    })
}

/// 文件大小。取不到（文件缺失 / 无权限）返回 0，不报错。
fn file_size(path: &str) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

// ---------------------------------------------------------------- 各维度判据

fn tag_gap(s: &Song) -> Option<String> {
    let mut gaps: Vec<&str> = Vec::new();
    if s.artist.trim().is_empty() {
        gaps.push("缺歌手");
    }
    if s.album.trim().is_empty() {
        gaps.push("缺专辑");
    }
    if s.duration == 0 {
        gaps.push("时长未知");
    }
    if gaps.is_empty() {
        None
    } else {
        Some(gaps.join(" / "))
    }
}

fn quality_gap(s: &Song) -> Option<String> {
    let meta = tagging::read_track_meta(&s.filepath)?;
    let bitrate = meta.bitrate.unwrap_or(0);
    let ext = Path::new(&s.filepath)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // 只认解码器支持的格式。ape 已从导入白名单移除（没有解码器），
    // 继续把它当"无损"会让这类文件被误判成"假无损"。
    let lossless = matches!(ext.as_str(), "flac" | "wav" | "alac");
    if lossless && bitrate > 0 && bitrate < FAKE_LOSSLESS_BITRATE {
        return Some(format!("标称无损但码率只有 {bitrate}k，疑似转码"));
    }
    if bitrate > 0 && bitrate < LOW_BITRATE {
        return Some(format!("码率偏低 {bitrate}k"));
    }
    if bitrate >= 800 {
        return None;
    }
    None
}

/// 维度「无歌词」：只看歌词缺失（不管封面）。
fn lyric_gap(s: &Song) -> Option<String> {
    let lyric_ok = (!s.lrc_path.is_empty() && Path::new(&s.lrc_path).is_file())
        || crate::audio_meta::find_matching_lrc(&s.filepath).is_some();
    if lyric_ok {
        None
    } else {
        Some("无歌词".to_string())
    }
}

/// 维度「无封面」：只看内嵌封面缺失（不管歌词）。
fn cover_gap(s: &Song) -> Option<String> {
    match tagging::read_track_meta(&s.filepath) {
        Some(meta) if meta.cover.is_some() => None,
        Some(_) => Some("无封面".to_string()),
        None => Some("读不到标签（可能无封面）".to_string()),
    }
}

/// 命名不规范：残留 `-五年` 之类的署名后缀、或带 `【】` `()` 等营销标记。
///
/// 返回的提示带上「规范建议」：明确指出应该改成什么格式，而不只是指出问题。
fn naming_gap(path: &str) -> Option<String> {
    // 在线歌的缓存文件名是系统生成的 id（如 658991cc000.ogg），不是用户命名 → 不参与命名检查
    // （调用方用 filepath，这里无法区分；改为在 single_issue/count_light 侧跳过 online）
    let stem = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())?;
    let mut reasons: Vec<&str> = Vec::new();
    if stem.contains('【') || stem.contains('】') {
        reasons.push("带【】标记");
    }
    if stem.contains('(') && stem.contains(')') {
        reasons.push("带括号备注");
    }
    if stem.to_lowercase().contains("http") {
        reasons.push("文件名含网址");
    }
    if stem.contains('_') {
        reasons.push("含下划线");
    }
    // 文件名末尾的 `-署名` 已由 split_artist_title 处理，这里不重复报
    if reasons.is_empty() {
        None
    } else {
        // 规范格式：`歌手 - 歌名`；括号/下划线/网址等一律去掉或转成空格
        let hint = "建议改为「歌手 - 歌名」格式（去掉括号备注/下划线/网址）";
        Some(format!("{} → {}", reasons.join(" / "), hint))
    }
}

/// 重复曲目：同「归一化歌名 + 归一化歌手」出现两次以上。
///
/// `Issue.detail` 里写清"与另外 N 首重复"，`path` 是本条自己的路径。
fn duplicates(songs: &[Song]) -> Vec<Issue> {
    let mut buckets: HashMap<String, Vec<&Song>> = HashMap::new();
    for s in songs {
        let key = format!(
            "{}|{}",
            crate::audio_meta::split_artist_title(&s.title).1.to_lowercase(),
            s.artist.to_lowercase()
        );
        buckets.entry(key).or_default().push(s);
    }
    let mut out: Vec<Issue> = Vec::new();
    for (_, group) in buckets.iter().filter(|(_, g)| g.len() > 1) {
        // 时长差超过 2 秒的视为不同版本（现场版 / 伴奏），不算重复
        let base = group[0];
        let same: Vec<&&Song> = group
            .iter()
            .filter(|s| {
                base.duration == 0
                    || s.duration == 0
                    || base.duration.abs_diff(s.duration) <= 2000
            })
            .collect();
        if same.len() < 2 {
            continue;
        }
        for (i, s) in same.iter().enumerate() {
            out.push(Issue {
                id: s.id.clone(),
                title: s.title.clone(),
                artist: s.artist.clone(),
                path: s.filepath.clone(),
                detail: format!("同组第 {} / {} 首，可能重复", i + 1, same.len()),
                action: "remove".into(),
                size: file_size(&s.filepath),
                duration: s.duration,
                online: s.online.is_some(),
            });
        }
    }
    out
}

/// 便利入口：整库 → 概览
pub fn scan_overview(songs: &[Song]) -> HealthOverview {
    overview(songs)
}

/// 当前歌单 id 是否值得体检（只有整库有意义）
pub fn should_scan(dir_id: &str) -> bool {
    dir_id == LIBRARY_ID
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::now_ts;

    fn song(id: &str, title: &str, artist: &str, dur: u64, path: &str) -> Song {
        Song {
            id: id.into(),
            filepath: path.into(),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            duration: dur,
            lrc_path: String::new(),
            added_at: now_ts(),
            online: None,
        }
    }

    #[test]
    fn flags_missing_files() {
        let songs = vec![song("1", "夜行", "五年", 1000, "Z:/nope/none.mp3")];
        let d = detail("missing", &songs);
        assert_eq!(d.count, 1);
    }

    #[test]
    fn duplicate_needs_matching_duration() {
        let songs = vec![
            song("1", "夜行", "五年", 200_000, "Z:/a.mp3"),
            song("2", "夜行", "五年", 201_000, "Z:/b.mp3"),
            song("3", "夜行", "五年", 340_000, "Z:/c.mp3"),
        ];
        let d = detail("duplicate", &songs);
        // 前两首算重复，第三首是另一个版本
        assert_eq!(d.count, 2);
    }

    #[test]
    fn naming_flags_brackets() {
        assert!(naming_gap("C:/x/夜行【DJ版】.mp3").is_some());
        assert!(naming_gap("C:/x/夜行.mp3").is_none());
    }
}
