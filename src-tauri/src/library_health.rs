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
use crate::state::Song;

/// 低码率门槛（kbps）。低于它算"码率偏低"。
const LOW_BITRATE: u32 = 128;
/// 假无损门槛：标称无损但码率低于它，基本是转码出来的
const FAKE_LOSSLESS_BITRATE: u32 = 700;

/// 维度键（与前端一致）
/// 「无歌词」「无封面」拆成两个独立维度：可以分别处理，互不牵连。
pub const DIMENSIONS: [(&str, &str); 8] = [
    ("missing", "缺失文件"),
    ("duplicate", "重复曲目"),
    ("tags", "标签残缺"),
    ("quality", "低码率 / 假无损"),
    ("lyric", "无歌词"),
    ("cover", "无封面"),
    ("naming", "命名不规范"),
    ("all", "全部歌曲"),
];

/// 全部歌曲维度的 key。不是「问题」维度：不计红点、不参与自动补全。
pub const DIM_ALL: &str = "all";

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
    /// 全部歌曲维度的详细信息（仅 `all` 维度填充；其余维度不读标签，保持轻量）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<IssueMeta>,
}

/// 「全部歌曲」维度每首歌的详细信息（来自 lofty 读到的容器 + 标签）。
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct IssueMeta {
    /// 容器格式名，如 `Mp3` / `Flac`
    pub format: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<u32>,
    pub track_no: Option<u32>,
    /// 码率 kbps（0 = 未知）
    pub bitrate: u32,
    /// 采样率 Hz（0 = 未知）
    pub sample_rate: u32,
    /// 位深 bit（0 = 未知）
    pub bits_per_sample: u8,
    /// 声道数（0 = 未知）
    pub channels: u8,
    /// 是否有内嵌封面
    pub has_cover: bool,
    /// 是否有歌词（关联文件或同目录 .lrc）
    pub has_lyric: bool,
    /// 该曲是否为无损容器（flac/wav/alac），供前端标注
    pub lossless: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DimensionResult {
    pub key: String,
    pub label: String,
    pub count: usize,
    pub items: Vec<Issue>,
    /// 该维度全部问题条目的稳定 id 列表（概览只带 id 不带重明细，供红点按差集判新增）
    pub ids: Vec<String>,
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
        // 「全部歌曲」是信息维度：计数 = 总曲目数，不返回 ids（不计入红点差集）
        if key == DIM_ALL {
            dims.push(DimensionResult {
                key: key.to_string(),
                label: label.to_string(),
                count: songs.len(),
                items: Vec::new(),
                ids: Vec::new(),
            });
            continue;
        }
        let items = if key == "duplicate" {
            duplicates(songs)
        } else {
            Vec::new()
        };
        let ids: Vec<String> = if key == "duplicate" {
            items.iter().map(|i| i.id.clone()).collect()
        } else {
            songs.iter().filter(|s| light_match(key, s)).map(|s| s.id.clone()).collect()
        };
        let count = ids.len();
        dims.push(DimensionResult {
            key: key.to_string(),
            label: label.to_string(),
            count,
            items,
            ids,
        });
    }
    HealthOverview {
        total: songs.len(),
        dims,
    }
}

/// 轻量维度的计数（不构造明细，避免大曲库上做无谓的字符串拼接）
fn light_match(key: &str, s: &Song) -> bool {
    match key {
        "missing" => !Path::new(&s.filepath).is_file(),
        "tags" => tag_gap(s).is_some(),
        "quality" => quality_gap(s).is_some(),
        "lyric" => lyric_gap(s).is_some(),
        "cover" => cover_gap(s).is_some(),
        "naming" => s.online.is_none() && naming_gap(&s.filepath).is_some(),
        _ => false,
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
    } else if key == DIM_ALL {
        // 全部歌曲：逐首读标签/容器，填充详细信息
        songs.iter().map(all_issue).collect()
    } else {
        songs
            .iter()
            .filter_map(|s| single_issue(key, s))
            .collect()
    };
    let ids = items.iter().map(|i| i.id.clone()).collect();
    DimensionResult {
        key: key.to_string(),
        label: label.to_string(),
        count: items.len(),
        items,
        ids,
    }
}

/// 「全部歌曲」维度的一条记录：读 lofty 标签 + 容器信息，装进 `IssueMeta`。
///
/// 每首都要读一次文件（几十首到几百首）。这是用户**主动点开**才发生的，
/// 不在 overview 里做，所以可接受。
fn all_issue(s: &Song) -> Issue {
    let meta = tagging::read_track_meta(&s.filepath);
    let ext = Path::new(&s.filepath)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let lossless = matches!(ext.as_str(), "flac" | "wav" | "alac");
    let issue_meta = IssueMeta {
        format: meta
            .as_ref()
            .map(|m| m.format.clone())
            .unwrap_or_default(),
        album: meta
            .as_ref()
            .and_then(|m| m.album.clone())
            .unwrap_or_default(),
        album_artist: meta
            .as_ref()
            .and_then(|m| m.album_artist.clone())
            .unwrap_or_default(),
        genre: meta
            .as_ref()
            .and_then(|m| m.genre.clone())
            .unwrap_or_default(),
        year: meta.as_ref().and_then(|m| m.year),
        track_no: meta.as_ref().and_then(|m| m.track_no),
        bitrate: meta.as_ref().and_then(|m| m.bitrate).unwrap_or(0),
        sample_rate: meta.as_ref().and_then(|m| m.sample_rate).unwrap_or(0),
        bits_per_sample: meta.as_ref().and_then(|m| m.bits_per_sample).unwrap_or(0),
        channels: meta.as_ref().and_then(|m| m.channels).unwrap_or(0),
        has_cover: meta.as_ref().map(|m| m.cover.is_some()).unwrap_or(false),
        has_lyric: (!s.lrc_path.is_empty() && Path::new(&s.lrc_path).is_file())
            || crate::audio_meta::find_matching_lrc(&s.filepath).is_some(),
        lossless,
    };
    Issue {
        id: s.id.clone(),
        title: s.title.clone(),
        artist: s.artist.clone(),
        path: s.filepath.clone(),
        detail: String::new(),
        action: "none".into(),
        size: file_size(&s.filepath),
        duration: s.duration,
        online: s.online.is_some(),
        meta: Some(issue_meta),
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
        meta: None,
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
                meta: None,
            });
        }
    }
    out
}

/// 便利入口：整库 → 概览
pub fn scan_overview(songs: &[Song]) -> HealthOverview {
    overview(songs)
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

    #[test]
    fn all_dimension_counts_every_song_and_has_no_ids() {
        let songs = vec![
            song("1", "夜行", "五年", 200_000, "Z:/nope/a.mp3"),
            song("2", "白日梦醒", "周太初", 180_000, "Z:/nope/b.mp3"),
        ];
        let ov = overview(&songs);
        let all = ov.dims.iter().find(|d| d.key == DIM_ALL).expect("应有全部歌曲维度");
        assert_eq!(all.label, "全部歌曲");
        assert_eq!(all.count, 2, "计数应为全部歌曲数");
        assert!(all.items.is_empty(), "概览不返回 all 的明细");
        assert!(all.ids.is_empty(), "ids 为空，不参与红点差集");
    }

    #[test]
    fn all_dimension_detail_returns_one_item_with_meta_per_song() {
        let dir = std::env::temp_dir().join(format!("aurora_hall_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 造一个最小 WAV 文件（lofty 可读），另一首指向不存在的路径（meta 全部为默认）
        let wav = dir.join("t.wav");
        let frames = 8_000u32; // 1 秒 @8k
        let data_len = frames * 2;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&8_000u32.to_le_bytes());
        b.extend_from_slice(&16_000u32.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        b.extend_from_slice(&vec![0u8; data_len as usize]);
        std::fs::write(&wav, b).unwrap();

        let songs = vec![
            song("1", "测试歌", "五年", 1_000, &wav.to_string_lossy()),
            song("2", "缺文件歌", "某人", 500, "Z:/nope/none.mp3"),
        ];
        let d = detail("all", &songs);
        assert_eq!(d.count, 2);
        assert_eq!(d.items.len(), 2);
        let first = &d.items[0];
        let meta = first.meta.as_ref().expect("all 维度应带 meta");
        assert!(!meta.format.is_empty(), "应读得到容器格式");
        assert!(meta.sample_rate > 0, "应读得到采样率");
        assert!(meta.lossless, "wav 应标为无损容器");
        // 不存在的文件：meta 仍存在（全默认），不能 panic
        let second = &d.items[1];
        assert_eq!(second.meta.as_ref().unwrap().bitrate, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
