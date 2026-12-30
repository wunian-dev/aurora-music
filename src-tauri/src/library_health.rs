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
pub const DIMENSIONS: [(&str, &str); 9] = [
    ("missing", "缺失文件"),
    ("duplicate", "重复曲目"),
    ("tags", "标签残缺"),
    ("quality", "低码率 / 假无损"),
    ("lyric", "无歌词"),
    ("cover", "无封面"),
    ("naming", "命名不规范"),
    ("metaname", "歌名与文件名不同"),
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
    // 预扫描一次文件标签供 quality / cover 两个维度共用：
    // 原实现对每个维度各跑一次 `light_match`，导致全库每个音频文件被 lofty 打开读两遍。
    let mut quality_flags = vec![false; songs.len()];
    let mut cover_flags = vec![false; songs.len()];
    let mut metaname_flags = vec![false; songs.len()];
    for (i, s) in songs.iter().enumerate() {
        if s.online.is_some() || s.filepath.is_empty() || !Path::new(&s.filepath).is_file() {
            continue;
        }
        let meta = tagging::read_track_meta(&s.filepath);
        quality_flags[i] = quality_gap_meta(meta.as_ref(), &s.filepath).is_some();
        cover_flags[i] = cover_gap_meta(meta.as_ref()).is_some();
        metaname_flags[i] = metaname_gap_with_meta(s, meta.as_ref()).is_some();
    }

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
        let ids: Vec<String> = match key {
            "duplicate" => items.iter().map(|i| i.id.clone()).collect(),
            "quality" => songs.iter().zip(&quality_flags).filter(|(_, &f)| f).map(|(s, _)| s.id.clone()).collect(),
            "cover" => songs.iter().zip(&cover_flags).filter(|(_, &f)| f).map(|(s, _)| s.id.clone()).collect(),
            "metaname" => songs.iter().zip(&metaname_flags).filter(|(_, &f)| f).map(|(s, _)| s.id.clone()).collect(),
            _ => songs.iter().filter(|s| light_match(key, s)).map(|s| s.id.clone()).collect(),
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

/// 本地歌所在存储根（盘符根/挂载点）是否离线（例如移动硬盘/U 盘未插、网络映射盘断开）。
/// 离线期间文件显示「暂不可用」软标记，但**不计入**体检「缺失文件」红点，防止误删整盘歌曲。
pub fn storage_offline(s: &Song) -> bool {
    s.online.is_none()
        && !s.filepath.is_empty()
        && !Path::new(&s.filepath).is_file()
        && Path::new(&s.filepath)
            .ancestors()
            .last()
            .map(|root| !root.is_dir())
            .unwrap_or(false)
}

/// 轻量维度的计数（不构造明细，避免大曲库上做无谓的字符串拼接）
fn light_match(key: &str, s: &Song) -> bool {
    match key {
        // 在线歌缓存缺失由起播自愈；存储根离线（U 盘/移动硬盘未插）不刷缺失红点
        "missing" => {
            s.online.is_none()
                && !s.filepath.is_empty()
                && !Path::new(&s.filepath).is_file()
                && !storage_offline(s)
        }
        "tags" => tag_gap(s).is_some(),
        "lyric" => lyric_gap(s).is_some(),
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
            if s.online.is_some()
                || s.filepath.is_empty()
                || Path::new(&s.filepath).is_file()
                || storage_offline(s)
            {
                return None;
            }
            ("文件不存在（已保留在歌单中，可重新定位或勾选移出）".to_string(), "remove")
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
        "metaname" => {
            if s.online.is_some() || s.filepath.is_empty() || !Path::new(&s.filepath).is_file() {
                return None;
            }
            let meta = tagging::read_track_meta(&s.filepath);
            (metaname_gap_with_meta(s, meta.as_ref())?, "none")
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
    let meta = tagging::read_track_meta(&s.filepath);
    quality_gap_meta(meta.as_ref(), &s.filepath)
}

fn quality_gap_meta(meta: Option<&crate::download::TrackMeta>, path: &str) -> Option<String> {
    let meta = meta?;
    let bitrate = meta.bitrate.unwrap_or(0);
    let ext = Path::new(path)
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
    let meta = tagging::read_track_meta(&s.filepath);
    cover_gap_meta(meta.as_ref())
}

fn cover_gap_meta(meta: Option<&crate::download::TrackMeta>) -> Option<String> {
    match meta {
        Some(meta) if meta.cover.is_some() => None,
        Some(_) => Some("无封面".to_string()),
        None => Some("读不到标签（可能无封面）".to_string()),
    }
}

/// 命名不规范：残留网址、下划线或 `【】` 标记。
/// 🔴 圆括号（中文全角 `（）` 与英文半角 `()`）属于正常版本标注（如「治愈版」「Live」），
///    用户明确拍板：**括号是正常的，绝不报命名问题**（2026-12-30）。
///
/// 返回的提示带上「规范建议」：明确指出应该改成什么格式，而不只是指出问题。
fn naming_gap(path: &str) -> Option<String> {
    // 在线歌的缓存文件名是系统生成的 id（如 658991cc000.ogg），不是用户命名 → 不参与命名检查
    let stem = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())?;
    let mut reasons: Vec<&str> = Vec::new();
    if stem.contains('【') || stem.contains('】') {
        reasons.push("带【】标记");
    }
    if stem.to_lowercase().contains("http") {
        reasons.push("文件名含网址");
    }
    if stem.contains('_') {
        reasons.push("含下划线");
    }
    // 文件名末尾的 `-署名` 已由 split_artist_title 处理，这里不重复报；圆括号完全豁免
    if reasons.is_empty() {
        None
    } else {
        let hint = "建议清理下划线/【】或网址等多余字符（圆括号 （）/() 为正常标注，无需清理）";
        Some(format!("{} → {}", reasons.join(" / "), hint))
    }
}

/// 「歌名与文件名不同」纯判据（**不过滤任何符号**：括号/下划线/横杠等全部原样比较保留）：
/// - `tag_title`（内嵌元数据歌名）非空：仅当文件名（去扩展名）与 `tag_title.trim()` 完全相等时通过，
///   返回 `(问题说明, 非空目标歌名)` 表示应「把文件名改为内嵌歌名」；
/// - `tag_title` 为空：返回 `(问题说明, "")` 表示应「把文件名写入内嵌歌名」。
pub(crate) fn metaname_diff_with_title(file_stem: &str, tag_title: &str) -> Option<(String, String)> {
    let t = tag_title.trim();
    if !t.is_empty() {
        if file_stem == t {
            None
        } else {
            Some((
                format!("文件名「{file_stem}」≠ 内嵌歌名「{t}」→ 改文件名为内嵌歌名"),
                t.to_string(),
            ))
        }
    } else {
        Some((
            format!("无内嵌歌名标签 → 把文件名「{file_stem}」写入元数据歌名"),
            String::new(),
        ))
    }
}

fn metaname_gap_with_meta(s: &Song, meta: Option<&crate::download::TrackMeta>) -> Option<String> {
    let stem = Path::new(&s.filepath)
        .file_stem()
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_default();
    if stem.is_empty() {
        return None;
    }
    let tag_title = meta
        .and_then(|m| m.title.as_deref())
        .unwrap_or("");
    metaname_diff_with_title(&stem, tag_title).map(|(msg, _)| msg)
}

/// 重复曲目：同「归一化歌名 + 归一化歌手」出现两次以上（仅限真实在盘本地文件，不含 missing/在线歌）。
///
/// `Issue.detail` 里写清"与另外 N 首重复"，`path` 是本条自己的路径。
fn duplicates(songs: &[Song]) -> Vec<Issue> {
    let mut buckets: HashMap<String, Vec<&Song>> = HashMap::new();
    let mut seen_paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    for s in songs {
        // 🔴 只查「真实在盘的本地文件」之间的重复：
        // - 排除 missing 软标记/已不在盘的幽灵索引（改名遗留的旧路径记录不是多一份音频文件，不能算重复）；
        // - 排除在线歌（在线缓存与本地已下载同名是来源不同，不算重复曲目）；
        // - 同一路径去重，绝不让同一路径自我配对。
        if s.online.is_some() || s.missing || s.filepath.is_empty() || !Path::new(&s.filepath).is_file() {
            continue;
        }
        let pk = crate::state::path_key(&s.filepath);
        if !seen_paths.insert(pk) {
            continue;
        }
        let key = format!(
            "{}|{}",
            s.title.trim().to_lowercase(),
            s.artist.trim().to_lowercase()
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
                detail: format!(
                    "同名同歌手（第 {} / {} 首）。可勾选后「移出音乐库」只删索引记录，不会删除本地音频文件",
                    i + 1,
                    same.len()
                ),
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
            missing: false,
        }
    }

    #[test]
    fn flags_missing_files() {
        // 盘符根在线（系统临时目录所在盘）但文件本身不存在 → 计入缺失
        let p = std::env::temp_dir().join(format!("aurora_none_{}.mp3", std::process::id()));
        let songs = vec![song("1", "夜行", "五年", 1000, &p.to_string_lossy())];
        let d = detail("missing", &songs);
        assert_eq!(d.count, 1);
    }

    #[test]
    fn duplicate_needs_matching_duration() {
        // 重复曲目只统计真实在盘的本地文件，测试用真实创建的临时文件
        let dir = std::env::temp_dir().join(format!("aurora_dup_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pa = dir.join("a.mp3");
        let pb = dir.join("b.mp3");
        let pc = dir.join("c.mp3");
        let pd = dir.join("d_online_cache.mp3");
        for p in [&pa, &pb, &pc, &pd] {
            std::fs::write(p, b"fake audio content").unwrap();
        }
        let mut online_s = song("4", "夜行", "五年", 200_500, &pd.to_string_lossy());
        online_s.online = Some(crate::state::OnlineMeta::default());
        let mut ghost_missing = song("5", "夜行", "五年", 200_300, &pa.to_string_lossy());
        ghost_missing.id = "5".into();
        ghost_missing.filepath = dir.join("已不存在的旧名.mp3").to_string_lossy().to_string();
        ghost_missing.missing = true;

        let songs = vec![
            song("1", "夜行", "五年", 200_000, &pa.to_string_lossy()),
            song("2", "夜行", "五年", 201_000, &pb.to_string_lossy()),
            song("3", "夜行", "五年", 340_000, &pc.to_string_lossy()),
            online_s,
            ghost_missing,
        ];
        let d = detail("duplicate", &songs);
        // 仅前两首真实在盘本地文件算重复；第三首是另一版本；在线歌与 missing 幽灵不计入
        assert_eq!(d.count, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn naming_flags_brackets() {
        // 【】仍视为不规范标记
        assert!(naming_gap("C:/x/夜行【DJ版】.mp3").is_some());
        // 中文全角括号与英文半角括号均属正常命名，一律不报
        assert!(naming_gap("C:/x/夜行（DJ版）.mp3").is_none());
        assert!(naming_gap("C:/x/夜行 (Live).mp3").is_none());
        assert!(naming_gap("C:/x/一生相伴最难得（治愈版） - 情的风铃.flac").is_none());
        assert!(naming_gap("C:/x/北京没有你 (戏腔男版).flac").is_none());
        assert!(naming_gap("C:/x/白日梦醒（节奏版） - 周太初.mp3").is_none());
        assert!(naming_gap("C:/x/夜行.mp3").is_none());
        // 下划线与网址仍报
        assert!(naming_gap("C:/x/五年_夜行.mp3").is_some());
        assert!(naming_gap("C:/x/夜行-httpwww.mp3").is_some());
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
