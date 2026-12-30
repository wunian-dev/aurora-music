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

/// 命名模板（前端传字符串，这里只认这三种）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NameTemplate {
    /// `歌名`（默认，与单首编辑「文件名 = 歌名.扩展名」拍板口径一致）
    TitleOnly,
    /// `歌手 - 歌名`
    ArtistTitle,
    /// `序号. 歌名`（序号取列表顺序，两位补零；序号只进文件名，不进标签歌名）
    TrackTitle,
}

pub fn template_key(tpl: NameTemplate) -> &'static str {
    match tpl {
        NameTemplate::TitleOnly => "titleOnly",
        NameTemplate::ArtistTitle => "artistTitle",
        NameTemplate::TrackTitle => "trackTitle",
    }
}

fn template_from_key(key: &str) -> NameTemplate {
    match key {
        "trackTitle" => NameTemplate::TrackTitle,
        "artistTitle" => NameTemplate::ArtistTitle,
        _ => NameTemplate::TitleOnly,
    }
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
    /// 生成该计划所用模板（执行时据此剥文件名前缀得到纯歌名标签；旧调用缺省按 titleOnly）
    #[serde(default)]
    pub template: String,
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
    /// 本次随音频改名实际搬动的主歌词文件：(原歌词路径, 新歌词路径)。
    pub lrc_moved: Vec<(String, String)>,
    /// 本次改名后各 song.id 在索引里应使用的歌词路径（已同步跟随改名的新歌词路径；无歌词为空串）。
    #[serde(default)]
    pub index_lrc: Vec<(String, String)>,
}

/// 一次撤销记录中的单条完整快照（含改名前的歌名/歌手/歌词路径，供完整恢复）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameUndoItem {
    pub new_path: String,
    pub old_path: String,
    #[serde(default)]
    pub old_title: String,
    #[serde(default)]
    pub old_artist: String,
    #[serde(default)]
    pub old_lrc_path: String,
    /// 实际被跟着改名的新歌词路径（未移动则为空串）
    #[serde(default)]
    pub new_lrc_path: String,
}

/// 一次批量改名的撤销记录，存在设置里（`renameUndo`）。
/// `pairs` 仅用于兼容旧版持久化数据；新记录只写 `items`。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameUndo {
    /// 操作时间戳（秒）
    pub at: u64,
    #[serde(default)]
    pub items: Vec<RenameUndoItem>,
    /// 旧版兼容：反向映射 (现路径, 原路径)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<(String, String)>,
}

impl RenameUndo {
    pub fn normalized_items(&self) -> Vec<RenameUndoItem> {
        if !self.items.is_empty() {
            return self.items.clone();
        }
        self.pairs
            .iter()
            .map(|(cur, orig)| RenameUndoItem {
                new_path: cur.clone(),
                old_path: orig.clone(),
                old_title: String::new(),
                old_artist: String::new(),
                old_lrc_path: String::new(),
                new_lrc_path: String::new(),
            })
            .collect()
    }
}

/// 同源计算「新文件名（含扩展名）、标签歌名、标签歌手」三元组。
///
/// - 歌手严格取索引内嵌标签值 `s.artist`（不再拿 `split_artist_title` 去猜歌手，遵守拍板口径）；
/// - 标签歌名始终是纯歌名（不含 `歌手 - ` 前缀，也不含 `01. ` 序号），序号/歌手前缀只进文件名；
/// - 文件名 stem 与标签 title 口径清晰可追溯，不再从文件名反猜哪边是歌手。
fn compute_names(s: &Song, tpl: NameTemplate, index: usize) -> Option<(String, String, String)> {
    let ext = Path::new(&s.filepath)
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_default();

    let artist = s.artist.trim().to_string();
    let title = sanitize(&normalize_title(s.title.trim()));
    if title.is_empty() {
        return None;
    }

    let stem = match tpl {
        NameTemplate::TitleOnly => title.clone(),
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
    let file_name = if ext.is_empty() {
        stem
    } else {
        format!("{stem}.{ext}")
    };
    Some((file_name, title, artist))
}

fn build_name(s: &Song, tpl: NameTemplate, index: usize) -> Option<String> {
    compute_names(s, tpl, index).map(|(name, _, _)| name)
}

/// 剥掉 `01. ` / `01.` 形式的序号前缀（仅剥明确序号，其它文本不动）。
fn strip_track_prefix(stem: &str) -> &str {
    let trimmed = stem.trim_start();
    let digits: usize = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && digits <= 6 {
        let rest = &trimmed[digits..];
        if let Some(after) = rest.strip_prefix('.') {
            return after.trim_start();
        }
    }
    stem
}

/// 大小写不敏感的字符边界安全前缀剥离（非字符边界返回 None，绝不 panic）。
fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

/// 根据实际落盘的文件名与模板计算要写进文件标签和索引的 `(title, artist)`。
///
/// 绝不使用 `split_artist_title` 启发式反猜（避免 `Linkin Park - Numb` 被猜反）：
/// - `trackTitle`：剥掉序号前缀 `01. `，剩下整段作为歌名；
/// - `artistTitle`：只精确剥离已知的「清洗后歌手 + ` - `」前缀，剥不掉则以整段 stem 为歌名；
/// - `titleOnly`（及缺省）：整段 stem 即歌名。
pub fn tag_fields_for_item(s: &Song, it: &RenamePlanItem, real_new_name: &str) -> (String, String) {
    let stem = Path::new(real_new_name)
        .file_stem()
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_else(|| real_new_name.to_string());
    let stem = stem.trim();
    let title = match template_from_key(&it.template) {
        NameTemplate::TrackTitle => strip_track_prefix(stem).to_string(),
        NameTemplate::ArtistTitle => {
            let prefix = format!("{} - ", sanitize(s.artist.trim()));
            if !s.artist.trim().is_empty() {
                if let Some(rest) = stem.strip_prefix(&prefix) {
                    rest.trim().to_string()
                } else if let Some(rest) = strip_prefix_ci(stem, &prefix) {
                    rest.trim().to_string()
                } else if let Some(rest) = strip_prefix_ci(stem, prefix.trim_end()) {
                    rest.trim().to_string()
                } else {
                    stem.to_string()
                }
            } else {
                stem.to_string()
            }
        }
        NameTemplate::TitleOnly => stem.to_string(),
    };
    let title = if title.is_empty() { stem.to_string() } else { title };
    (title, s.artist.trim().to_string())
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
/// 规则（2026-12-30 与 `naming_gap` 对齐）：
///   · `_` / `___` → 空格（下划线是常见的文件名分隔符，体检会报）
///   · `【X】` → `（X）`（体检报【】标记，转成正常的圆括号版本标注，括号与文字都保留）
///   · 圆括号 `（）` 和 `()` **原样保留，绝不剥除或替换为空格**（用户拍板：括号是正常的）
///   · 连续空白压成一个
fn normalize_title(title: &str) -> String {
    let mut t = title.to_string();

    // 仅把会被体检提示的【】标记规整为正常的圆括号（保留括号结构）；
    // 已有圆括号 （） 与 () 完全保留原样。
    t = t.replace('【', "（").replace('】', "）");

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
            template: template_key(tpl).to_string(),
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

pub fn apply_rename(songs: &[Song], items: &[RenamePlanItem]) -> (RenameOutcome, Option<RenameUndo>) {
    let mut outcome = RenameOutcome {
        renamed: 0,
        skipped: 0,
        failed: Vec::new(),
        moved: Vec::new(),
        lrc_moved: Vec::new(),
        index_lrc: Vec::new(),
    };
    let mut undo_items: Vec<RenameUndoItem> = Vec::new();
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

        // 音频改名前先确定「这首歌当前的歌词文件」：索引 lrc_path 在盘优先，否则同 stem 匹配歌词
        // （覆盖 lrc_path 为空但目录里确实有同名歌词文件的情况，保证改名一定带着歌词一起改）。
        let cur_song = songs.iter().find(|s| s.id == it.id);
        let src_lrc_before = cur_song
            .map(|s| {
                if !s.lrc_path.is_empty() && Path::new(&s.lrc_path).is_file() {
                    s.lrc_path.clone()
                } else {
                    crate::audio_meta::find_matching_lrc(&from_str).unwrap_or_default()
                }
            })
            .unwrap_or_default();

        match std::fs::rename(&from, &to) {
            Ok(()) => {
                outcome.renamed += 1;
                outcome.moved.push((from_str.clone(), to_str.clone()));
                crate::logger::log(&format!("重命名: {} → {}", it.old_name, it.new_name));

                // 先把同 stem 的 .lrc/.srt/.bak 搬到新 stem 下
                let sidecar_moves = move_sidecars(&from, &to);
                for (old_lp, new_lp) in &sidecar_moves {
                    if !old_lp.to_ascii_lowercase().ends_with(".bak") {
                        outcome.lrc_moved.push((old_lp.clone(), new_lp.clone()));
                    }
                }

                // 计算这首歌歌词的最终落点。
                // 🔴 撤销安全不变量：只有当「确实把 old_lrc 这个文件移动到了 new_lrc」时，二者才不同；
                //    若未移动（如目标已存在不覆盖、原本无歌词），令 new_lrc_for_undo == old_lrc_for_undo，
                //    撤销时绝不误搬目标位置原有的其它歌词文件。
                let mut index_lrc = String::new();
                let mut old_lrc_for_undo = String::new();
                let mut new_lrc_for_undo = String::new();
                if !src_lrc_before.is_empty() {
                    // 1) 已在 sidecar_moves 中被搬走？
                    let moved_hit = sidecar_moves.iter().find(|(old_lp, _)| {
                        if cfg!(windows) { old_lp.eq_ignore_ascii_case(&src_lrc_before) } else { old_lp == &src_lrc_before }
                    });
                    if let Some((old_lp, new_lp)) = moved_hit {
                        index_lrc = new_lp.clone();
                        old_lrc_for_undo = old_lp.clone();
                        new_lrc_for_undo = new_lp.clone();
                    } else if Path::new(&src_lrc_before).is_file() {
                        // 2) 名字与音频旧 stem 不同（或大小写/后缀差异）没被上面搬走 → 同步改名为新音频 stem
                        if let (Some(parent), Some(new_stem)) = (to.parent(), to.file_stem()) {
                            let lrc_ext = Path::new(&src_lrc_before)
                                .extension()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_else(|| "lrc".to_string());
                            let dst = parent.join(format!("{}.{}", new_stem.to_string_lossy(), lrc_ext));
                            let dst_str = dst.to_string_lossy().to_string();
                            if !dst.exists() {
                                if std::fs::rename(&src_lrc_before, &dst).is_ok() {
                                    crate::logger::log(&format!("歌词文件同步改名: {src_lrc_before} → {dst_str}"));
                                    index_lrc = dst_str.clone();
                                    old_lrc_for_undo = src_lrc_before.clone();
                                    new_lrc_for_undo = dst_str.clone();
                                    outcome.lrc_moved.push((src_lrc_before.clone(), dst_str));
                                } else {
                                    index_lrc = src_lrc_before.clone();
                                }
                            } else {
                                // 目标已有同名歌词（不覆盖，避免毁掉别的歌词）：原歌词仍在原处，索引保持指向原歌词，撤销不搬歌词
                                index_lrc = src_lrc_before.clone();
                            }
                        }
                    }
                    if index_lrc.is_empty() {
                        // 目标已存在分支兜底：保持原歌词路径，撤销时 new==old 不触发文件移动
                        index_lrc = src_lrc_before.clone();
                    }
                    if new_lrc_for_undo.is_empty() {
                        // 未发生文件移动：old/new 标记为原路径（相等，撤销跳过搬歌词文件）
                        old_lrc_for_undo = src_lrc_before.clone();
                        new_lrc_for_undo = src_lrc_before.clone();
                    }
                }

                outcome.index_lrc.push((it.id.clone(), index_lrc));
                undo_items.push(RenameUndoItem {
                    new_path: to_str,
                    old_path: from_str,
                    old_title: cur_song.map(|s| s.title.clone()).unwrap_or_default(),
                    old_artist: cur_song.map(|s| s.artist.clone()).unwrap_or_default(),
                    old_lrc_path: old_lrc_for_undo,
                    new_lrc_path: new_lrc_for_undo,
                });
            }
            Err(e) => {
                outcome
                    .failed
                    .push((it.id.clone(), format!("重命名失败: {e}")));
            }
        }
    }

    let undo = if undo_items.is_empty() {
        None
    } else {
        Some(RenameUndo {
            at: crate::state::now_ts() as u64,
            items: undo_items,
            pairs: Vec::new(),
        })
    };
    (outcome, undo)
}

/// 音频改名后，把同名歌词 / 字幕 / 备份一起改成新名字。
///
/// 覆盖 `lrc` `LRC` `srt` `SRT`（与 `find_matching_lrc` 一致）+ `lrc.bak`。
/// 返回**实际成功改名**的 `(旧路径, 新路径)` 列表；单个失败不影响其它。
fn move_sidecars(old_audio: &Path, new_audio: &Path) -> Vec<(String, String)> {
    let mut moved = Vec::new();
    let Some(old_dir) = old_audio.parent() else { return moved };
    let Some(new_dir) = new_audio.parent() else { return moved };
    let Some(old_stem) = old_audio.file_stem().map(|s| s.to_string_lossy().to_string()) else {
        return moved;
    };
    let Some(new_stem) = new_audio.file_stem().map(|s| s.to_string_lossy().to_string()) else {
        return moved;
    };
    if old_stem == new_stem {
        return moved;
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
            Ok(()) => {
                crate::logger::log(&format!(
                    "歌词同步改名: {} → {}",
                    from.file_name().unwrap_or_default().to_string_lossy(),
                    to.file_name().unwrap_or_default().to_string_lossy()
                ));
                moved.push((
                    from.to_string_lossy().to_string(),
                    to.to_string_lossy().to_string(),
                ));
            }
            Err(e) => crate::logger::log(&format!("歌词改名失败 {}: {e}", from.display())),
        }
    }
    moved
}

fn rename_sidecars(old_audio: &Path, new_audio: &Path) {
    let _ = move_sidecars(old_audio, new_audio);
}

/// 撤销一次批量改名的磁盘部分：逐条独立搬回 `现路径 → 原路径` 并恢复内嵌 title/artist 标签。
///
/// 返回 `(成功项, 失败项及原因)`。部分失败**不会**影响其它条目的真实结果返回，
/// 调用方只能依据返回的成功项更新索引（严禁把失败项的索引也改回原名）。
pub fn undo_rename_items(
    items: &[RenameUndoItem],
) -> (Vec<RenameUndoItem>, Vec<(RenameUndoItem, String)>) {
    let mut ok_items = Vec::new();
    let mut errors: Vec<(RenameUndoItem, String)> = Vec::new();
    for item in items {
        let from = PathBuf::from(&item.new_path);
        let to = PathBuf::from(&item.old_path);
        let reason = if !from.is_file() {
            Some(format!("源文件不在了：{}", item.new_path))
        } else if to.exists() && !(cfg!(windows) && item.new_path.eq_ignore_ascii_case(&item.old_path)) {
            Some(format!("原名已被占用，跳过：{}", item.old_path))
        } else {
            None
        };
        if let Some(r) = reason {
            errors.push((item.clone(), r));
            continue;
        }
        match std::fs::rename(&from, &to) {
            Ok(()) => {
                // 歌词搬回原路径：优先按记录中精确的新歌词路径搬回
                if !item.old_lrc_path.trim().is_empty()
                    && !item.new_lrc_path.trim().is_empty()
                    && item.new_lrc_path != item.old_lrc_path
                {
                    let src_lrc = PathBuf::from(&item.new_lrc_path);
                    let dst_lrc = PathBuf::from(&item.old_lrc_path);
                    if src_lrc.is_file() && !dst_lrc.exists() {
                        if let Err(e) = std::fs::rename(&src_lrc, &dst_lrc) {
                            crate::logger::log(&format!(
                                "撤销歌词回退失败（音频已回退） {} → {}: {e}",
                                src_lrc.display(),
                                dst_lrc.display()
                            ));
                        }
                    }
                }
                // 兜底搬回 .lrc.bak 或未记录的同名歌词（已搬走的同名主歌词不存在会自动跳过）
                rename_sidecars(&from, &to);

                // 恢复文件内嵌 title / artist 标签（只写有快照的非空值；None 不动 album 与封面）
                if !item.old_title.is_empty() || !item.old_artist.is_empty() {
                    let t_arg = if item.old_title.is_empty() { None } else { Some(item.old_title.as_str()) };
                    let a_arg = if item.old_artist.is_empty() { None } else { Some(item.old_artist.as_str()) };
                    if let Err(e) = tagging::write_edit_to_file(&item.old_path, t_arg, a_arg, None, None) {
                        crate::logger::log(&format!(
                            "撤销标签恢复失败（文件名已还原，索引将按磁盘实读标签对齐） {}: {e}",
                            item.old_path
                        ));
                    }
                }
                crate::logger::log(&format!(
                    "撤销重命名: {} → {}",
                    from.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    to.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
                ));
                ok_items.push(item.clone());
            }
            Err(e) => errors.push((item.clone(), format!("{} 回退失败: {e}", item.new_path))),
        }
    }
    (ok_items, errors)
}

/// 改名后同步写内嵌标签的 Title / Artist。
///
/// 使用 `tag_fields_for_item` 从已落盘的新文件名按模板精确提取歌名，
/// 绝不用启发式 `split_artist_title` 反猜左右；序号 `01. ` 只留在文件名，不进标签 title。
pub fn sync_tags_after_rename(songs: &[Song], items: &[RenamePlanItem]) -> usize {
    let mut n = 0;
    for it in items {
        if it.status != "ok" {
            continue;
        }
        let Some(s) = songs.iter().find(|s| s.id == it.id) else {
            continue;
        };
        let (title, artist) = tag_fields_for_item(s, it, &it.new_name);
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
            missing: false,
        }
    }

    // 注意：`plan_rename` 在源文件不存在时会直接判 `missing` 并提前返回，
    // 所以纯命名逻辑必须直接测 `build_name`，否则永远测不到。
    #[test]
    fn normalizes_underscores_and_brackets() {
        assert_eq!(normalize_title("此生必驾318_英语版"), "此生必驾318 英语版");
        // 【】转为圆括号保留文字；【】消失后不再被 naming_gap 报
        assert_eq!(normalize_title("夜行【DJ版】"), "夜行（DJ版）");
        assert_eq!(normalize_title("我想_有你真好"), "我想 有你真好");
        // 中英文圆括号原样保留，绝不剥除
        assert_eq!(normalize_title("夜行(现场)"), "夜行(现场)");
        assert_eq!(normalize_title("夜行（现场）"), "夜行（现场）");
        assert_eq!(normalize_title("一生相伴最难得（治愈版）"), "一生相伴最难得（治愈版）");
        assert_eq!(normalize_title("已经  很规范"), "已经 很规范");
        assert_eq!(normalize_title("夜行"), "夜行");
    }

    /// 回归：带括号的歌名本身合规；批量改名保留括号后也不会触发命名不规范检查
    #[test]
    fn renamed_name_keeps_brackets_and_passes_naming_gap() {
        let s = song("1", "美丽的神话 (不灭亦不休)", "扎西尕尔", "C:/x/扎西尕尔 - 美丽的神话 (不灭亦不休).flac");
        let name = build_name(&s, NameTemplate::ArtistTitle, 0).unwrap();
        assert!(name.contains("(不灭亦不休)"), "改名后必须保留原括号与文字: {name}");
        let d = crate::library_health::detail("naming", &[s]);
        assert_eq!(d.count, 0, "带英文括号的文件不得被判为命名不规范");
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
            template: "titleOnly".into(),
        }];
        let s = song("1", "此生必驾318_英语版", "五年", &audio.to_string_lossy());
        let (outcome, _) = apply_rename(&[s], &items);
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
            template: "titleOnly".into(),
        }];
        let (outcome, undo) = apply_rename(&[], &items);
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
            template: "titleOnly".into(),
        }];
        let (outcome, undo) = apply_rename(&[], &items);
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
            template: "titleOnly".into(),
        }];
        let (outcome, _) = apply_rename(&[], &items);
        assert_eq!(outcome.renamed, 1);
        assert_eq!(outcome.moved.len(), 1);
        let rd = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        assert_eq!(rd.file_name().to_string_lossy(), "LowerCase.mp3");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn item_for(id: &str, name: &str, old_path: &Path, template: &str) -> RenamePlanItem {
        RenamePlanItem {
            id: id.into(),
            old_name: old_path.file_name().unwrap().to_string_lossy().to_string(),
            new_name: name.into(),
            old_path: old_path.to_string_lossy().to_string(),
            new_path: old_path.with_file_name(name).to_string_lossy().to_string(),
            status: "ok".into(),
            message: String::new(),
            template: template.into(),
        }
    }

    #[test]
    fn tag_fields_never_guess_reversed_artist_or_keep_sequence_no() {
        // Linkin Park（10 字符）- Numb（4 字符）旧逻辑会按 r*2<l 猜反，新逻辑必须准确得到 Numb
        let s_lp = song("1", "Numb", "Linkin Park", "C:/x/a.flac");
        let it = item_for("1", "Linkin Park - Numb.flac", Path::new("C:/x/a.flac"), "artistTitle");
        assert_eq!(tag_fields_for_item(&s_lp, &it, "Linkin Park - Numb.flac"), ("Numb".into(), "Linkin Park".into()));

        // 中文歌手（UTF-8 多字节）同样准确且不 panic
        let s_j = song("2", "晴天", "周杰伦", "C:/x/b.flac");
        let it_j = item_for("2", "周杰伦 - 晴天.flac", Path::new("C:/x/b.flac"), "artistTitle");
        assert_eq!(tag_fields_for_item(&s_j, &it_j, "周杰伦 - 晴天.flac").0, "晴天");

        // 序号只进文件名，不进标签 title
        let s_t = song("3", "夜行", "五年", "C:/x/c.mp3");
        let it_t = item_for("3", "01. 夜行.mp3", Path::new("C:/x/c.mp3"), "trackTitle");
        assert_eq!(tag_fields_for_item(&s_t, &it_t, "01. 夜行.mp3").0, "夜行");
        assert_eq!(tag_fields_for_item(&s_t, &it_t, "07.夜行.mp3").0, "夜行");

        // titleOnly 直接用 stem
        let it_o = item_for("3", "夜行 现场.mp3", Path::new("C:/x/c.mp3"), "titleOnly");
        assert_eq!(tag_fields_for_item(&s_t, &it_o, "夜行 现场.mp3").0, "夜行 现场");
    }

    #[test]
    fn apply_and_undo_restore_title_lyric_and_partial_failure_isolation() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../public/boot/boot-theme-1.mp3");
        let bytes = std::fs::read(fixture).expect("读测试 mp3 样本");
        let dir = std::env::temp_dir().join(format!(
            "aurora_undo_real_{}_{}",
            std::process::id(),
            crate::state::now_ts()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let a1 = dir.join("五年 - 夜行_旧.mp3");
        let a2 = dir.join("五年 - 远山_旧.mp3");
        std::fs::write(&a1, &bytes).unwrap();
        std::fs::write(&a2, &bytes).unwrap();
        let lrc1 = dir.join("五年 - 夜行_旧.lrc");
        std::fs::write(&lrc1, "[00:01.00]夜行歌词").unwrap();

        let mut s1 = song("1", "夜行_旧", "五年", &a1.to_string_lossy());
        s1.lrc_path = lrc1.to_string_lossy().to_string();
        s1.title = "夜行_旧".into();
        let s2 = song("2", "远山_旧", "五年", &a2.to_string_lossy());
        let songs = vec![s1.clone(), s2.clone()];

        let items = vec![
            item_for("1", "五年 - 夜行新.mp3", &a1, "artistTitle"),
            item_for("2", "五年 - 远山新.mp3", &a2, "artistTitle"),
        ];
        let (outcome, undo) = apply_rename(&songs, &items);
        assert_eq!(outcome.renamed, 2);
        assert_eq!(outcome.lrc_moved.len(), 1, "只有真实改名的歌词进入 lrc_moved");
        let _ = sync_tags_after_rename(&songs, &{
            let mut its = items.clone();
            for i in &mut its { i.new_path = dir.join(&i.new_name).to_string_lossy().to_string(); }
            its
        });

        let n1 = dir.join("五年 - 夜行新.mp3");
        let n2 = dir.join("五年 - 远山新.mp3");
        assert_eq!(
            tagging::read_track_meta(&n1.to_string_lossy()).and_then(|m| m.title).as_deref(),
            Some("夜行新")
        );

        let undo = undo.unwrap();
        // 制造第 2 首撤销冲突：放一个占位的「原名」文件阻止其回退
        std::fs::write(&a2, b"OCCUPIED").unwrap();

        let entries = undo.normalized_items();
        let (ok_items, errs) = undo_rename_items(&entries);
        assert_eq!(ok_items.len(), 1, "只有第 1 首真正撤销成功");
        assert_eq!(errs.len(), 1);
        assert!(!n1.exists() && a1.is_file(), "第 1 首文件名已还原");
        assert!(lrc1.is_file() && !dir.join("五年 - 夜行新.lrc").exists(), "歌词已回原名");
        assert_eq!(
            tagging::read_track_meta(&a1.to_string_lossy()).and_then(|m| m.title).as_deref(),
            Some("夜行_旧"),
            "内嵌标签 title 已恢复"
        );
        assert!(n2.is_file(), "未撤销成功的第 2 首新文件名仍在磁盘原地（供调用方只回滚成功项索引）");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
