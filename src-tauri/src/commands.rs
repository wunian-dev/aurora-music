//! Tauri Commands —— 前端唯一入口
//!
//! 所有阻塞操作（扫描目录、解析时长、网络请求、下载）都放到
//! `spawn_blocking` 里，主线程只做轻量状态变更，保证长时间运行不卡死。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::audio_meta::{self, is_audio_file};
use crate::download::{self, DownloadSettings, DownloadTask, Quality, QueueStats, RemoteSong,
    CoverArt, TrackMeta};
use crate::lrc::{self, ParsedLyrics};
use crate::media;
use crate::state::{new_id, now_ts, AppState, LibraryData, Snapshot, Song, LIBRARY_ID, ONLINE_ID};

static BUSY_SCAN: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOutcome {
    pub added: usize,
    pub skipped: usize,
    /// 因"平台加密格式"被跳过的数量（.ncm / .kgm / .qmc* 等）。
    /// 单独计数是为了让前端能提示"这不是损坏，是加密格式"——
    /// 混进 `skipped` 里用户只会以为文件坏了。
    #[serde(default)]
    pub locked: usize,
    pub snapshot: Snapshot,
}

fn make_song(_state: &AppState, filepath: &str) -> Option<Song> {
    if !is_audio_file(filepath) {
        return None;
    }
    let path = Path::new(filepath);
    if !path.is_file() {
        return None;
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "未命名".into());
    // 内嵌标签优先（title / artist / album 逐字段取标签），标签缺项按文件名解析兜底
    let tag_meta = crate::download::tagging::read_track_meta(filepath);
    let (artist, title) = audio_meta::resolve_names_with_tags(
        &stem,
        tag_meta.as_ref().and_then(|m| m.title.as_deref()),
        tag_meta.as_ref().and_then(|m| m.artist.as_deref()),
    );
    let album = tag_meta
        .as_ref()
        .and_then(|m| m.album.clone())
        .unwrap_or_default();
    let mut duration = audio_meta::read_duration_ms(filepath);
    if duration == 0 {
        if let Some(dm) = tag_meta.as_ref().and_then(|m| m.duration_ms) {
            duration = dm;
        }
    }
    let lrc_path = audio_meta::find_matching_lrc(filepath).unwrap_or_default();
    Some(Song {
        id: new_id(),
        filepath: filepath.to_string(),
        title,
        artist,
        album,
        duration,
        lrc_path,
        added_at: now_ts(),
        online: None,
        missing: false,
    })
}

use crate::state::path_key;

fn import_paths(state: &AppState, paths: Vec<String>) -> ImportOutcome {
    let mut added = 0usize;
    let mut skipped = 0usize;

    let stream_dir_key = path_key(&crate::online::stream_dir(&state.dir).to_string_lossy());
    let stream_prefix = format!("{}\\", stream_dir_key.trim_end_matches('\\'));

    let existing_songs = state.read(|d| d.songs.clone());
    let mut seen: std::collections::HashSet<String> =
        existing_songs.iter().map(|s| path_key(&s.filepath)).collect();

    let mut fresh: Vec<Song> = Vec::new();
    // 原位替换的缺失记录：id → 新 Song 内容（保持 d.songs 中原来的顺序位置与歌单引用）
    let mut relink_map: Vec<(String, Song)> = Vec::new();
    let mut claimed_missing: std::collections::HashSet<String> = std::collections::HashSet::new();

    for p in paths {
        if !is_audio_file(&p) {
            skipped += 1;
            continue;
        }
        // 在线缓存文件（<数据目录>\stream\...）是在线歌的本地缓存副本，
        // 绝不能作为「本地歌」再次导入，否则在线歌会被复制成 online=None 的本地条目。
        let p_key = path_key(&p);
        if p_key == stream_dir_key || p_key.starts_with(&stream_prefix) {
            skipped += 1;
            continue;
        }
        let key = p_key;
        if seen.contains(&key) {
            skipped += 1;
            continue;
        }
        match make_song(state, &p) {
            Some(mut song) => {
                seen.insert(key);
                // 若曲库里有**唯一一条**同文件名、仍处于 missing 软标记状态的本地记录：
                // 复用原 id 原位更新（相当于文件换目录后重新导入），歌单顺序与成就关联不断。
                let fname = Path::new(&p)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let candidates: Vec<&Song> = existing_songs
                    .iter()
                    .filter(|s| {
                        s.online.is_none()
                            && s.missing
                            && !claimed_missing.contains(&s.id)
                            && Path::new(&s.filepath)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_lowercase() == fname)
                                .unwrap_or(false)
                    })
                    .collect();
                if candidates.len() == 1 {
                    let old = candidates[0];
                    song.id = old.id.clone();
                    song.added_at = old.added_at;
                    if song.lrc_path.is_empty()
                        && !old.lrc_path.is_empty()
                        && Path::new(&old.lrc_path).is_file()
                    {
                        song.lrc_path = old.lrc_path.clone();
                    }
                    song.missing = false;
                    claimed_missing.insert(old.id.clone());
                    relink_map.push((old.id.clone(), song));
                } else {
                    fresh.push(song);
                }
                added += 1;
            }
            None => skipped += 1,
        }
    }

    if added > 0 {
        state.write(|d| {
            for (id, new_song) in relink_map {
                if let Some(slot) = d.songs.iter_mut().find(|s| s.id == id) {
                    *slot = new_song;
                }
            }
            d.songs.extend(fresh);
        });
        state.save_library();
    }

    ImportOutcome {
        added,
        skipped,
        locked: 0,
        snapshot: state.snapshot(),
    }
}

// ---------------------------------------------------------------- 数据读取

#[tauri::command]
pub fn get_snapshot(state: State<'_, AppState>) -> Snapshot {
    state.snapshot()
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Value {
    state.settings_value()
}

#[tauri::command]
pub async fn set_setting(app: AppHandle, key: String, value: Value) -> Result<(), String> {
    // settings.json 写入带 fsync，放到阻塞池执行，不占 WebView 主线程
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<AppState>().set_setting_checked(&key, value)
    })
    .await
    .map_err(|e| format!("设置写盘任务异常: {e}"))?
}

#[tauri::command]
pub fn media_url(path: String) -> String {
    media::media_url(&path)
}

// ---------------------------------------------------------------- 导入 / 扫描

#[tauri::command]
pub async fn import_files(app: AppHandle, paths: Vec<String>) -> ImportOutcome {
    // 每个文件都要 lofty 读时长：拖一批进来就是几百次文件 IO，绝不能占主线程。
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        import_paths(&state, paths)
    })
    .await
    .unwrap_or_else(|_| ImportOutcome {
        added: 0,
        skipped: 0,
        locked: 0,
        snapshot: app.state::<AppState>().snapshot(),
    })
}

#[tauri::command]
pub async fn import_folder(app: AppHandle, folder: String) -> ImportOutcome {
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let mut files: Vec<String> = Vec::new();
        let mut locked = 0usize;
        for entry in walkdir::WalkDir::new(&folder)
            .max_depth(12)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if entry.file_type().is_file() {
                let p = entry.path().to_string_lossy().to_string();
                if is_audio_file(&p) {
                    files.push(p);
                } else if crate::audio_meta::is_locked_audio(&p) {
                    locked += 1;
                }
            }
        }
        files.sort();
        let state = handle.state::<AppState>();
        let mut out = import_paths(&state, files);
        out.locked = locked;
        // 记住目录，供下次启动自动增量扫描
        let mut folders: Vec<String> = state
            .get_setting("importedFolders")
            .and_then(|v| v.as_array().cloned())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        // 只有真实目录才记进 importedFolders（拖入单个非音频文件时 WalkDir 无音频但路径是文件，绝不能污染扫描目录）
        if std::path::Path::new(&folder).is_dir() && !folders.contains(&folder) {
            folders.push(folder);
            state.set_setting("importedFolders", Value::from(folders));
        }
        out
    })
    .await;
    result.unwrap_or_else(|_e| ImportOutcome {
        added: 0,
        skipped: 0,
        locked: 0,
        snapshot: app.state::<AppState>().snapshot(),
    })
}

/// 扫描导入目录中磁盘上实际存在的音频文件（排除应用数据目录与在线 stream 缓存目录）。
fn collect_disk_audio_files(state: &AppState, folders: &[String]) -> Vec<String> {
    let data_dir_key = path_key(&state.dir.to_string_lossy());
    let stream_dir_key = path_key(&crate::online::stream_dir(&state.dir).to_string_lossy());
    let stream_prefix = format!("{}\\", stream_dir_key.trim_end_matches('\\'));
    let mut files: Vec<String> = Vec::new();
    for folder in folders {
        if !Path::new(folder).is_dir() {
            continue;
        }
        let folder_key = path_key(folder);
        let in_data_dir = folder_key == data_dir_key
            || folder_key.starts_with(&format!("{}\\", data_dir_key.trim_end_matches('\\')));
        if in_data_dir {
            crate::logger::log(&format!(
                "[扫描] 跳过位于应用数据目录内的导入文件夹（避免混入在线缓存）：{folder}"
            ));
            continue;
        }
        for entry in walkdir::WalkDir::new(folder)
            .max_depth(12)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                let k = path_key(&e.path().to_string_lossy());
                !(k == stream_dir_key || k.starts_with(&stream_prefix))
            })
            .filter_map(|e| e.ok())
        {
            if entry.file_type().is_file() {
                let p = entry.path().to_string_lossy().to_string();
                if is_audio_file(&p) {
                    files.push(p);
                }
            }
        }
    }
    files
}

/// 无效索引软标记与自动 relink（纯 state + 已收集的磁盘文件列表，便于单测）：
/// - 原路径文件还在：若此前标过 missing 则清除（文件放回原路径自动复活）；
/// - 原路径文件不在：若文件名在导入目录中**唯一命中**且未被其它曲目占用 → 自动更新 filepath 接回原 id；
///   否则仅打 `missing = true` 保留原 filepath 与歌单顺序（U 盘拔掉、文件改名、临时移走都不丢数据）。
/// 绝不物理删除 `d.songs` 中的本地歌曲；在线歌（`online.is_some()`）不参与本地文件 relink，
/// 其 `missing` 仅表示「本地缓存音频是否暂缺」（未缓存的在线歌置灰提示但保留收藏，点击自动重下）。
pub(crate) fn reconcile_local_missing(
    state: &AppState,
    _folders: &[String],
    disk_files: &[String],
) -> usize {
    let mut by_name_lower: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for fp in disk_files {
        if let Some(name) = Path::new(fp).file_name().map(|s| s.to_string_lossy().to_lowercase()) {
            by_name_lower.entry(name).or_default().push(fp.clone());
        }
    }

    let current = state.read(|d| d.songs.clone());
    // 已被现有正常曲目（本地在盘 + 所有在线歌）占用的路径键，relink 绝不抢别人的路径
    let mut occupied: std::collections::HashSet<String> = current
        .iter()
        .filter(|s| s.online.is_some() || Path::new(&s.filepath).is_file())
        .map(|s| path_key(&s.filepath))
        .collect();
    let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();

    let mut updates: Vec<(String, String, bool, String)> = Vec::new();
    for s in &current {
        if s.online.is_some() {
            // 在线歌不做本地 relink，但 missing 如实反映本地缓存是否存在（无缓存 → 置灰标缺失，点击自动重下）
            let want_missing = s.filepath.is_empty() || !Path::new(&s.filepath).is_file();
            if s.missing != want_missing {
                updates.push((s.id.clone(), s.filepath.clone(), want_missing, s.lrc_path.clone()));
            }
            continue;
        }
        if !s.filepath.is_empty() && Path::new(&s.filepath).is_file() {
            if s.missing {
                updates.push((s.id.clone(), s.filepath.clone(), false, s.lrc_path.clone()));
            }
            continue;
        }
        // 原路径文件不存在 → ① 先尝试唯一同名 relink；② 文件名本身也被改了时按「文件指纹（时长+扩展名+内嵌歌名）」唯一 relink
        let fname = Path::new(&s.filepath)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let mut cands: Vec<&String> = Vec::new();
        if !fname.is_empty() {
            if let Some(list) = by_name_lower.get(&fname) {
                for cand in list {
                    let ck = path_key(cand);
                    if !occupied.contains(&ck) && !claimed.contains(&ck) {
                        cands.push(cand);
                    }
                }
            }
        }
        let mut matched_fp: Option<String> = if cands.len() == 1 {
            Some(cands[0].clone())
        } else {
            None
        };
        if matched_fp.is_none() && s.duration > 0 {
            let old_ext = Path::new(&s.filepath)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let mut fp_cands: Vec<String> = Vec::new();
            for cand in disk_files {
                let ck = path_key(cand);
                if occupied.contains(&ck) || claimed.contains(&ck) {
                    continue;
                }
                let cand_ext = Path::new(cand.as_str())
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if cand_ext != old_ext {
                    continue;
                }
                // 懒读候选容器时长与内嵌歌名（仅在有 missing 且同名找不到时才读，正常曲库零额外 IO）
                if let Some(m) = crate::download::tagging::read_track_meta(cand) {
                    let dur = m.duration_ms.unwrap_or(0);
                    if dur == 0 || s.duration.abs_diff(dur) > 150 {
                        continue;
                    }
                    // 若文件内嵌了歌名，要求去掉空白后与库内歌名一致（避免同专辑两首等长歌混淆）
                    if let Some(t) = m.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                        let norm = |x: &str| x.chars().filter(|c| !c.is_whitespace()).collect::<String>();
                        if norm(t) != norm(&s.title) {
                            continue;
                        }
                    }
                    fp_cands.push(cand.clone());
                }
            }
            if fp_cands.len() == 1 {
                matched_fp = Some(fp_cands[0].clone());
            }
        }

        if let Some(new_fp) = matched_fp {
            claimed.insert(path_key(&new_fp));
            occupied.insert(path_key(&new_fp));
            // 歌词：旧关联歌词若还在原处且刚没被搬走就沿用；否则找新文件同名歌词；再找不到留空
            let lrc = if !s.lrc_path.is_empty() && Path::new(&s.lrc_path).is_file() {
                s.lrc_path.clone()
            } else {
                audio_meta::find_matching_lrc(&new_fp).unwrap_or_default()
            };
            crate::logger::log(&format!(
                "[扫描] 自动重定位本地曲目（保留原 id 与歌单）: {} → {}",
                s.filepath, new_fp
            ));
            updates.push((s.id.clone(), new_fp, false, lrc));
        } else if !s.missing {
            // 无唯一候选：打 missing 软标记保留原位（歌单 id 不动）
            updates.push((s.id.clone(), s.filepath.clone(), true, s.lrc_path.clone()));
        }
    }

    let n = updates.len();
    if n > 0 {
        state.write(|d| {
            for (id, fp, missing, lrc) in &updates {
                if let Some(s) = d.songs.iter_mut().find(|s| &s.id == id) {
                    s.filepath = fp.clone();
                    s.missing = *missing;
                    s.lrc_path = lrc.clone();
                }
            }
        });
    }
    // 清理存量「已被同一目录下在盘新记录取代的旧 missing 幽灵记录」：合并歌单引用到真实记录，消除假重复
    let pruned = prune_superseded_missing(state);
    if pruned > 0 {
        crate::logger::log(&format!("[扫描] 合并清理已被新路径取代的旧缺失索引 {pruned} 条（歌单引用已并入）"));
    }
    n
}

/// 合并清理「改名遗留的旧 missing 幽灵记录」：
/// 当某条 `missing=true` 的本地记录 M（文件已不在旧路径），在同一目录下已存在一条正常在盘的本地记录 N，
/// 且二者时长几乎完全相同（≤200ms，同源文件毫秒级一致），说明 N 就是 M 的文件改名后产生的新索引实体：
/// 此时移除 M 这条幽灵记录，并把歌单里所有指向 M 的引用替换为 N.id（compact 去重），保留 N 的正常数据。
pub(crate) fn prune_superseded_missing(state: &AppState) -> usize {
    let current = state.read(|d| d.songs.clone());
    let normals: Vec<&Song> = current
        .iter()
        .filter(|n| n.online.is_none() && !n.missing && !n.filepath.is_empty() && Path::new(&n.filepath).is_file())
        .collect();
    let mut replace_pairs: Vec<(String, String)> = Vec::new();
    for m in &current {
        if m.online.is_some() || !m.missing || m.duration == 0 {
            continue;
        }
        if !m.filepath.is_empty() && Path::new(&m.filepath).is_file() {
            continue; // 文件其实还在，交给上面的 missing 恢复逻辑处理
        }
        let m_parent = Path::new(&m.filepath).parent().map(|p| path_key(&p.to_string_lossy()));
        let hits: Vec<&&Song> = normals
            .iter()
            .filter(|n| {
                let n_parent = Path::new(&n.filepath).parent().map(|p| path_key(&p.to_string_lossy()));
                m_parent.is_some() && m_parent == n_parent && m.duration.abs_diff(n.duration) <= 200
            })
            .collect();
        if hits.len() == 1 {
            replace_pairs.push((m.id.clone(), hits[0].id.clone()));
        }
    }
    let n_removed = replace_pairs.len();
    if n_removed > 0 {
        state.write(|d| {
            let remove_ids: std::collections::HashSet<&String> = replace_pairs.iter().map(|(a, _)| a).collect();
            d.songs.retain(|s| !remove_ids.contains(&s.id));
            for pl in &mut d.playlists {
                for id in pl.song_ids.iter_mut() {
                    if let Some((_, keep)) = replace_pairs.iter().find(|(old, _)| old == id) {
                        *id = keep.clone();
                    }
                }
            }
            d.compact_playlist_ids();
        });
    }
    n_removed
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlignMetaReport {
    /// 按内嵌歌名改名成功的文件数
    pub renamed_files: usize,
    /// 把文件名写入内嵌歌名成功的文件数
    pub wrote_tags: usize,
    /// 失败/跳过说明（不会覆盖已有同名文件，失败不改索引）
    pub failed: Vec<String>,
    pub snapshot: Snapshot,
}

/// 仅处理 Windows 文件系统**物理上不允许**的字符（`\/:*?"<>|` 与控制字符 → `_`）及末尾点/空格，
/// **绝不过滤任何其它符号**（圆括号/方括号/下划线/横杠/空格等全部原样保留，命名规范归「命名不规范」维度管）。
fn clean_fs_stem_only_illegal(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    mapped.trim_end_matches(['.', ' ']).trim().to_string()
}

/// 体检「歌名与文件名不同」一键对齐：
/// - 内嵌歌名非空且与文件名不同 → 把音频文件改名为 `内嵌歌名.ext`（保留全部合法符号；关联歌词同步跟随改名；冲突不覆盖记失败）；
/// - 内嵌歌名为空 → 把当前文件名（不含扩展名）原样写入文件内嵌 `title`（不动歌手/专辑/封面等其它标签）。
#[tauri::command]
pub async fn align_meta_names(app: AppHandle, ids: Vec<String>) -> Result<AlignMetaReport, String> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let (renamed_files, wrote_tags, failed) = align_meta_names_inner(&state, &ids);
        if renamed_files + wrote_tags > 0 {
            state.save_library_blocking();
        }
        let _ = handle.emit("library-changed", ());
        Ok(AlignMetaReport {
            renamed_files,
            wrote_tags,
            failed,
            snapshot: state.snapshot(),
        })
    })
    .await
    .map_err(|e| format!("对齐歌名与文件名任务异常: {e}"))?
}

pub(crate) fn align_meta_names_inner(
    state: &AppState,
    ids: &[String],
) -> (usize, usize, Vec<String>) {
    let all_songs = state.read(|d| d.songs.clone());
    // 目标集合：ids 非空时仅处理这些 id；为空时处理全库所有符合 metaname 判据的本地在盘曲目
    let mut target_ids: Vec<String> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    if ids.is_empty() {
        for s in &all_songs {
            if s.online.is_some() || s.filepath.is_empty() || !Path::new(&s.filepath).is_file() {
                continue;
            }
            let stem = Path::new(&s.filepath).file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
            let meta = crate::download::tagging::read_track_meta(&s.filepath);
            let tag_title = meta.as_ref().and_then(|m| m.title.as_deref()).unwrap_or("");
            if crate::library_health::metaname_diff_with_title(&stem, tag_title).is_some() {
                target_ids.push(s.id.clone());
            }
        }
    } else {
        for id in ids {
            if seen_ids.insert(id.clone()) {
                target_ids.push(id.clone());
            }
        }
    }

    let mut renamed_files = 0usize;
    let mut wrote_tags = 0usize;
    let mut failed: Vec<String> = Vec::new();

    for sid in target_ids {
        let Some(s) = all_songs.iter().find(|s| s.id == sid).cloned() else { continue };
        if s.online.is_some() || s.filepath.is_empty() || !Path::new(&s.filepath).is_file() {
            continue;
        }
        let fp = s.filepath.clone();
        let stem = Path::new(&fp).file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        if stem.is_empty() {
            continue;
        }
        let meta = crate::download::tagging::read_track_meta(&fp);
        let tag_title = meta.as_ref().and_then(|m| m.title.as_deref()).unwrap_or("");
        let Some((_, target_title)) = crate::library_health::metaname_diff_with_title(&stem, tag_title) else {
            continue; // 已一致，无需处理
        };

        if !target_title.is_empty() {
            // 分支 A：把文件名改为内嵌歌名（保留所有合法符号）
            let clean_stem = clean_fs_stem_only_illegal(&target_title);
            if clean_stem.is_empty() {
                failed.push(format!("「{stem}」：内嵌歌名不含可写入文件名的字符，已跳过"));
                continue;
            }
            let p = Path::new(&fp);
            let Some(parent) = p.parent() else { continue };
            let ext = p.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "mp3".into());
            let new_path_buf = parent.join(format!("{clean_stem}.{ext}"));
            let new_fp = new_path_buf.to_string_lossy().to_string();
            if path_key(&new_fp) != path_key(&fp) && new_path_buf.exists() {
                failed.push(format!("「{stem}」：目标文件名「{clean_stem}.{ext}」已存在，未覆盖跳过"));
                continue;
            }
            // 改名前先确认当前关联歌词（改名后旧路径已不存在，不能靠旧路径反查）
            let cur_lrc = if !s.lrc_path.is_empty() && Path::new(&s.lrc_path).is_file() {
                s.lrc_path.clone()
            } else {
                audio_meta::find_matching_lrc(&fp).unwrap_or_default()
            };
            if let Err(e) = std::fs::rename(&fp, &new_path_buf) {
                crate::logger::log(&format!("[align] 文件改名失败 {fp} → {new_fp}: {e}"));
                failed.push(format!("「{stem}」：文件名修改失败：{e}"));
                continue;
            }
            // 关联歌词同步改为新音频 stem（目标已存在则不覆盖，保留现成目标或原路径）
            let mut new_lrc = cur_lrc.clone();
            if !cur_lrc.is_empty() && Path::new(&cur_lrc).is_file() {
                let lrc_ext = Path::new(&cur_lrc).extension().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "lrc".into());
                let dst_lrc = parent.join(format!("{clean_stem}.{lrc_ext}"));
                let dst_str = dst_lrc.to_string_lossy().to_string();
                if path_key(&dst_str) != path_key(&cur_lrc) && !dst_lrc.exists() {
                    if std::fs::rename(&cur_lrc, &dst_lrc).is_ok() {
                        new_lrc = dst_str;
                    }
                } else if dst_lrc.is_file() {
                    new_lrc = dst_str;
                }
            }
            // 回读文件内嵌标签保持「内嵌标签优先」口径
            let fresh = crate::download::tagging::read_track_meta(&new_fp);
            let (new_title, new_artist) = if let Some(m) = &fresh {
                let (_, t) = audio_meta::resolve_names_with_tags(&clean_stem, m.title.as_deref(), m.artist.as_deref());
                let a = m.artist.as_deref().map(str::trim).filter(|x| !x.is_empty()).unwrap_or(&s.artist).to_string();
                (t, a)
            } else {
                (s.title.clone(), s.artist.clone())
            };
            state.write(|d| {
                if let Some(x) = d.songs.iter_mut().find(|x| x.id == s.id) {
                    x.filepath = new_fp.clone();
                    x.lrc_path = new_lrc;
                    x.title = new_title;
                    x.artist = new_artist;
                    x.missing = false;
                }
            });
            crate::native_playback::on_file_renamed(&fp, &new_fp);
            crate::logger::log(&format!("[align] 文件名已对齐内嵌歌名: {fp} → {new_fp}"));
            renamed_files += 1;
        } else {
            // 分支 B：内嵌歌名为空 → 把音频文件名原样写进元数据 title（只写 title，不动歌手/专辑/封面）
            match crate::download::tagging::write_edit_to_file(&fp, Some(&stem), None, None, None) {
                Ok(()) => {
                    state.write(|d| {
                        if let Some(x) = d.songs.iter_mut().find(|x| x.id == s.id) {
                            x.title = stem.clone();
                        }
                    });
                    wrote_tags += 1;
                }
                Err(e) => {
                    crate::logger::log(&format!("[align] 写歌名标签失败 {fp}: {e}"));
                    failed.push(format!("「{stem}」：写入歌名标签失败：{e}"));
                }
            }
        }
    }

    (renamed_files, wrote_tags, failed)
}

/// 手动重新定位本地歌曲文件（列表右键入口）：更新原 Song 的 filepath 并保留 id / addedAt / 歌单引用。
#[tauri::command]
pub async fn relocate_song(app: AppHandle, song_id: String, new_path: String) -> Result<Snapshot, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let res = relocate_song_inner(&state, &song_id, &new_path);
        if res.is_ok() {
            let _ = app.emit("library-changed", ());
        }
        res
    })
    .await
    .map_err(|e| format!("重新定位任务异常: {e}"))?
}

pub(crate) fn relocate_song_inner(
    state: &AppState,
    song_id: &str,
    new_path: &str,
) -> Result<Snapshot, String> {
    let trimmed = new_path.trim();
    let p = Path::new(trimmed);
    if !p.is_file() || !is_audio_file(&p.to_string_lossy()) {
        return Err("选择的文件不存在或不是支持的音频格式".into());
    }
    let target_key = path_key(trimmed);
    let occupied = state.read(|d| {
        d.songs.iter().any(|s| s.id != song_id && path_key(&s.filepath) == target_key)
    });
    if occupied {
        return Err("该文件已在音乐库中（对应另一条曲目记录）".into());
    }
    let mut fresh = make_song(state, &p.to_string_lossy())
        .ok_or_else(|| "无法读取该音频文件".to_string())?;
    let mut replaced = false;
    state.write(|d| {
        if let Some(s) = d.songs.iter_mut().find(|s| s.id == song_id && s.online.is_none()) {
            fresh.id = s.id.clone();
            fresh.added_at = s.added_at;
            if !s.lrc_path.is_empty() && Path::new(&s.lrc_path).is_file() {
                fresh.lrc_path = s.lrc_path.clone();
            }
            fresh.missing = false;
            *s = fresh;
            replaced = true;
        }
    });
    if !replaced {
        return Err("该歌曲不在曲库中或为在线歌曲，无法重新定位本地文件".into());
    }
    state.save_library_blocking();
    Ok(state.snapshot())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvePlayResult {
    /// `ok`（原路径可播）/ `relocated`（已自动定位到新路径并保原 id）/ `missing`（文件缺失，已打软标记）
    pub status: String,
    pub song: Option<Song>,
    pub snapshot: Snapshot,
}

/// 起播前实时核查本地文件状态（解决「软件开着时外部移动/删除文件，索引还是旧状态」）：
/// 1. 原路径文件在 → `ok`（若之前误标 missing 顺便恢复）；
/// 2. 原路径不在，但在已导入文件夹内找到**唯一同名且未被其它曲目占用**的文件 → 原位 relink 更新 `filepath`（保 id 与歌单），返回 `relocated`；
/// 3. 找不到唯一候选 → 打 `missing=true` 软标记保留索引与歌单引用，返回 `missing`（绝不物理删记录）。
#[tauri::command]
pub async fn resolve_song_for_play(app: AppHandle, song_id: String) -> Result<ResolvePlayResult, String> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let (status, song) = resolve_song_for_play_inner(&state, &song_id)?;
        let snapshot = state.snapshot();
        if status != "ok" {
            let _ = handle.emit("library-changed", ());
        }
        Ok(ResolvePlayResult { status, song, snapshot })
    })
    .await
    .map_err(|e| format!("起播文件核查任务异常: {e}"))?
}

pub(crate) fn resolve_song_for_play_inner(
    state: &AppState,
    song_id: &str,
) -> Result<(String, Option<Song>), String> {
    let cur = state
        .read(|d| d.songs.iter().find(|s| s.id == song_id).cloned())
        .ok_or_else(|| "曲目已不在音乐库中".to_string())?;

    // 在线歌走 onlineAdd 缓存自愈，不做本地 missing 标灰
    if cur.online.is_some() {
        return Ok(("ok".into(), Some(cur)));
    }

    // ① 原路径文件仍在：若带 missing 旧标记则清掉并落盘
    if !cur.filepath.is_empty() && Path::new(&cur.filepath).is_file() {
        if cur.missing {
            state.write(|d| {
                if let Some(s) = d.songs.iter_mut().find(|s| s.id == song_id) {
                    s.missing = false;
                }
            });
            state.save_library_blocking();
        }
        let latest = state.read(|d| d.songs.iter().find(|s| s.id == song_id).cloned());
        return Ok(("ok".into(), latest.or(Some(cur))));
    }

    // ② 原路径不在：扫描已导入文件夹，按文件名找唯一未占用候选做原位 relink
    let folders: Vec<String> = state
        .get_setting("importedFolders")
        .and_then(|v| v.as_array().cloned())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let disk_files = if folders.is_empty() {
        Vec::new()
    } else {
        collect_disk_audio_files(state, &folders)
    };
    let fname = Path::new(&cur.filepath)
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let occupied: std::collections::HashSet<String> = state.read(|d| {
        d.songs
            .iter()
            .filter(|s| s.id != song_id && (s.online.is_some() || Path::new(&s.filepath).is_file()))
            .map(|s| path_key(&s.filepath))
            .collect()
    });
    let cands: Vec<&String> = if fname.is_empty() {
        Vec::new()
    } else {
        disk_files
            .iter()
            .filter(|fp| {
                Path::new(fp)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase() == fname)
                    .unwrap_or(false)
                    && !occupied.contains(&path_key(fp))
            })
            .collect()
    };

    if cands.len() == 1 {
        let new_fp = cands[0].clone();
        let old_fp = cur.filepath.clone();
        let lrc = if !cur.lrc_path.is_empty() && Path::new(&cur.lrc_path).is_file() {
            cur.lrc_path.clone()
        } else {
            audio_meta::find_matching_lrc(&new_fp).unwrap_or_default()
        };
        crate::logger::log(&format!(
            "[起播预检] 自动重定位本地曲目（保留原 id 与歌单）: {old_fp} → {new_fp}"
        ));
        let mut updated = cur.clone();
        state.write(|d| {
            if let Some(s) = d.songs.iter_mut().find(|s| s.id == song_id) {
                s.filepath = new_fp.clone();
                s.lrc_path = lrc.clone();
                s.missing = false;
                updated = s.clone();
            }
        });
        state.save_library_blocking();
        crate::native_playback::on_file_renamed(&old_fp, &new_fp);
        return Ok(("relocated".into(), Some(updated)));
    }

    // ③ 无唯一候选：打 missing 软标记，保留 id 与歌单引用
    if !cur.missing {
        state.write(|d| {
            if let Some(s) = d.songs.iter_mut().find(|s| s.id == song_id) {
                s.missing = true;
            }
        });
        state.save_library_blocking();
    }
    let mut marked = cur;
    marked.missing = true;
    Ok(("missing".into(), Some(marked)))
}

/// 启动时的自动增量扫描：清理已删除的文件 + 补入目录中新增的音频
#[tauri::command]
pub async fn rescan_folders(app: AppHandle) -> ImportOutcome {
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        if BUSY_SCAN.swap(true, Ordering::SeqCst) {
            return ImportOutcome {
                added: 0,
                skipped: 0,
                locked: 0,
                snapshot: state.snapshot(),
            };
        }
        let folders: Vec<String> = state
            .get_setting("importedFolders")
            .and_then(|v| v.as_array().cloned())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let mut changed = false;
        if !folders.is_empty() {
            // 只扫一次磁盘：同时供「缺失软标记/自动 relink」与「补入新增文件」使用
            let disk_files = collect_disk_audio_files(&state, &folders);
            // 🔴 无效索引分层（2026-12-30 拍板）：本地文件暂缺不再物理删索引（不断歌单/成就 id），
            //    而是打 missing 软标记；若能按文件名在导入目录中唯一命中则自动 relink 回原 id。
            //    在线歌（online.is_some()）的索引和歌单引用绝不受本地扫描影响。
            let reconciled = reconcile_local_missing(&state, &folders, &disk_files);
            if reconciled > 0 {
                crate::logger::log(&format!("[扫描] 本地索引软标记/重定位更新 {reconciled} 首"));
            }
            let compacted = state.write(|d| d.compact_playlist_ids());
            changed |= reconciled > 0 || compacted > 0;

            // 2. 补入新增文件（import_paths 内部会把唯一同名 missing 记录原位复用 id，不重复入库）
            if !disk_files.is_empty() {
                let out = import_paths(&state, disk_files);
                changed |= out.added > 0;
            }
        } else {
            let compacted = state.write(|d| d.compact_playlist_ids());
            changed |= compacted > 0;
        }

        if changed {
            state.save_library();
            let _ = handle.emit("library-changed", ());
        }
        BUSY_SCAN.store(false, Ordering::SeqCst);
        ImportOutcome {
            added: 0,
            skipped: 0,
            locked: 0,
            snapshot: state.snapshot(),
        }
    })
    .await;
    result.unwrap_or_else(|_| ImportOutcome {
        added: 0,
        skipped: 0,
        locked: 0,
        snapshot: app.state::<AppState>().snapshot(),
    })
}

/// 补齐缺失时长（迁移过来的旧数据、或解析失败的曲目）
#[tauri::command]
pub async fn probe_durations(app: AppHandle) -> Snapshot {
    let handle = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let targets: Vec<(String, String)> = state.read(|d| {
            d.songs
                .iter()
                .filter(|s| s.duration == 0 && Path::new(&s.filepath).is_file())
                .map(|s| (s.id.clone(), s.filepath.clone()))
                .collect()
        });
        if targets.is_empty() {
            return;
        }
        let mut fixes: Vec<(String, u64)> = Vec::new();
        for (id, path) in targets {
            let ms = audio_meta::read_duration_ms(&path);
            if ms > 0 {
                fixes.push((id, ms));
            }
        }
        if !fixes.is_empty() {
            state.write(|d| {
                for (id, ms) in fixes {
                    if let Some(song) = d.songs.iter_mut().find(|s| s.id == id) {
                        song.duration = ms;
                    }
                }
            });
            state.save_library();
        }
    })
    .await;
    app.state::<AppState>().snapshot()
}

// ---------------------------------------------------------------- 音乐库操作

#[tauri::command]
pub fn remove_songs(state: State<'_, AppState>, ids: Vec<String>) -> Snapshot {
    let set: std::collections::HashSet<String> = ids.into_iter().collect();
    // 在线歌：移出音乐库时把它的缓存文件（音频 + 同名 .lrc）也删掉，不留孤儿文件；
    // 本地歌：只移出索引，磁盘文件不动（原行为）。
    let mut online_files: Vec<String> = Vec::new();
    state.write(|d| {
        for s in d.songs.iter() {
            if set.contains(&s.id) && s.online.is_some() && !s.filepath.is_empty() {
                online_files.push(s.filepath.clone());
            }
        }
        d.songs.retain(|s| !set.contains(&s.id));
        for pl in &mut d.playlists {
            pl.song_ids.retain(|id| !set.contains(id));
        }
    });
    for f in &online_files {
        crate::online::remove_cache_files(f);
    }
    state.save_library();
    state.snapshot()
}

#[tauri::command]
pub fn set_current(state: State<'_, AppState>, id: String) -> Snapshot {
    state.write(|d: &mut LibraryData| {
        if id == LIBRARY_ID || id == ONLINE_ID || d.playlists.iter().any(|p| p.id == id) {
            d.current_id = id;
        }
    });
    state.save_library();
    state.snapshot()
}

#[tauri::command]
pub fn attach_lyric(state: State<'_, AppState>, song_id: String, path: String) -> Snapshot {
    state.write(|d| {
        if let Some(song) = d.songs.iter_mut().find(|s| s.id == song_id) {
            song.lrc_path = path.clone();
        }
    });
    state.save_library();
    state.snapshot()
}

/// 编辑歌曲信息：写回文件内嵌标签 + 索引，并对齐本地文件名（2026-12-30 拍板口径）。
///
/// - `title`：本地歌空串统一回落原歌名（保证文件名、内嵌 title、索引 title 三者非空一致）。
/// - `artist` / `album`：`None` 表示不动该项；`Some("")` 表示**清空**该项标签与索引；
///   `Some(非空)` 写回该值并 trim 后更新索引。
/// - `cover_base64` / `clear_cover`：换封面或清封面（`None`/`None` 表示不动封面）。
/// - `lyric_path`：`Some(非空路径)` 更换关联歌词文件；本地歌勾选 `sync_lyric_name` 时：
///   同目录歌词跟随改名，**不同目录的外部歌词复制副本到音频目录**（不搬走用户原文件、跨盘安全）。
///
/// 严格写标签语义（2026-12-25 用户拍板）：
/// - 修改 `title` / `artist` / `album` / 封面时必须先把内嵌标签写进文件，**成功后才更新索引**；
///   写标签失败或文件不存在时返回 `Err(String)`，索引保持不变，前端弹错误提示且不假报「已保存」。
/// - 只换关联歌词文件（`lyric_path`）不涉及内嵌标签（歌词是外部 `.lrc` 文件关联），
///   跳过标签重写，只更新 `lrc_path`。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // Tauri IPC 参数列表对应前端字段
pub fn update_song_meta(
    state: State<'_, AppState>,
    song_id: String,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    cover_base64: Option<String>,
    clear_cover: Option<bool>,
    lyric_path: Option<String>,
    sync_lyric_name: Option<bool>,
) -> Result<Snapshot, String> {
    update_song_meta_inner(
        &state,
        song_id,
        title,
        artist,
        album,
        cover_base64,
        clear_cover,
        lyric_path,
        sync_lyric_name,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn update_song_meta_inner(
    state: &AppState,
    song_id: String,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    cover_base64: Option<String>,
    clear_cover: Option<bool>,
    lyric_path: Option<String>,
    sync_lyric_name: Option<bool>,
) -> Result<Snapshot, String> {
    // 🔴 一致性铁律（2026-12-30 用户拍板）：
    //   索引必须与本地音频文件 100% 对得上。绝不允许「只改索引不改文件名」或「文件名改了索引没改」。
    //   顺序：全部预检（重名/非法名先拦截）→ 先真实重命名磁盘音频 → 写内嵌标签 → 重命名关联歌词
    //   → 全部磁盘操作成功后才改索引；任何一步失败立即回滚已改的文件名，返回 Err 提醒，索引不动。
    //   在线歌（online.is_some()）的 filepath 指向受管理的 stream 缓存，不重命名缓存文件，只改标签与索引。
    let (filepath, old_lrc_path, old_title, old_artist, is_online) = state.read(|d| {
        d.songs
            .iter()
            .find(|s| s.id == song_id)
            .map(|s| {
                (
                    s.filepath.clone(),
                    s.lrc_path.clone(),
                    s.title.clone(),
                    s.artist.clone(),
                    s.online.is_some(),
                )
            })
            .unwrap_or_default()
    });
    if filepath.is_empty() {
        crate::logger::log(&format!("[edit] 拒绝保存：歌曲不在曲库中 {song_id}"));
        return Err("该歌曲不在曲库中或已被移除，本次修改未保存".into());
    }

    let is_local = !is_online;
    let title_trim = title.as_deref().map(str::trim);
    let artist_trim = artist.as_deref().map(str::trim);
    let album_trim = album.as_deref().map(str::trim);
    // 歌名为空时统一回落原歌名：保证磁盘文件名、内嵌 title 标签、索引 title 三者永远一致，绝不出现一方为空
    let eff_title_str: String = title_trim
        .filter(|t| !t.is_empty())
        .unwrap_or(old_title.trim())
        .to_string();

    // ---- 1) 计算目标路径并做全部磁盘预检（此阶段不写任何文件、不改索引）----
    // 🔴 2026-12-30 用户拍板（全量对齐口径）：
    //    歌名就是本地音频文件的名称（`歌名.mp3` / `歌名.flac`，不带歌手后缀）。
    //    只要本次保存（任意字段改动）触发了本地歌保存，就看**磁盘上的当前文件名**是否已经是
    //    `{弹窗歌名}.{扩展名}` —— 不一致就重命名对齐，不再用「歌名与旧索引值相比变没变」判断
    //    （否则磁盘还叫 `歌名 - 歌手.mp3`、索引歌名已是 `歌名` 时，永远改不回来）。
    let mut new_audio_path: Option<std::path::PathBuf> = None;
    if is_local {
        let eff_title = eff_title_str.as_str();
        let t_clean = crate::download::tasks::sanitize_filename(eff_title);
        if eff_title.is_empty() || t_clean.trim_matches('_').trim().is_empty() {
            crate::logger::log(&format!("[edit] 拒绝重命名：歌名无法生成有效文件名 {song_id} title={eff_title}"));
            return Err("歌名为空或全是不适合用作文件名的符号，无法重命名本地文件，本次修改未保存".into());
        }
        let stem = t_clean;
        let old_p = std::path::PathBuf::from(&filepath);
        let ext = old_p
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_else(|| "mp3".into());
        let new_name = format!("{stem}.{ext}");
        crate::rename::validate_target_name(&new_name, &old_p)
            .map_err(|e| format!("无法按新歌名重命名本地文件（{e}），本次修改未保存"))?;
        let cand = old_p.with_file_name(&new_name);
        let cand_str = cand.to_string_lossy().to_string();
        if cand_str != filepath {
            let case_only = cfg!(windows) && cand_str.eq_ignore_ascii_case(&filepath);
            if cand.exists() && !case_only {
                crate::logger::log(&format!(
                    "[edit] 重命名预检冲突（目标音频已存在，索引未动）: {}",
                    cand.display()
                ));
                return Err(format!(
                    "同名音频文件已存在，为避免覆盖本次未做任何修改：{new_name}"
                ));
            }
            new_audio_path = Some(cand);
        }
    }

    let final_audio_buf = new_audio_path
        .clone()
        .unwrap_or_else(|| std::path::PathBuf::from(&filepath));
    let final_audio_str = final_audio_buf.to_string_lossy().to_string();
    let final_stem = final_audio_buf
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    // 关联歌词同步改名预检：勾选复选框 + 本地歌 → 歌词与音频同目录、同 stem（保证 find_matching_lrc 必中）
    let sync_lrc = sync_lyric_name.unwrap_or(true);
    let mut lrc_move: Option<(std::path::PathBuf, std::path::PathBuf)> = None;
    if is_local && sync_lrc {
        let custom_lrc = lyric_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let src_lrc: Option<std::path::PathBuf> = custom_lrc
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| {
                let p = std::path::PathBuf::from(&old_lrc_path);
                if !old_lrc_path.trim().is_empty() && p.is_file() {
                    Some(p)
                } else {
                    None
                }
            })
            .or_else(|| {
                crate::audio_meta::find_matching_lrc(&filepath)
                    .map(std::path::PathBuf::from)
                    .filter(|p| p.is_file())
            });
        if let Some(src) = src_lrc {
            // 归一化歌词目标扩展名：srt 保留 .srt，lrc/txt 统一为 .lrc
            //（txt 纯文本歌词改名为 .lrc 后可被 find_matching_lrc 自动识别）
            let ext = match src
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default()
                .as_str()
            {
                "srt" => "srt".to_string(),
                _ => "lrc".to_string(),
            };
            let parent = final_audio_buf
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            let dst = parent.join(format!("{final_stem}.{ext}"));
            let src_s = src.to_string_lossy().to_string();
            let dst_s = dst.to_string_lossy().to_string();
            if src_s != dst_s {
                let case_only = cfg!(windows) && src_s.eq_ignore_ascii_case(&dst_s);
                if dst.exists() && !case_only {
                    crate::logger::log(&format!(
                        "[edit] 歌词改名预检冲突（目标歌词已存在，索引未动）: {}",
                        dst.display()
                    ));
                    return Err(format!(
                        "目标歌词文件已存在，为避免覆盖歌词本次未做任何修改：{}",
                        dst.file_name().unwrap_or_default().to_string_lossy()
                    ));
                }
                lrc_move = Some((src, dst));
            }
        }
    }

    let cover_arg: Option<Option<String>> = if clear_cover.unwrap_or(false) {
        Some(None)
    } else {
        cover_base64.as_ref().map(|b64| Some(b64.clone()))
    };
    let need_tag_write =
        title.is_some() || artist.is_some() || album.is_some() || cover_arg.is_some();

    // 事前完整留存旧内嵌标签（含专辑与封面 base64），任何中途失败均可完整还原文件标签
    let prev_tag = crate::download::tagging::read_track_meta(&filepath);
    let prev_album_arg: Option<String> = prev_tag
        .as_ref()
        .map(|m| m.album.clone().unwrap_or_default());
    let prev_cover_arg: Option<Option<String>> = prev_tag
        .as_ref()
        .map(|m| m.cover.as_ref().map(|c| c.data_base64.clone()));

    // 恢复辅助：任何中途失败时把文件系统尽量还原到进入前的状态（索引从头到尾没动）
    let rollback_audio = |renamed: bool, _tag_written: bool| {
        if renamed {
            if let Err(re) = std::fs::rename(&final_audio_buf, std::path::PathBuf::from(&filepath)) {
                crate::logger::log(&format!(
                    "[edit] 严重：失败回滚时音频文件名未能还原 {} → {} : {re}",
                    final_audio_buf.display(),
                    filepath
                ));
            } else {
                crate::logger::log(&format!("[edit] 已回滚音频文件名至原名: {filepath}"));
            }
        }
        // 只要进入前成功读到过旧标签，就把完整旧 title/artist/album/封面写回目标文件：
        // 同时覆盖「写标签中途部分失败」与「标签成功但歌词改名失败」两条路径，保证文件标签 == 索引。
        if prev_tag.is_some() {
            let target = if Path::new(&filepath).is_file() {
                filepath.as_str()
            } else {
                final_audio_str.as_str()
            };
            if let Err(re) = crate::download::enrich::write_meta_to_file(
                target,
                Some(old_title.as_str()),
                Some(old_artist.as_str()),
                prev_album_arg.as_deref(),
                prev_cover_arg.clone(),
            ) {
                crate::logger::log(&format!("[edit] 回滚恢复旧标签失败（文件需人工检查）: {re}"));
            }
        }
    };

    // ---- 2) 先真实重命名本地音频文件（失败 → 直接报错返回，标签/歌词/索引全未动）----
    let mut audio_renamed = false;
    if let Some(dst) = &new_audio_path {
        if filepath.is_empty() || !Path::new(&filepath).is_file() {
            crate::logger::log(&format!("[edit] 拒绝重命名：源文件不存在 {song_id} {filepath}"));
            return Err("本地音频文件不存在或已被移动，未重命名文件，索引保持不变".into());
        }
        if let Err(e) = std::fs::rename(&filepath, dst) {
            crate::logger::log(&format!("[edit] 重命名本地音频失败（未改标签/歌词/索引）{song_id}: {e}"));
            return Err(format!(
                "本地音乐文件重命名失败，已取消本次修改（索引未改动）：{e}"
            ));
        }
        audio_renamed = true;
        crate::logger::log(&format!(
            "[edit] 本地音频文件已重命名: {} → {}",
            filepath,
            dst.to_string_lossy()
        ));
    } else if need_tag_write && (filepath.is_empty() || !Path::new(&filepath).is_file()) {
        crate::logger::log(&format!("[edit] 拒绝保存：文件不存在或已移动 {song_id} {filepath}"));
        return Err("音频文件不存在或已被移动，内嵌标签未写入，索引保持不变".into());
    }

    // ---- 3) 在新路径写内嵌标签（失败 → 回滚文件名，索引不动）----
    //    全量重写口径：弹窗保存总是传当前歌名（本地歌用 eff_title_str 兜底防空），
    //    让标签 title、文件名、索引 title 严格一致。
    if need_tag_write {
        let write_path = if audio_renamed { &final_audio_str } else { &filepath };
        let tag_title_arg: Option<&str> = if is_local {
            Some(eff_title_str.as_str())
        } else {
            title_trim
        };
        if let Err(e) = crate::download::enrich::write_meta_to_file(
            write_path,
            tag_title_arg,
            artist_trim,
            album_trim,
            cover_arg,
        ) {
            rollback_audio(audio_renamed, false);
            crate::logger::log(&format!(
                "[edit] 写标签失败（已回滚文件名，索引未改动）{song_id}: {e}"
            ));
            return Err(format!(
                "写入歌曲内嵌标签失败，已还原文件名，本次修改未保存（索引未改动）：{e}"
            ));
        }
    }

    // ---- 4) 同步关联歌词文件（同目录改名跟随；跨目录复制副本不搬走用户原文件）----
    let mut final_lrc_override: Option<String> = None;
    if let Some((src, dst)) = &lrc_move {
        let same_dir = src.parent().map(|p| path_key(&p.to_string_lossy()))
            == dst.parent().map(|p| path_key(&p.to_string_lossy()));
        let op_res: std::io::Result<()> = if same_dir {
            std::fs::rename(src, dst)
        } else {
            // 外部歌词（不同目录 / 跨盘）复制到音频目录，原文件保留；跨盘 rename 必失败的坑在此根除
            std::fs::copy(src, dst).map(|_| ())
        };
        if let Err(e) = op_res {
            // 清理可能残留的半个目标副本（只删本次目标 dst，绝不碰源文件 src）
            if dst.exists() {
                let _ = std::fs::remove_file(dst);
            }
            rollback_audio(audio_renamed, need_tag_write);
            crate::logger::log(&format!(
                "[edit] 关联歌词同步失败（已回滚，索引未改动）{song_id}: {e}"
            ));
            return Err(format!(
                "关联歌词文件同步失败，已还原本次文件改动（索引未改动）：{e}"
            ));
        }
        final_lrc_override = Some(dst.to_string_lossy().to_string());
        crate::logger::log(&format!(
            "[edit] 关联歌词已同步（{}）: {} → {}",
            if same_dir { "改名" } else { "复制" },
            src.display(),
            dst.display()
        ));
    }

    // ---- 5) 磁盘文件、标签、歌词名全部落盘成功 → 才更新索引并持久化 ----
    // title/artist/album 统一按 trim 后的值写索引，与 write_edit_to_file 写入标签的值完全一致。
    state.write(|d| {
        if let Some(song) = d.songs.iter_mut().find(|s| s.id == song_id) {
            if title.is_some() || audio_renamed {
                song.title = eff_title_str.clone();
            }
            if let Some(a) = artist_trim {
                song.artist = a.to_string();
            }
            if let Some(al) = album_trim {
                song.album = al.to_string();
            }
            if audio_renamed {
                song.filepath = final_audio_str.clone();
            }
            if let Some(np) = &final_lrc_override {
                song.lrc_path = np.clone();
            } else if let Some(lp) = lyric_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                song.lrc_path = lp.to_string();
            }
        }
    });
    state.save_library();
    // 若改名的正是引擎当前装载的文件：同步后端 LAST_PATH，保证看门狗重建/切输出设备/在播删除判断
    // 都使用新路径（解码器句柄继续指向同一文件，不中断当前播放）。
    if audio_renamed {
        crate::native_playback::on_file_renamed(&filepath, &final_audio_str);
    }
    Ok(state.snapshot())
}

#[cfg(test)]
mod song_meta_edit_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// 在系统临时目录搭一套完全隔离的真实磁盘环境（真实 mp3 副本 + 同名 .lrc + 独立 AppState）。
    /// 绝不触碰用户的正式曲库与数据目录。
    fn setup_env(tag: &str) -> (PathBuf, AppState, String, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "aurora-meta-test-{}-{}-{}",
            std::process::id(),
            crate::state::now_ts(),
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let src_mp3 = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../public/boot/boot-theme-1.mp3");
        let audio = dir.join("旧曲名 - 测试歌手.mp3");
        std::fs::copy(&src_mp3, &audio).expect("copy sample mp3");
        let src_size = std::fs::metadata(&src_mp3).unwrap().len();

        let lrc = dir.join("旧曲名 - 测试歌手.lrc");
        std::fs::write(&lrc, "[00:01.00]第一句测试歌词\n[00:05.00]第二句测试歌词\n").unwrap();

        let state = AppState::load(dir.clone());
        let song = Song {
            id: "test-song-1".into(),
            filepath: audio.to_string_lossy().to_string(),
            title: "旧曲名".into(),
            artist: "测试歌手".into(),
            album: String::new(),
            duration: 0,
            lrc_path: lrc.to_string_lossy().to_string(),
            added_at: crate::state::now_ts(),
            online: None,
            missing: false,
        };
        state.write(|d| d.songs.push(song));
        state.save_library();
        AppState::flush_saves();
        let _ = src_size;
        (dir, state, "test-song-1".to_string(), audio, lrc)
    }

    fn read_disk_lib_song(dir: &Path, id: &str) -> Song {
        AppState::flush_saves();
        let raw = std::fs::read_to_string(dir.join("library.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let songs = v.get("songs").and_then(|s| s.as_array()).unwrap();
        let item = songs
            .iter()
            .find(|s| s.get("id").and_then(|i| i.as_str()) == Some(id))
            .expect("song in persisted library.json");
        serde_json::from_value(item.clone()).unwrap()
    }

    fn cleanup(dir: &Path) {
        AppState::flush_saves();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rename_success_syncs_audio_tag_lyric_and_index() {
        let (dir, state, id, old_audio, old_lrc) = setup_env("ok");
        let orig_dur = crate::audio_meta::read_duration_ms(&old_audio.to_string_lossy());
        assert!(orig_dur > 0, "样本 mp3 时长应可读取");

        let snap = update_song_meta_inner(
            &state,
            id.clone(),
            Some("新歌名A".into()),
            None,
            None,
            None,
            None,
            None,
            Some(true),
        )
        .expect("rename should succeed");

        let expect_audio = dir.join("新歌名A.mp3");
        let expect_lrc = dir.join("新歌名A.lrc");

        // 1. 磁盘音频真实改名且音频流完整可读（写入新标签头后字节数会增加，改校验时长不变）
        assert!(!old_audio.exists(), "旧音频文件应已不存在");
        assert!(expect_audio.is_file(), "新音频文件应真实存在");
        let new_dur = crate::audio_meta::read_duration_ms(&expect_audio.to_string_lossy());
        assert_eq!(new_dur, orig_dur, "重命名与写标签后音频时长应完全一致");

        // 2. 关联歌词真实改名为同 stem
        assert!(!old_lrc.exists(), "旧歌词文件应已改名");
        assert!(expect_lrc.is_file(), "新歌词文件应真实存在");

        // 3. 内嵌标签与索引、磁盘 100% 一致
        let meta = crate::download::tagging::read_track_meta(&expect_audio.to_string_lossy()).unwrap();
        assert_eq!(meta.title.as_deref(), Some("新歌名A"));

        let mem_song = snap.songs.iter().find(|s| s.id == id).unwrap();
        assert_eq!(mem_song.title, "新歌名A");
        assert_eq!(PathBuf::from(&mem_song.filepath), expect_audio);
        assert_eq!(PathBuf::from(&mem_song.lrc_path), expect_lrc);

        // 4. 重启落盘的 library.json 也是新路径
        let disk_song = read_disk_lib_song(&dir, &id);
        assert_eq!(PathBuf::from(&disk_song.filepath), expect_audio);
        assert_eq!(disk_song.title, "新歌名A");

        cleanup(&dir);
    }

    #[test]
    fn audio_name_conflict_aborts_without_touching_index_or_files() {
        let (dir, state, id, old_audio, old_lrc) = setup_env("conflict");
        // 预放一个同名冲突目标（内容不同，用于验证未被覆盖）
        let conflict_target = dir.join("已被占用.mp3");
        std::fs::write(&conflict_target, b"DO NOT OVERWRITE").unwrap();

        let res = update_song_meta_inner(
            &state,
            id.clone(),
            Some("已被占用".into()),
            None,
            None,
            None,
            None,
            None,
            Some(true),
        );
        assert!(res.is_err(), "目标音频已存在时必须返回 Err 提醒");

        // 原音频、原歌词、冲突占位文件全部原样保留
        assert!(old_audio.is_file(), "原音频文件名未变");
        assert!(old_lrc.is_file(), "原歌词文件名未变");
        assert_eq!(
            std::fs::read(&conflict_target).unwrap(),
            b"DO NOT OVERWRITE",
            "冲突目标文件绝不能被覆盖"
        );

        // 内存索引与落盘索引完全未改
        let (title, fp) = state.read(|d| {
            let s = d.songs.iter().find(|s| s.id == id).unwrap();
            (s.title.clone(), s.filepath.clone())
        });
        assert_eq!(title, "旧曲名");
        assert_eq!(PathBuf::from(&fp), old_audio);
        let disk_song = read_disk_lib_song(&dir, &id);
        assert_eq!(disk_song.title, "旧曲名");
        assert_eq!(PathBuf::from(&disk_song.filepath), old_audio);

        cleanup(&dir);
    }

    #[test]
    fn lyric_sync_checkbox_off_renames_only_audio() {
        let (dir, state, id, old_audio, old_lrc) = setup_env("nolrc");
        let snap = update_song_meta_inner(
            &state,
            id.clone(),
            Some("只改音频名".into()),
            None,
            None,
            None,
            None,
            None,
            Some(false),
        )
        .expect("rename audio without lyric sync");

        let expect_audio = dir.join("只改音频名.mp3");
        assert!(expect_audio.is_file());
        assert!(!old_audio.exists());
        // 复选框未勾选：歌词文件保持原名，索引 lrc_path 也仍指向它
        assert!(old_lrc.is_file(), "取消勾选时歌词文件不应被改名");
        let s = snap.songs.iter().find(|s| s.id == id).unwrap();
        assert_eq!(PathBuf::from(&s.filepath), expect_audio);
        assert_eq!(PathBuf::from(&s.lrc_path), old_lrc);
        assert!(Path::new(&s.lrc_path).is_file());

        cleanup(&dir);
    }

    #[test]
    fn lyric_name_conflict_rolls_back_nothing_touched() {
        let (dir, state, id, old_audio, old_lrc) = setup_env("lrcconflict");
        // 音频目标不存在冲突，但歌词目标已存在 → 必须在预检阶段整体拦截
        let conflict_lrc = dir.join("歌词名冲突.lrc");
        std::fs::write(&conflict_lrc, "OTHER LRC").unwrap();

        let res = update_song_meta_inner(
            &state,
            id.clone(),
            Some("歌词名冲突".into()),
            None,
            None,
            None,
            None,
            None,
            Some(true),
        );
        assert!(res.is_err(), "歌词目标冲突必须整体报错");

        assert!(old_audio.is_file(), "音频文件名必须保持原样（预检阶段即拦截）");
        assert!(old_lrc.is_file(), "原歌词文件保持原样");
        assert_eq!(std::fs::read_to_string(&conflict_lrc).unwrap(), "OTHER LRC");
        assert!(!dir.join("歌词名冲突.mp3").exists());

        let (title, fp) = state.read(|d| {
            let s = d.songs.iter().find(|s| s.id == id).unwrap();
            (s.title.clone(), s.filepath.clone())
        });
        assert_eq!(title, "旧曲名");
        assert_eq!(PathBuf::from(&fp), old_audio);

        cleanup(&dir);
    }

    #[test]
    fn busy_file_rename_failure_keeps_index_tag_and_filename_identical() {
        let (dir, state, id, old_audio, _old_lrc) = setup_env("busy");
        let expect_audio = dir.join("占用改名.mp3");

        // 显式用「共享读/写、但不共享删除/重命名」（FILE_SHARE_READ | FILE_SHARE_WRITE，不含 0x4）
        // 的句柄占用文件（现代 Rust File::open 默认含 0x4，必须显式去掉才能真正挡住 Windows rename）
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let before_tag_title = crate::download::tagging::read_track_meta(&old_audio.to_string_lossy())
                .and_then(|m| m.title);
            let _held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1 | 0x2)
                .open(&old_audio)
                .unwrap();
            let res = update_song_meta_inner(
                &state,
                id.clone(),
                Some("占用改名".into()),
                None,
                None,
                None,
                None,
                None,
                Some(true),
            );
            assert!(res.is_err(), "文件被无删除共享的句柄占用时 rename 必失败并返回 Err");

            // 失败时：磁盘文件名没变、内嵌标签没变、索引也完全没变（100% 对得上）
            assert!(old_audio.is_file(), "占用失败时原音频文件仍在原名");
            assert!(!expect_audio.exists(), "占用失败时不应产生新文件名");
            let tag_meta =
                crate::download::tagging::read_track_meta(&old_audio.to_string_lossy()).unwrap();
            assert_eq!(
                tag_meta.title, before_tag_title,
                "先改名失败即返回，内嵌标签绝不被提前改写（保持调用前原值）"
            );
            let (title, fp) = state.read(|d| {
                let s = d.songs.iter().find(|s| s.id == id).unwrap();
                (s.title.clone(), s.filepath.clone())
            });
            assert_eq!(title, "旧曲名");
            assert_eq!(PathBuf::from(&fp), old_audio);
        }

        // 句柄释放后：正常改名一次成功
        let snap = update_song_meta_inner(
            &state,
            id.clone(),
            Some("占用改名".into()),
            None,
            None,
            None,
            None,
            None,
            Some(true),
        )
        .expect("after handle released, rename should succeed");
        assert!(expect_audio.is_file());
        let s = snap.songs.iter().find(|s| s.id == id).unwrap();
        assert_eq!(PathBuf::from(&s.filepath), expect_audio);

        cleanup(&dir);
    }

    #[test]
    fn artist_only_edit_still_aligns_filename_lyric_and_writes_all_fields() {
        // 用户 01:19 场景：磁盘文件叫 `旧曲名 - 测试歌手.mp3`、索引歌名已是「旧曲名」，
        // 用户只改了歌手点保存 → 也要按弹窗内容把文件名改成 `旧曲名.mp3`、歌词改为 `旧曲名.lrc`，
        // 标签 title/artist/album 全部按弹窗当前值重写。
        let (dir, state, id, old_audio, old_lrc) = setup_env("artistalign");
        let snap = update_song_meta_inner(
            &state,
            id.clone(),
            Some("旧曲名".into()), // 前端全量传弹窗当前歌名（与旧索引歌名相同）
            Some("新歌手乙".into()),
            Some("新专辑丙".into()),
            None,
            None,
            None,
            Some(true),
        )
        .expect("save with unchanged title must still align disk filename");

        let expect_audio = dir.join("旧曲名.mp3");
        let expect_lrc = dir.join("旧曲名.lrc");
        assert!(!old_audio.exists(), "磁盘文件名不是 歌名.mp3 时必须重命名对齐");
        assert!(expect_audio.is_file());
        assert!(!old_lrc.exists(), "勾选歌词同步时旧格式歌词名必须改名");
        assert!(expect_lrc.is_file());

        let meta = crate::download::tagging::read_track_meta(&expect_audio.to_string_lossy()).unwrap();
        assert_eq!(meta.title.as_deref(), Some("旧曲名"), "歌名按弹窗当前值写进内嵌标签");
        assert_eq!(meta.artist.as_deref(), Some("新歌手乙"), "歌手按弹窗当前值写进内嵌标签");
        assert_eq!(meta.album.as_deref(), Some("新专辑丙"), "专辑按弹窗当前值写进内嵌标签");

        let s = snap.songs.iter().find(|s| s.id == id).unwrap();
        assert_eq!(s.title, "旧曲名");
        assert_eq!(s.artist, "新歌手乙");
        assert_eq!(s.album, "新专辑丙");
        assert_eq!(PathBuf::from(&s.filepath), expect_audio);
        assert_eq!(PathBuf::from(&s.lrc_path), expect_lrc);

        // 验证曲库识别口径：文件名带 -五年 但标签无歌手时，歌手返回空而不猜「五年」
        let (a, t) = crate::audio_meta::resolve_names_with_tags("某首歌-五年", None, None);
        assert_eq!(a, "", "标签无歌手时不从文件名 - 后面猜歌手");
        assert_eq!(t, "某首歌-五年", "无标签歌名时用完整文件名 stem 不砍 - 后内容");

        cleanup(&dir);
    }

    #[test]
    fn already_aligned_save_is_idempotent() {
        let (dir, state, id, _old_audio, _old_lrc) = setup_env("idempotent");
        // 第一次保存对齐为 `标准歌名.mp3` + `标准歌名.lrc`
        update_song_meta_inner(
            &state,
            id.clone(),
            Some("标准歌名".into()),
            Some("歌手甲".into()),
            None,
            None,
            None,
            None,
            Some(true),
        )
        .unwrap();
        let target_audio = dir.join("标准歌名.mp3");
        let target_lrc = dir.join("标准歌名.lrc");
        assert!(target_audio.is_file() && target_lrc.is_file());

        // 第二次原值再保存一次：不应报错（即使目标文件名已存在，因为是它自己），也不产生改名
        let snap = update_song_meta_inner(
            &state,
            id.clone(),
            Some("标准歌名".into()),
            Some("歌手甲".into()),
            None,
            None,
            None,
            None,
            Some(true),
        )
        .expect("saving identical values when already aligned must be a no-op");
        assert!(target_audio.is_file() && target_lrc.is_file());
        let s = snap.songs.iter().find(|s| s.id == id).unwrap();
        assert_eq!(PathBuf::from(&s.filepath), target_audio);

        cleanup(&dir);
    }
}

// ---------------------------------------------------------------- 歌单

#[tauri::command]
pub fn create_playlist(state: State<'_, AppState>, name: String) -> Snapshot {
    let name = if name.trim().is_empty() {
        "新歌单".to_string()
    } else {
        name.trim().to_string()
    };
    let id = new_id();
    state.write(|d| {
        d.playlists.push(crate::state::Playlist {
            id: id.clone(),
            name,
            song_ids: Vec::new(),
        });
        d.current_id = id;
    });
    state.save_library();
    state.snapshot()
}

#[tauri::command]
pub fn rename_playlist(state: State<'_, AppState>, id: String, name: String) -> Snapshot {
    state.write(|d| {
        if let Some(pl) = d.playlists.iter_mut().find(|p| p.id == id) {
            pl.name = name.trim().to_string();
        }
    });
    state.save_library();
    state.snapshot()
}

#[tauri::command]
pub fn delete_playlist(state: State<'_, AppState>, id: String) -> Snapshot {
    state.write(|d| {
        d.playlists.retain(|p| p.id != id);
        if d.current_id == id {
            d.current_id = LIBRARY_ID.to_string();
        }
    });
    state.save_library();
    state.snapshot()
}

#[tauri::command]
pub fn add_to_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    song_ids: Vec<String>,
) -> Snapshot {
    state.write(|d| {
        if let Some(pl) = d.playlists.iter_mut().find(|p| p.id == playlist_id) {
            for sid in song_ids {
                if !pl.song_ids.contains(&sid) && d.songs.iter().any(|s| s.id == sid) {
                    pl.song_ids.push(sid);
                }
            }
        }
    });
    state.save_library();
    state.snapshot()
}

#[tauri::command]
pub fn remove_from_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    song_id: String,
) -> Snapshot {
    state.write(|d| {
        if let Some(pl) = d.playlists.iter_mut().find(|p| p.id == playlist_id) {
            pl.song_ids.retain(|id| id != &song_id);
        }
    });
    state.save_library();
    state.snapshot()
}

/// 重排列表顺序（拖拽排序落盘）。
///
/// `dir_id` = `LIBRARY_ID`（"__library__"）→ 重排 `songs`（全部音乐）；
/// 否则重排对应歌单的 `song_ids`。
///
/// `song_ids` 是**可见前 N 首**的新顺序（列表 UI 只显示前 400 首）。
///
/// 🔴 安全校验（防前端传错丢歌）：
/// 1. 只认原数组里存在的 id（凭空多出来的忽略）
/// 2. 去重（同一首不能出现两次）
/// 3. **没被提到的 id 按原相对位置补回尾部** —— 传的只是前 N 首，
///    后面 400+ 首不能丢，也不能被挪到前面。
/// 4. 只有当「传回来的集合是原集合的子集」才执行，
///    否则说明前端数据有问题，直接返回原样（宁可不排也不丢歌）。
#[tauri::command]
pub fn reorder_songs(
    state: State<'_, AppState>,
    dir_id: String,
    song_ids: Vec<String>,
) -> Snapshot {
    // 虚拟「在线音乐」是 song.online 实时过滤视图：只重排在线歌在 d.songs 中的
    // 相对顺序并按原槽位回填，本地歌位置完全不动，也不新增任何持久化字段。
    if dir_id == ONLINE_ID {
        let new_ids = state.read(|d| reorder_online_ids(&d.songs, &song_ids));
        if let Some(new_ids) = new_ids {
            state.write(|d| {
                let mut by_id: std::collections::HashMap<String, crate::state::Song> = d
                    .songs
                    .drain(..)
                    .map(|s| (s.id.clone(), s))
                    .collect();
                d.songs = new_ids
                    .into_iter()
                    .filter_map(|id| by_id.remove(&id))
                    .collect();
                d.songs.extend(by_id.into_values());
            });
            state.save_library();
        }
        return state.snapshot();
    }
    const LIBRARY: &str = "__library__";
    state.write(|d| {
        // 目标数组：全部音乐 → songs；否则歌单的 song_ids
        // 先拿到「原顺序」用于补漏（只读，后面 drop 再拿 mut）
        let old: Vec<String> = if dir_id == LIBRARY || dir_id.is_empty() {
            d.songs.iter().map(|s| s.id.clone()).collect()
        } else {
            match d.playlists.iter().find(|p| p.id == dir_id) {
                Some(pl) => pl.song_ids.clone(),
                None => return,
            }
        };
        let Some(new_order) = rearrange_ids(&old, &song_ids) else {
            return; // 空 / 全无效 → 不动原顺序
        };

        if dir_id == LIBRARY || dir_id.is_empty() {
            // 重排 songs：按 id 建索引，再按 new_order 顺序取出
            let mut by_id: std::collections::HashMap<String, crate::state::Song> = d
                .songs
                .drain(..)
                .map(|s| (s.id.clone(), s))
                .collect();
            for id in &new_order {
                if let Some(song) = by_id.remove(id) {
                    d.songs.push(song);
                }
            }
            // 兜底：by_id 里万一还有残留（不该有）也按原样附回
            d.songs.extend(by_id.into_values());
        } else if let Some(pl) = d.playlists.iter_mut().find(|p| p.id == dir_id) {
            pl.song_ids = new_order;
        }
    });
    state.save_library();
    state.snapshot()
}

/// 重排 id 列表的纯算法（`reorder_songs` 的核心，单独拆出来方便测试）。
///
/// 输入 `old`（当前顺序）与 `wanted`（前端传回的前 N 首新顺序，可能只含可见部分），
/// 返回一个**长度与 `old` 完全相同**的新顺序：
/// - 合法的 `wanted` 项按传入顺序排在前面（去重）
/// - `old` 里没被提到的项**按原相对顺序补在尾部**（→ 可见前 N 首里没动的、
///   以及 400 首之外被截断的部分，都留在原位）
/// - 若 `old` 为空，或 `wanted` 里没有一个是 `old` 的成员（脏数据/传错），
///   返回 `None` —— 调用方据此**放弃重排**，绝不丢歌。
fn rearrange_ids(old: &[String], wanted: &[String]) -> Option<Vec<String>> {
    if old.is_empty() {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut new_order: Vec<String> = Vec::with_capacity(old.len());
    for id in wanted {
        if old.contains(id) && seen.insert(id.clone()) {
            new_order.push(id.clone());
        }
    }
    if new_order.is_empty() {
        return None;
    }
    for id in old {
        if !seen.contains(id) {
            new_order.push(id.clone());
        }
    }
    Some(new_order)
}

/// 虚拟「在线音乐」页拖排序：只重排 `songs` 中 `online.is_some()` 的子序列，
/// 按原槽位回填，返回整份 `songs` 的新 id 顺序。
///
/// 本地歌所在槽位与 id 都不动 → 「全部音乐」里本地歌位置不受影响，
/// 在线歌之间的相对顺序在两个视图里保持一致。若 `wanted` 全无效则返回 `None`。
fn reorder_online_ids(
    songs: &[crate::state::Song],
    wanted: &[String],
) -> Option<Vec<String>> {
    let slots: Vec<usize> = songs
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.online.as_ref().map(|_| i))
        .collect();
    let old: Vec<String> = slots.iter().map(|&i| songs[i].id.clone()).collect();
    let new_order = rearrange_ids(&old, wanted)?;
    let mut result: Vec<String> = songs.iter().map(|s| s.id.clone()).collect();
    for (slot, id) in slots.into_iter().zip(new_order) {
        result[slot] = id;
    }
    Some(result)
}

// ---------------------------------------------------------------- 歌词

#[tauri::command]
pub async fn read_lyrics(path: String) -> Result<ParsedLyrics, String> {
    // 读文件 + 解析 LRC：切歌时调用，不能在主线程做。
    tauri::async_runtime::spawn_blocking(move || lrc::read_file(&path))
        .await
        .map_err(|e| format!("读取歌词任务异常: {e}"))?
}

/// 分析整首歌的能量包络（离线，不依赖播放状态）。
///
/// 前端拿它来判定「哪个字在拖长音」，从而驱动长音涟漪。
/// 结果应当由前端缓存 —— 同一首歌只需要分析一次。
#[tauri::command]
pub async fn analyze_energy(path: String) -> Result<crate::audio::decoder::EnergyEnvelope, String> {
    // 🔴 这是**整曲解码**（秒级），同步命令会直接冻住主线程。
    tauri::async_runtime::spawn_blocking(move || {
        crate::audio::decoder::energy_envelope(std::path::Path::new(&path))
    })
    .await
    .map_err(|e| format!("能量分析任务异常: {e}"))?
}

#[tauri::command]
pub async fn find_lyric(filepath: String) -> Option<String> {
    // 要遍历同目录找同名 .lrc：目录 IO，切歌时调用，移出主线程。
    tauri::async_runtime::spawn_blocking(move || audio_meta::find_matching_lrc(&filepath))
        .await
        .ok()
        .flatten()
}

// ---------------------------------------------------------------- 系统调用

/// 在资源管理器中定位文件（打开所在文件夹并选中）
#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), String> {
    if cfg!(target_os = "windows") {
        // explorer 的参数解析很挑：
        //  1. 必须是**反斜杠路径**（正斜杠会被当成 URL 或解析失败）
        //  2. `/select,` 与路径之间不能有空格；路径含空格/中文时还会被截断
        //     → 必须自己给路径加双引号（斜杠见下面的 replace）
        //  3. `Command::arg` 会把**整串**加引号（"/select,C://a b.mp3"），
        //     explorer 不认这种形式，所以这里用 raw_arg 自己拼好。
        let mut win = path.replace('/', "\\");
        while win.contains("\\\\") {
            win = win.replace("\\\\", "\\");
        }
        // 文件还在就用规范化绝对路径（同时去掉 Windows 的 \\?\ 前缀）；
        // 文件已不存在时退回原串，让资源管理器自己去报错。
        if let Ok(canon) = std::fs::canonicalize(Path::new(&path)) {
            let c = canon.to_string_lossy().to_string();
            let c = c.strip_prefix(r"\\?\").map(|x| x.to_string()).unwrap_or(c);
            win = c.replace('/', "\\");
        }
        // raw_arg 在 Windows 扩展 trait 上（允许传"已含引号的原始参数"）
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{win}\""))
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    } else {
        let parent = Path::new(&path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "/".into());
        std::process::Command::new("xdg-open")
            .arg(parent)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[tauri::command]
pub fn open_data_dir(state: State<'_, AppState>) -> Result<(), String> {
    let dir = state.dir.to_string_lossy().to_string();
    if cfg!(target_os = "windows") {
        std::process::Command::new("explorer")
            .arg(&dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    } else {
        std::process::Command::new("xdg-open")
            .arg(&dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------- 任务栏迷你歌词条

/// 任务栏托盘可视区左缘（物理像素）。
///
/// 🔴 不能只取 `TrayNotifyWnd` 的 `GetWindowRect().left`：
///    Win11 的托盘图标和「显示隐藏的图标（^）」都画在 XAML 树里，
///    `TrayNotifyWnd` 这个旧 HWND 的矩形包含布局槽位/重排时的瞬时旧值，
///    会出现左缘比 `^` 按钮实际左边缘偏大（或偏小抖动）的情况，
///    导致迷你条有时盖住 `^`、有时不盖（2026-12-25 用户反馈）。
///    这里优先用 UI Automation 找任务栏里所有 `SystemTray.*` 可见元素中
///    最左边的那个（通常就是 `^` 折叠按钮，没有折叠时是首个托盘图标）的左边缘；
///    UIA 查询失败再回退 `TrayNotifyWnd` 左缘。结果缓存 1 秒，避免每 250ms 全树遍历。
#[cfg(windows)]
fn tray_notify_left() -> Option<i32> {
    use windows::core::w;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CLSCTX_INPROC_SERVER,
    };
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Descendants};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW, GetWindowRect};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static CACHE: Mutex<Option<(Instant, i32)>> = Mutex::new(None);
    if let Ok(g) = CACHE.lock() {
        if let Some((t, v)) = *g {
            if t.elapsed() < Duration::from_secs(1) {
                return Some(v);
            }
        }
    }

    let tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.ok()?;
    if tray.0.is_null() {
        return None;
    }
    let mut tray_rect = RECT::default();
    if unsafe { GetWindowRect(tray, &mut tray_rect) }.is_err() {
        return None;
    }

    // 回退值：TrayNotifyWnd 左缘
    let notify = unsafe { FindWindowExW(Some(tray), None, w!("TrayNotifyWnd"), None) }.ok();
    let target = notify.filter(|h| !h.0.is_null()).unwrap_or(tray);
    let mut rect = RECT::default();
    let hwnd_left = if unsafe { GetWindowRect(target, &mut rect) }.is_ok() {
        rect.left
    } else {
        return None;
    };

    // 优先值：UIA 树里所有 SystemTray.* 元素的 min(left)
    let mut uia_left: Option<i32> = None;
    unsafe {
        let r: windows::core::Result<IUIAutomation> =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER);
        if let Ok(uia) = r {
            if let Ok(root) = uia.ElementFromHandle(tray) {
                if let Ok(cond) = uia.CreateTrueCondition() {
                    if let Ok(els) = root.FindAll(TreeScope_Descendants, &cond) {
                        let n = els.Length().unwrap_or(0);
                        for i in 0..n {
                            let Ok(el) = els.GetElement(i) else { continue };
                            let Ok(cls) = el.CurrentClassName() else { continue };
                            if !cls.to_string().starts_with("SystemTray.") {
                                continue;
                            }
                            if let Ok(br) = el.CurrentBoundingRectangle() {
                                let w = br.right - br.left;
                                let h = br.bottom - br.top;
                                if w > 0 && h > 0 && br.left > 0 && br.top >= tray_rect.top - 4 {
                                    uia_left = Some(uia_left.map_or(br.left, |cur: i32| cur.min(br.left)));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let left = uia_left.unwrap_or(hwnd_left);
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((Instant::now(), left));
    }
    Some(left)
}

#[cfg(not(windows))]
fn tray_notify_left() -> Option<i32> {
    None
}

/// 计算迷你条目标坐标（物理像素）：贴任务栏上沿，右缘对齐托盘左缘 - 10px。
/// 托盘变宽时整体左移，最左不越过工作区左缘；不提供拖动。
fn mini_target_position(win: &tauri::WebviewWindow) -> Option<(i32, i32)> {
    let (Ok(size), Ok(scale)) = (win.outer_size(), win.scale_factor()) else {
        return None;
    };
    let monitor = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten())?;
    let ms = monitor.size();
    let wa = monitor.work_area();
    let w = size.width as i32;
    let h = size.height as i32;
    let gap = (12.0 * scale).round() as i32;
    let wa_left = wa.position.x;
    let wa_right = wa.position.x + wa.size.width as i32;
    let wa_bottom = wa.position.y + wa.size.height as i32;

    // 拿不到托盘窗口时预留 220px 给系统托盘，仍然靠右但不压图标
    let tray_left = tray_notify_left()
        .unwrap_or_else(|| wa_right - (220.0 * scale).round() as i32);
    let right = tray_left - gap;
    let min_x = wa_left + gap;
    let max_x = (wa_right - w - gap).max(min_x);
    let x = (right - w).clamp(min_x, max_x);
    // 🔴 吸附进任务栏**内部**（不是浮在任务栏上方）：工作区底边即任务栏上沿，
    //    任务栏高度 = 屏幕高 - 工作区高，迷你条在任务栏内垂直居中。
    let taskbar_h = (ms.height as i32 - wa.size.height as i32).max(0);
    let y = if taskbar_h >= h {
        wa_bottom + (taskbar_h - h) / 2
    } else {
        wa_bottom
    };
    Some((x, y))
}

fn place_mini_window(win: &tauri::WebviewWindow) {
    if let Some((x, y)) = mini_target_position(win) {
        let _ = win.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

/// 把迷你窗强制重提到任务栏之上。
///
/// 🔴 Windows 任务栏（Shell_TrayWnd）是特殊 Band 窗口，Z 序高于普通 TOPMOST 窗：
///    点击任务栏 / 截图 / 任务栏重绘时 explorer 会把自己重新提到最前，
///    盖住与任务栏重叠的迷你窗。仅 `set_always_on_top(true)` 不足以重排，
///    必须直接对 HWND 调带 `SWP_SHOWWINDOW` 的 `SetWindowPos(HWND_TOPMOST)`。
#[cfg(windows)]
fn raise_above_taskbar(win: &tauri::WebviewWindow) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    };
    if let Ok(hwnd) = win.hwnd() {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

#[cfg(not(windows))]
fn raise_above_taskbar(_win: &tauri::WebviewWindow) {}

static MINI_WATCH_STARTED: AtomicBool = AtomicBool::new(false);
/// 迷你窗当前是「吸附任务栏」还是「自由悬停」。
/// 🔴 只存内存、不落盘：每次启动 / 设置里重新打开都回到任务栏吸附位。
static MINI_DOCKED: AtomicBool = AtomicBool::new(true);
/// 用户正在拖动迷你窗（原生 startDragging 期间前端收不到 pointerup，由 watcher 检测静止收尾）
static MINI_DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 窗口中心是否仍在任务栏带内（留 4px 容差）
fn mini_is_in_taskbar(win: &tauri::WebviewWindow) -> bool {
    let (Ok(pos), Ok(size)) = (win.outer_position(), win.outer_size()) else {
        return true;
    };
    let scale = win.scale_factor().unwrap_or(1.0);
    let taskbar_bottom = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten())
        .map(|m| {
            let wa = m.work_area();
            wa.position.y + wa.size.height as i32
        })
        .unwrap_or(i32::MAX);
    let center_y = pos.y + (size.height as i32) / 2;
    center_y >= taskbar_bottom - (4.0 * scale).round() as i32
}

/// 拖动结束判定：在任务栏带内 → 回弹吸附；否则自由悬停。只改内存态，不落盘。
fn decide_mini_dock(win: &tauri::WebviewWindow) {
    let docked = mini_is_in_taskbar(win);
    MINI_DOCKED.store(docked, Ordering::SeqCst);
    if docked {
        place_mini_window(win);
        raise_above_taskbar(win);
    }
}

/// 每 250ms 维持 Z 序 + 检查托盘/工作区变化（只在目标坐标改变时重定位）。
/// 托盘图标增减、任务栏自动隐藏、分辨率变化、点击任务栏被盖住都能自动跟上。
fn spawn_mini_position_watcher(app: AppHandle) {
    if MINI_WATCH_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::Builder::new()
        .name("aurora-mini-pos".into())
        .spawn(move || {
            // watcher 线程初始化 COM（MTA），供 UIA 查询托盘左缘；已初始化时忽略返回值
            #[cfg(windows)]
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                );
            }
            let mut last: Option<(i32, i32)> = None;
            let mut last_pos: Option<(i32, i32)> = None;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                if crate::shutdown::quitting() {
                    break;
                }
                let Some(win) = app.get_webview_window("mini") else {
                    break;
                };
                // 用户主动在设置里关掉时不要自作主张把窗口叫回来
                let enabled = app
                    .try_state::<AppState>()
                    .map(|st| {
                        st.get_setting("taskbarMiniEnabled")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true)
                    })
                    .unwrap_or(true);
                if !enabled {
                    last = None;
                    continue;
                }
                if !win.is_visible().unwrap_or(false) {
                    // 系统把窗口隐藏了 → 自愈恢复
                    let _ = win.show();
                    raise_above_taskbar(&win);
                    crate::logger::log("[任务栏歌词] 窗口被系统隐藏，已自动恢复");
                    last = None;
                } else {
                    // 🔴 点击任务栏 / 截图 / 任务栏重绘会把 Shell_TrayWnd 提到本窗之上，
                    //    视觉上就像"消失"了。每轮强制重排 Z 序压回任务栏之上。
                    raise_above_taskbar(&win);
                }
                // 原生拖动期间不碰位置；位置连续两拍静止即松手落位
                if MINI_DRAG_ACTIVE.load(Ordering::SeqCst) {
                    let cur = win.outer_position().ok().map(|p| (p.x, p.y));
                    if cur.is_some() && cur == last_pos {
                        MINI_DRAG_ACTIVE.store(false, Ordering::SeqCst);
                        decide_mini_dock(&win);
                        last = None;
                    }
                    last_pos = cur;
                    continue;
                }
                last_pos = None;
                // 自由悬停时 watcher 不碰位置；仍每轮 raise_above_taskbar 保持置顶
                if MINI_DOCKED.load(Ordering::SeqCst) {
                    if let Some(pos) = mini_target_position(&win) {
                        // 除目标点变化外，窗口实际位置偏离目标（被 DWM/拖动/任务栏重排挪动）
                        // 也要纠回 —— 只看 last 缓存会在目标点没变时漏纠。
                        let actual = win.outer_position().ok().map(|p| (p.x, p.y));
                        if last != Some(pos) || actual != Some(pos) {
                            let _ = win.set_position(tauri::PhysicalPosition::new(pos.0, pos.1));
                            last = Some(pos);
                        }
                    }
                } else {
                    last = None;
                }
            }
        })
        .ok();
}

#[tauri::command]
pub fn open_mini_window(app: AppHandle) -> Result<(), String> {
    // 后端立即同步开关状态，避免前端 320ms 防抖窗口内 watcher 误判
    if let Some(st) = app.try_state::<AppState>() {
        st.set_setting("taskbarMiniEnabled", Value::from(true));
    }
    let Some(win) = app.get_webview_window("mini") else {
        return Err("任务栏迷你歌词窗未初始化".into());
    };
    let _ = win.set_always_on_top(true);
    // 每次打开都回到任务栏吸附位（自由拖动位置不持久化）
    MINI_DOCKED.store(true, Ordering::SeqCst);
    MINI_DRAG_ACTIVE.store(false, Ordering::SeqCst);
    place_mini_window(&win);
    win.show().map_err(|e| format!("显示任务栏迷你歌词窗失败: {e}"))?;
    raise_above_taskbar(&win);
    spawn_mini_position_watcher(app);
    crate::logger::log("任务栏迷你歌词条已显示");
    Ok(())
}

/// 从任务栏迷你歌词条双击打开主界面：复用托盘的恢复逻辑（隐藏/最小化到托盘都能拉回）。
/// 仅做窗口 unminimize/show/set_focus，纯窗口句柄调用、无 IO/锁等待，放同步命令在主线程执行。
#[tauri::command]
pub fn open_main_window(app: AppHandle) {
    crate::tray::show_main(&app);
}

/// 拖动开始时由前端调用：暂停 watcher 重定位，窗口走系统原生拖动 1:1 跟手。
/// 拖动结束由 watcher 检测位置静止后调 decide_mini_dock 判定吸附 / 自由。
#[tauri::command]
pub fn mini_begin_drag() {
    MINI_DOCKED.store(false, Ordering::SeqCst);
    MINI_DRAG_ACTIVE.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub fn close_mini_window(app: AppHandle) {
    if let Some(st) = app.try_state::<AppState>() {
        st.set_setting("taskbarMiniEnabled", Value::from(false));
    }
    if let Some(win) = app.get_webview_window("mini") {
        let _ = win.hide();
    }
}

#[tauri::command]
pub fn toggle_mini_window(app: AppHandle) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("mini") {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
            return Ok(false);
        }
    }
    open_mini_window(app)?;
    Ok(true)
}

#[tauri::command]
pub fn mini_window_visible(app: AppHandle) -> bool {
    app.get_webview_window("mini")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
}

// ---------------------------------------------------------------- 窗口

/// 桌面歌词窗口在 `tauri.conf.json` 里预先创建（visible:false），
/// 这样运行时只需要 show/hide —— 不再依赖 per-webview capability 的运行时建窗权限，
/// 也不会因为每次新建 webview 导致「点了没反应 / 要等几秒才出来」。
fn lyrics_window(app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
    if let Some(win) = app.get_webview_window("lyrics") {
        return Ok(win);
    }
    // 兜底：配置里没有时（例如旧配置残留）再尝试建一个
    tauri::WebviewWindowBuilder::new(app, "lyrics", tauri::WebviewUrl::App("lyrics.html".into()))
        .title("Aurora 桌面歌词")
        .inner_size(760.0, 200.0)
        .min_inner_size(380.0, 120.0)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .shadow(false)
        .resizable(true)
        .visible(false)
        .build()
        .map_err(|e| format!("创建歌词窗口失败: {e}"))
}

/// 用上次保存的尺寸/位置恢复歌词窗口。
/// 返回 `false` 表示没有可用记录，由调用方居中摆放。
///
/// **显示权必须留在后端**：之前这里只把窗口准备好就返回，让前端
/// "测完宽度再 show"。前端那段 show 挂在 `shownRef` 一次性开关和
/// `[fontSize, lines]` 依赖上，窗口只要显示过一次（或测量链里任何一步
/// 抛错被 catch 吞掉），后面每次点按钮就只打一行"已就绪"、窗口纹丝不动。
fn restore_lyrics_geometry(app: &AppHandle, win: &tauri::WebviewWindow) -> bool {
    let Some(st) = app.try_state::<AppState>() else {
        return false;
    };
    let w = st.get_i64("lyricWinWidth", 0);
    let h = st.get_i64("lyricWinHeight", 176);
    let x = st.get_i64("lyricWinX", 0);
    let y = st.get_i64("lyricWinY", 0);

    // 尺寸记过就先用上（宽度前端随后会按歌词实测再微调，至少不会从 720 跳）
    if (380..=4000).contains(&w) && (120..=1200).contains(&h) {
        let _ = win.set_size(tauri::LogicalSize::new(w as f64, h as f64));
    } else {
        // 没有历史尺寸：给一个按字号估算的高度兜底，避免用配置里的 200
        let fallback_h = h.clamp(120, 400);
        let _ = win.set_size(tauri::LogicalSize::new(720.0, fallback_h as f64));
    }

    // (0,0) 视为「从未拖过」（旧版前端会把 0,0 写进来），位置交给居中逻辑
    if x == 0 && y == 0 {
        return false;
    }
    // 换显示器/改分辨率后旧坐标可能落在屏幕外 → 落不进任何屏幕就当无效
    let inside = win
        .available_monitors()
        .map(|ms| {
            ms.into_iter().any(|m| {
                let (mp, msz) = (m.position(), m.size());
                let (mx, my) = (mp.x as i64, mp.y as i64);
                x >= mx && y >= my && x < mx + msz.width as i64 && y < my + msz.height as i64
            })
        })
        .unwrap_or(false);
    if inside {
        let _ = win.set_position(tauri::LogicalPosition::new(x as f64, y as f64));
    }
    inside
}

#[tauri::command]
pub fn open_lyrics_window(app: AppHandle) -> Result<(), String> {
    let win = lyrics_window(&app)?;
    if !restore_lyrics_geometry(&app, &win) {
        place_lyrics_window(&win);
    }
    let _ = win.set_always_on_top(true);
    // show 是**后端**的职责，前端只负责按歌词实测宽度改尺寸。
    // 这样不管前端状态如何（是否显示过、测量是否失败），按钮一定有效。
    win.show().map_err(|e| format!("显示歌词窗口失败: {e}"))?;
    crate::logger::log("桌面歌词窗口已显示");
    Ok(())
}

/// 首次显示时放到主窗口底部居中；之后沿用用户拖动的位置
fn place_lyrics_window(win: &tauri::WebviewWindow) {
    let (Ok(size), Ok(scale)) = (win.outer_size(), win.scale_factor()) else {
        return;
    };
    let (w, h) = (size.width as f64, size.height as f64);
    let monitor = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten());
    if let Some(m) = monitor {
        let ms = m.size();
        let mp = m.position();
        let x = mp.x as f64 + (ms.width as f64 - w) / 2.0;
        let y = mp.y as f64 + ms.height as f64 - h - 96.0 * scale;
        let _ = win.set_position(tauri::LogicalPosition::new(x / scale, y / scale));
    }
}

#[tauri::command]
pub fn close_lyrics_window(app: AppHandle) {
    // 用 hide 而不是 close：close 会销毁 webview，下次要重新加载（白屏 1-2 秒）
    if let Some(win) = app.get_webview_window("lyrics") {
        let _ = win.hide();
    }
}

#[tauri::command]
pub fn toggle_lyrics_window(app: AppHandle) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("lyrics") {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
            crate::logger::log("桌面歌词窗口已隐藏");
            return Ok(false);
        }
    }
    open_lyrics_window(app)?;
    Ok(true)
}

/// 桌面歌词窗口**当前是否真的可见**。
///
/// 🔴 前端原来存了一个 `lyricsWindowOpen` 布尔值，只在自己的 toggle 里更新。
/// 但用户还可能用窗口的关闭按钮 / Alt+F4 关掉歌词窗 —— 那时前端毫不知情，
/// 侧边栏按钮就一直亮着"已打开"。而且这个布尔值还被持久化了，
/// 重启后读出来是 true、窗口实际是隐藏，按钮从一开始就是错的。
///
/// 所以判断状态**以窗口实际可见性为准**，不查缓存。
#[tauri::command]
pub fn lyrics_window_visible(app: AppHandle) -> bool {
    app.get_webview_window("lyrics")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
}

#[tauri::command]
pub fn save_window_size(state: State<'_, AppState>, width: u32, height: u32) {
    state.set_setting("windowWidth", Value::from(width));
    state.set_setting("windowHeight", Value::from(height));
}

/// 一键恢复出厂默认主窗口尺寸（1490×960 内框逻辑像素）并居中。
/// 若窗口处于最大化先取消最大化，再设置内框尺寸并居中，同时把尺寸记忆写回默认值，
/// 保证下次启动也是默认尺寸（不依赖前端 resize 防抖时机）。
#[tauri::command]
pub fn reset_main_window_size(state: State<'_, AppState>, app: AppHandle) -> Result<(), String> {
    let win = app
        .get_webview_window("main")
        .ok_or_else(|| "找不到主窗口".to_string())?;
    if win.is_maximized().unwrap_or(false) {
        let _ = win.unmaximize();
    }
    win.set_size(tauri::LogicalSize::new(
        crate::MAIN_WINDOW_DEFAULT_WIDTH as f64,
        crate::MAIN_WINDOW_DEFAULT_HEIGHT as f64,
    ))
    .map_err(|e| format!("恢复默认窗口尺寸失败：{e}"))?;
    let _ = win.center();
    let _ = win.unminimize();
    let _ = win.show();
    state.set_setting("windowWidth", Value::from(crate::MAIN_WINDOW_DEFAULT_WIDTH));
    state.set_setting("windowHeight", Value::from(crate::MAIN_WINDOW_DEFAULT_HEIGHT));
    crate::logger::log(&format!(
        "[窗口] 用户点击恢复默认窗口尺寸 → {}×{} 已居中并写回记忆",
        crate::MAIN_WINDOW_DEFAULT_WIDTH,
        crate::MAIN_WINDOW_DEFAULT_HEIGHT
    ));
    Ok(())
}

/// 记住桌面歌词窗口的尺寸与位置（拖动结束 / 缩放结束 / 点 A± 时调用）
#[tauri::command]
pub fn save_lyrics_geometry(state: State<'_, AppState>, width: u32, height: u32, x: i32, y: i32) {
    state.set_setting("lyricWinWidth", Value::from(width));
    state.set_setting("lyricWinHeight", Value::from(height));
    state.set_setting("lyricWinX", Value::from(x));
    state.set_setting("lyricWinY", Value::from(y));
}

/// 关闭软件（X 按钮调用）。
///
/// 真正的退出逻辑在 `shutdown` 模块：
/// 门闩防重入 → 立刻静音 → 收歌词窗 → 有界停音频 → `app.exit(0)`，
/// 最终清理在 `RunEvent::Exit` 汇聚。强杀只在超过宽限期后兜底。
#[tauri::command]
pub fn quit_app(app: AppHandle) {
    crate::shutdown::request_quit(&app, "X 按钮");
}

// ---------------------------------------------------------------- 网络导入 / 下载队列

/// 解析分享链接（或裸歌曲 ID），返回可下载的曲目信息。
///
/// 解析本身是阻塞网络 IO，不能放在命令线程上跑（会卡住 webview 的 IPC）。
#[tauri::command]
pub async fn resolve_link(state: State<'_, AppState>, text: String) -> Result<RemoteSong, String> {
    let preferred = crate::download::Quality::parse(&state.get_str("downloadQuality", "lossless"))
        .unwrap_or(crate::download::Quality::Lossless);
    let creds = state.credentials.all();
    tauri::async_runtime::spawn_blocking(move || download::resolve_with(&text, preferred, &creds))
        .await
        .map_err(|e| format!("解析任务异常: {e}"))?
}

/// 把已解析曲目加入下载队列。立即返回任务 id，进度走事件。
#[tauri::command]
pub async fn download_enqueue(
    state: State<'_, AppState>,
    remote: RemoteSong,
) -> Result<String, String> {
    state.downloads.enqueue(remote)
}

/// 懒解析入队：只传曲目身份与元信息提示即可毫秒级入队（不联网取链），Worker 轮到后现场解析最新直链。
#[tauri::command]
pub fn download_enqueue_by_ref(
    state: State<'_, AppState>,
    req: crate::download::tasks::LazyEnqueueRequest,
) -> Result<String, String> {
    state.downloads.enqueue_lazy(req)
}

/// 批量懒解析入队：整批一次广播，几十首毫秒级全部进入队列，后台并发取链 + 下载。
#[tauri::command]
pub fn download_enqueue_batch(
    state: State<'_, AppState>,
    reqs: Vec<crate::download::tasks::LazyEnqueueRequest>,
) -> Result<Vec<String>, String> {
    state.downloads.enqueue_lazy_batch(reqs)
}

#[tauri::command]
pub fn download_list(state: State<'_, AppState>) -> (Vec<DownloadTask>, QueueStats) {
    state.downloads.list()
}

#[tauri::command]
pub fn download_pause(state: State<'_, AppState>, id: String) -> bool {
    state.downloads.pause(&id)
}

#[tauri::command]
pub fn download_resume(state: State<'_, AppState>, id: String) -> bool {
    state.downloads.resume(&id)
}

#[tauri::command]
pub fn download_cancel(state: State<'_, AppState>, id: String) -> bool {
    state.downloads.cancel(&id)
}

#[tauri::command]
pub fn download_retry(state: State<'_, AppState>, id: String) -> bool {
    state.downloads.retry(&id)
}

#[tauri::command]
pub fn download_remove(state: State<'_, AppState>, id: String) -> bool {
    state.downloads.remove(&id)
}

#[tauri::command]
pub fn download_pause_all(state: State<'_, AppState>) -> usize {
    state.downloads.pause_all()
}

#[tauri::command]
pub fn download_clear_finished(state: State<'_, AppState>) -> usize {
    state.downloads.clear_finished()
}

#[tauri::command]
pub fn download_settings_get(state: State<'_, AppState>) -> DownloadSettings {
    state.downloads.settings()
}

#[tauri::command]
pub fn download_settings_set(state: State<'_, AppState>, settings: DownloadSettings) -> DownloadSettings {
    state.downloads.set_settings(settings);
    let now = state.downloads.settings();
    state.set_setting("downloadQuality", Value::from(now.preferred_quality.as_str()));
    state.set_setting("downloadConcurrency", Value::from(now.concurrency as u64));
    state.set_setting("downloadEmbedCover", Value::from(now.embed_cover));
    state.set_setting("downloadSaveLyrics", Value::from(now.save_lyrics));
    state.set_setting("downloadDir", Value::from(now.save_dir.clone()));
    now
}

/// 平台能力列表（设置页 / 导入弹窗展示）
#[tauri::command]
pub fn download_platforms() -> Vec<crate::download::PlatformCapability> {
    download::capabilities()
}

/// 下载完成后把文件收录进音乐库（前端在任务完成事件里调用一次）
#[tauri::command]
pub async fn download_ingest(
    app: AppHandle,
    task_id: String,
    replace_lower_quality: Option<bool>,
) -> Result<Snapshot, String> {
    // make_song 里要 lofty 读时长：移到阻塞线程池，主线程只等结果。
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let snap = download_ingest_blocking(&state, &task_id, replace_lower_quality.unwrap_or(false))?;
        // 手动重试入库成功后同步回写任务 ingested 状态并持久化（前端行立即变绿，重启也不会再重复补入库）
        state.downloads.note_ingest_result(&task_id, true, None, true);
        let _ = app.emit("library-changed", ());
        Ok(snap)
    })
    .await
    .map_err(|e| format!("收录任务异常: {e}"))?
}

pub(crate) fn download_ingest_blocking(
    state: &AppState,
    task_id: &str,
    replace_lower_quality: bool,
) -> Result<Snapshot, String> {
    // 逻辑 OR：显式传入 true 或任务自身持久化的「重下高音质」标记任一成立即执行替换，
    // 避免前端传入 false 时覆盖掉任务自身的 replace_lower_quality=true。
    let replace_lower_quality =
        replace_lower_quality || state.downloads.task_replace_lower_quality(task_id);
    let task = state.downloads.task_of(task_id);
    if task.audio_path.is_empty() {
        return Err("该任务还没有产出文件".into());
    }
    // make_song 要读标签（耗时），放在锁外；
    // 🔴 「按路径去重」与「push 入库」必须在**同一把写锁**内完成 ——
    //    否则重复订阅导致的并发 downloadIngest 会双双通过去重检查、
    //    各自 push，同一个文件在库里变成两条记录（「一首歌变两首」）。
    let mut song = make_song(state, &task.audio_path).ok_or_else(|| "音频文件无效".to_string())?;
    if !task.song.name.is_empty() {
        song.title = task.song.name.clone();
    }
    if !task.song.artist.is_empty() {
        song.artist = task.song.artist.clone();
    }
    if !task.song.album.is_empty() {
        song.album = task.song.album.clone();
    }
    if song.duration == 0 {
        song.duration = task.song.duration;
    }
    if !task.lrc_path.is_empty() {
        song.lrc_path = task.lrc_path.clone();
    }
    Ok(ingest_local_download_core(
        state,
        song,
        &task.song.platform,
        &task.song.song_id,
        replace_lower_quality,
    ))
}

/// 下载完成的本地文件收录进库（2026-12-30 收藏与身份稳定口径）：
/// - 若库里存在**精确同一在线曲目**（`online.key` 相同）：新本地版**原位继承该在线歌的 `Song.id` 与位置**，
///   歌单引用、成就累计、播放记忆全部无需映射即天然延续，旧在线缓存清理（当前装载保护）；
/// - 若没有精确在线歌：按文件 `path_key` 去重入库（已存在同路径则只补歌词路径不重复新增）；
/// - **普通下载（`replace_lower_quality=false`）绝不删除用户本地已有的低码率文件，也不模糊删其它平台在线歌**；
/// - 仅显式「体检 → 重下高音质」（`replace_lower_quality=true`）才执行经过时长校验的低码率替换并迁移歌单 id。
pub(crate) fn ingest_local_download_core(
    state: &AppState,
    mut song: Song,
    platform: &str,
    track_id: &str,
    replace_lower_quality: bool,
) -> Snapshot {
    let fp_key = path_key(&song.filepath);
    // 平台 key 映射回内部 sourceId
    let sid2 = match platform {
        "wy" => "netease",
        "kg" => "kugou",
        "tx" => "qqmusic",
        "kw" => "kuwo",
        "mg" => "migu",
        other => other,
    };
    let want_online_key = if !sid2.is_empty() && !track_id.is_empty() {
        Some(crate::online::online_key(sid2, track_id))
    } else {
        None
    };

    // 查找可原位继承的精确在线歌记录（锁外读快照）
    let inherit_old: Option<Song> = want_online_key.as_ref().and_then(|ok| {
        state.read(|d| {
            d.songs
                .iter()
                .find(|s| s.online.as_ref().map(|o| o.key == *ok).unwrap_or(false))
                .cloned()
        })
    });
    let mut old_cache_to_clean = String::new();
    let mut result_song_id = song.id.clone();

    state.write(|d| {
        if let Some(old) = &inherit_old {
            // 原位继承 id 与 addedAt：歌单 id、成就 id 完全不变
            song.id = old.id.clone();
            song.added_at = old.added_at;
            song.missing = false;
            result_song_id = song.id.clone();
            if let Some(slot) = d.songs.iter_mut().find(|s| s.id == old.id) {
                *slot = song.clone();
            }
            let old_fp = old.filepath.clone();
            if !old_fp.is_empty() && path_key(&old_fp) != fp_key {
                old_cache_to_clean = old_fp;
            }
            // 若新本地文件路径此前已作为另一条重复记录存在，按路径去重合并到保留 id 并修歌单引用
            d.dedupe_songs_by_path();
            d.compact_playlist_ids();
        } else {
            // 无精确在线歌：按路径去重（同一把写锁内判定，防并发重复入库）
            let existing_idx = d.songs.iter().position(|s| path_key(&s.filepath) == fp_key);
            if let Some(idx) = existing_idx {
                result_song_id = d.songs[idx].id.clone();
                if song.lrc_path.is_empty() && !d.songs[idx].lrc_path.is_empty() {
                    song.lrc_path = d.songs[idx].lrc_path.clone();
                }
                song.id = result_song_id.clone();
                // 同路径已有记录：刷新标签/时长但不改 id，不动 online 标记以外的歌单关系
                let was_online = d.songs[idx].online.clone();
                song.added_at = d.songs[idx].added_at;
                if was_online.is_some() {
                    // 原有在线歌文件恰好指向同一路径，保留在线元数据不覆盖
                    song.online = was_online;
                }
                d.songs[idx] = song.clone();
            } else {
                song.missing = false;
                d.songs.push(song.clone());
            }
        }
    });

    // 清理已被替换下线的旧在线缓存（当前引擎装载/暂停中保护，留作孤儿文件待后续清理缓存时回收）
    if !old_cache_to_clean.is_empty()
        && !crate::online::is_active_play_path(&old_cache_to_clean)
    {
        crate::online::remove_cache_files(&old_cache_to_clean);
    }
    state.save_library();

    if replace_lower_quality {
        let removed_online_ids = crate::online::remove_online_after_download_by_meta(
            state, &song.title, &song.artist, song.duration,
        );
        crate::online::replace_song_ids_in_playlists(state, &removed_online_ids, &result_song_id);

        let new_bitrate = crate::download::tagging::read_track_meta(&song.filepath)
            .and_then(|m| m.bitrate)
            .unwrap_or(0);
        let old_ids = crate::online::replace_low_bitrate_local(
            state,
            &result_song_id,
            &song.title,
            &song.artist,
            new_bitrate,
            song.duration,
        );
        if !old_ids.is_empty() {
            crate::online::replace_song_ids_in_playlists(state, &old_ids, &result_song_id);
        }
        state.write(|d| {
            d.compact_playlist_ids();
        });
        state.save_library();
    }

    state.snapshot()
}

// ---------------------------------------------------------------- 本地音轨元数据

/// 读取本地音轨的标签 + 内嵌封面。
///
/// `cover` 为 `None` 表示没有内嵌图，前端用 AvatarFallback 兜底 ——
/// **不要**退化成读一个不存在的占位图片。
#[tauri::command]
pub async fn get_track_meta(path: String) -> Result<TrackMeta, String> {
    tauri::async_runtime::spawn_blocking(move || {
        download::read_track_meta(&path).ok_or_else(|| format!("无法读取标签: {path}"))
    })
    .await
    .map_err(|e| format!("读取任务异常: {e}"))?
}

/// 只取封面（播放栏 / 队列列表高频调用，走这个省得整份元数据序列化）
#[tauri::command]
pub async fn get_track_cover(path: String) -> Result<Option<CoverArt>, String> {
    tauri::async_runtime::spawn_blocking(move || Ok(download::read_cover(&path)))
        .await
        .map_err(|e| format!("读取任务异常: {e}"))?
}

/// 远程封面：后端代取，统一转 data: URL。
///
/// 为什么不直接 `<img src="https://...">`：
/// 1. 很多 CDN 校验 Referer/UA，浏览器直连会被 403
/// 2. 需要认证的图带不上 Cookie
/// 3. 前端不应该接触二进制 / 也不需要知道来源
#[tauri::command]
pub async fn fetch_cover(url: String, referer: String) -> Result<CoverArt, String> {
    tauri::async_runtime::spawn_blocking(move || download::fetch_remote_cover(&url, &referer))
        .await
        .map_err(|e| format!("取封面任务异常: {e}"))?
}

/// 解析出的音质档位（前端 Select 用同一套枚举，避免自己拼字符串）
#[tauri::command]
pub fn download_quality_list() -> Vec<(String, String)> {
    [
        Quality::Master,
        Quality::Lossless,
        Quality::High,
        Quality::Standard,
        Quality::Low,
    ]
    .into_iter()
    .map(|q| (q.as_str().to_string(), q.label().to_string()))
    .collect()
}

// ---------------------------------------------------------------- 关键词搜索

/// 聚合搜索：并发查所有音源，单个源失败只标记不抛错。
///
/// `search_all` 内部用线程 + `recv_timeout`，本身是阻塞的，
/// 所以必须放 `spawn_blocking`，不能让 webview 的 IPC 线程卡 8 秒。
#[tauri::command]
pub async fn music_search(
    state: State<'_, AppState>,
    query: String,
    preferred: Option<Quality>,
) -> Result<crate::download::SearchResponse, String> {
    let pref = preferred.unwrap_or_else(|| {
        Quality::parse(&state.get_str("downloadQuality", "lossless")).unwrap_or(Quality::Lossless)
    });
    let limit = state.get_u64("searchLimit", 12).clamp(1, 30) as usize;
    let creds = state.credentials.all();
    tauri::async_runtime::spawn_blocking(move || {
        download::search::search_all_with(&query, pref, limit, &creds)
    })
    .await
    .map_err(|e| format!("搜索任务异常: {e}"))
}

/// 当前热歌榜：只返回「歌名 + 歌手」，点击后由搜索页自行填入并搜索。
///
/// 🔴 不经过 `download` / `online`：榜单只做发现，不产生下载任务，
///    也不把歌曲加进列表。单平台失败在结果里标记，不向上抛。
#[tauri::command]
pub async fn music_charts(
    state: State<'_, AppState>,
    force: bool,
) -> Result<crate::charts::ChartResponse, String> {
    let dir = state.dir.clone();
    tauri::async_runtime::spawn_blocking(move || crate::charts::load_or_refresh(&dir, force))
        .await
        .map_err(|e| format!("热歌榜任务异常: {e}"))?
}

/// 把搜索结果的 `source_id + track_id` 换成完整曲目，交给 `download_enqueue`。
///
/// 这是「搜索 → 下载」唯一的衔接点，不新开下载入口。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // Tauri IPC 参数列表对应前端字段
pub async fn resolve_track(
    state: State<'_, AppState>,
    source_id: String,
    track_id: String,
    preferred: Option<Quality>,
    name: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    duration_secs: Option<u64>,
    cover_url: Option<String>,
) -> Result<RemoteSong, String> {
    let pref = preferred.unwrap_or_else(|| {
        Quality::parse(&state.get_str("downloadQuality", "lossless")).unwrap_or(Quality::Lossless)
    });
    let creds = state.credentials.all();
    let hint = download::TrackHint { name, artist, album, duration_secs, cover_url };
    tauri::async_runtime::spawn_blocking(move || {
        download::resolve_track_with_hint(&source_id, &track_id, pref, &creds, &hint)
    })
    .await
    .map_err(|e| format!("取曲目任务异常: {e}"))?
}

// ---------------------------------------------------------------- 音源账号

/// 用系统默认浏览器打开一个链接。
///
/// 🔴 **不能用前端的 `window.open()`** —— Tauri 的 WebView2 默认拦截
/// 脚本弹窗，`window.open` 会静默失败，表现就是「点了没反应」。
/// 必须走后端起进程，交给系统默认浏览器。
#[tauri::command]
pub fn open_external(url: String) -> Result<(), String> {
    // 先解析成真正的 URL，拒绝控制字符（换行/回车可被用来拼接参数或日志注入）
    if url.len() > 8192 || url.chars().any(|c| c.is_control()) {
        return Err("链接包含非法控制字符或过长".into());
    }
    let parsed = reqwest::Url::parse(&url).map_err(|e| format!("链接格式非法: {e}"))?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err("只支持 http/https 链接".into());
    }
    crate::logger::log(&format!("[open] {}", &url[..url.len().min(200)]));

    #[cfg(target_os = "windows")]
    {
        // 不走 cmd.exe /C start：cmd 会把 URL 里未加引号的 `&` 当命令分隔符执行。
        // ShellExecuteW 直接把 URL 交给系统默认浏览器，不经过任何 shell 解析。
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
        let r = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (r.0 as usize) <= 32 {
            return Err(format!("打开浏览器失败（ShellExecute 返回 {}）", r.0 as usize));
        }
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
    }
    Ok(())
}

/// 各平台登录状态（脱敏，前端只用来渲染）
#[tauri::command]
pub fn credential_status(state: State<'_, AppState>) -> Vec<crate::download::CredentialStatus> {
    state.credentials.all_status()
}

/// 保存登录凭据。
///
/// 写入系统凭据管理器（Windows Credential Manager / macOS Keychain）。
/// 前端传的是明文，但**只在这一次 IPC 里出现** —— 之后任何读取命令
/// 都只回脱敏摘要。
#[tauri::command]
pub fn credential_save(
    state: State<'_, AppState>,
    platform: String,
    account: String,
    fields: std::collections::HashMap<String, String>,
) -> Result<Vec<crate::download::CredentialStatus>, String> {
    // 只接受已注册的平台，避免往系统凭据库里写垃圾条目
    let known = ["netease", "kugou", "qqmusic"];
    if !known.contains(&platform.as_str()) {
        return Err(format!("未知音源: {platform}"));
    }
    // 必须至少填一个非空字段
    let cleaned: std::collections::HashMap<String, String> = fields
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| (k, v.trim().to_string()))
        .collect();
    if cleaned.is_empty() {
        return Err("请至少填写一项登录信息".into());
    }

    let cred = crate::download::PlatformCredential {
        platform,
        account: account.trim().to_string(),
        fields: cleaned,
    };
    state.credentials.save(cred)?;
    Ok(state.credentials.all_status())
}

#[tauri::command]
pub fn credential_clear(
    state: State<'_, AppState>,
    platform: String,
) -> Vec<crate::download::CredentialStatus> {
    state.credentials.clear(&platform);
    state.credentials.all_status()
}

// ---------------------------------------------------------------- 嗅探规则
//
// 设计口径（2026-12-14 用户拍板）：**这不是给普通用户的功能**，而是
// 「平台接口改版时的应急开关」。所以：
//
// 1. **默认视图是诊断**（端点清单 + 一键测试），JSON 编辑器收进「高级」
// 2. **保存前强制实测** —— 测不通就不让保存，把「改错了」挡在写盘之前
// 3. 端点清单只列关键端点，少列一个就少一个误改入口

/// 当前的规则三元组：生效值 / 用户覆盖原文 / 内置默认。
/// 前端设置页据此展示、对比、恢复默认。
#[tauri::command]
pub fn sniffer_rules_get() -> serde_json::Value {
    let user_text = crate::download::rules::user_rules_text();
    let valid = if user_text.trim().is_empty() {
        true
    } else {
        crate::download::rules::validate_and_merge(&user_text).is_ok()
    };
    serde_json::json!({
        "effective": crate::download::rules::effective(),
        "userText": user_text,
        "default": crate::download::rules::default_rules(),
        "valid": valid,
    })
}

/// 端点清单（诊断视图的数据源）。
///
/// **只返回端点元信息，不返回整份规则 JSON** —— 前端默认不碰 JSON，
/// 也就没有「改错一个字符导致搜索全挂」的入口。
#[tauri::command]
pub fn sniffer_endpoints() -> serde_json::Value {
    let list: Vec<serde_json::Value> = crate::download::rules::endpoint_catalog_current()
        .into_iter()
        .map(|e| {
            serde_json::json!({
                "platform": e.platform,
                "platformLabel": e.platform_label,
                "name": e.name,
                "kind": e.kind.as_str(),
                "kindLabel": e.kind.label(),
                "testable": e.kind.testable(),
                "value": e.value,
                "defaultValue": e.default_value,
                "overridden": e.overridden,
            })
        })
        .collect();
    serde_json::json!({ "endpoints": list })
}

/// 校验规则文本（保存前预检，不写盘）。
#[tauri::command]
pub fn sniffer_rules_validate(json: String) -> serde_json::Value {
    match crate::download::rules::validate_and_merge(&json) {
        Ok(_) => serde_json::json!({ "ok": true, "errors": [] }),
        Err(e) => serde_json::json!({ "ok": false, "errors": [e] }),
    }
}

/// 保存规则：**先校验语法，再实测连通性，都过了才写盘**。
///
/// 🔴 `require_connectivity = true` 时会用 `probe_keyword` 真跑一次搜索。
/// 实测不通就拒绝保存并返回原因 —— 这是「稳定优先」的体现：
/// 宁可让用户改不了，也不能让他把软件改到搜不出歌。
///
/// 放行条件（任一即可）：
/// - 至少一个平台的 search 端点能返回结果
/// - 或者 `require_connectivity = false`（高级用户明确跳过）
///
/// 注意实测走的是**当前生效规则**（还没写盘），所以这里要用待保存的规则
/// 临时构造一次搜索，不能直接调全局 `search_all_with`（那读的是旧规则）。
#[tauri::command]
pub async fn sniffer_rules_set(
    json: String,
    require_connectivity: Option<bool>,
    probe_keyword: Option<String>,
) -> Result<bool, String> {
    // ---- 第一道：语法 + 白名单 + Cookie 泄露
    crate::download::rules::validate_and_merge(&json)?;

    // ---- 第二道：实测（默认开启）
    let must_test = require_connectivity.unwrap_or(true);
    if must_test {
        let keyword = probe_keyword
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "周杰伦".to_string());
        let probe_json = json.clone();
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            crate::download::rules::probe_rules_text(&probe_json, &keyword)
        })
        .await
        .map_err(|e| format!("连通性测试任务异常: {e}"))?;

        match outcome {
            Ok(report) => {
                crate::logger::log(&format!("嗅探规则：保存前实测通过 —— {}", report.summary()));
            }
            Err(reason) => {
                crate::logger::log(&format!("嗅探规则：保存前实测未通过 —— {reason}"));
                return Err(reason);
            }
        }
    }

    // ---- 第三道：写盘 + 热重载
    crate::download::rules::save_user_rules(&json)?;
    Ok(true)
}

/// 恢复内置默认（删除用户覆盖文件 + 热重载）。
#[tauri::command]
pub fn sniffer_rules_reset() -> bool {
    crate::download::rules::reset_user_rules();
    true
}

/// 一键诊断：并发测三个平台，返回**分层结论**。
///
/// ## 为什么要分层
///
/// 用户遇到「下载不了」时，真正的原因分布是：
///
/// | 原因 | 占比 | 该引导用户做什么 |
/// |---|---|---|
/// | 没登录 / 需要会员 | 绝大多数 | 去「账号」页填 Cookie |
/// | 这首歌该平台没版权 | 少数 | 换一个平台 |
/// | 接口地址失效 | 极罕见 | 才算规则问题 |
///
/// 如果只回一句「没拿到结果」，用户会以为是软件坏了；
/// 如果直接说「改规则」，那是在引导用户做几乎没用的事。
///
/// 所以这里先跑**搜索层**（不需要登录就能通）：
/// - 搜索通 → 地址没问题 → 结论指向「登录 / 会员 / 版权」
/// - 搜索不通 → 才可能是「接口地址失效」→ 提示发报告给开发者
#[tauri::command]
pub async fn sniffer_diagnose(probe_keyword: Option<String>) -> serde_json::Value {
    let keyword = probe_keyword
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "周杰伦".to_string());

    let kw = keyword.clone();
    let handle = tauri::async_runtime::spawn_blocking(move || {
        crate::download::search::search_all_with(&kw, Quality::Lossless, 3, &[])
    });

    let resp = match handle.await {
        Ok(r) => r,
        Err(e) => {
            return serde_json::json!({
                "keyword": keyword,
                "layer": "error",
                "verdict": format!("诊断任务异常: {e}"),
                "hint": "请把这份报告发给开发者。",
                "platforms": [],
                "report": format!("诊断任务异常: {e}"),
            });
        }
    };

    let mut platforms = Vec::new();
    let mut ok_count = 0usize;
    let mut empty_count = 0usize;
    let mut fail_count = 0usize;

    for s in &resp.sources {
        use crate::download::types::SourceState;
        let (state_str, state_label) = match s.state {
            SourceState::Ok => ("ok", "搜索正常"),
            SourceState::Empty => ("empty", "接口通了但没搜到"),
            SourceState::Timeout => ("timeout", "超时"),
            SourceState::Error => ("error", "请求失败"),
        };
        match s.state {
            SourceState::Ok if s.count > 0 => ok_count += 1,
            SourceState::Ok | SourceState::Empty => empty_count += 1,
            _ => fail_count += 1,
        }
        platforms.push(serde_json::json!({
            "sourceId": s.source_id,
            "sourceName": s.source_name,
            "state": state_str,
            "stateLabel": state_label,
            "count": s.count,
            "elapsedMs": s.elapsed_ms,
            "message": s.message,
        }));
    }

    // ---- 分层判定
    let (layer, verdict, hint) = if ok_count > 0 {
        (
            "search-ok",
            "接口地址正常，搜索能拿到结果。".to_string(),
            "如果下载拿不到音频，通常是：① 没登录（多数歌曲需要 Cookie）\
             ② 这首歌需要会员 ③ 该平台没有这首歌的版权。\
             请到「账号」页填写 Cookie 后再试。"
                .to_string(),
        )
    } else if empty_count > 0 {
        (
            "search-empty",
            "接口地址正常（能连上），但这个词没搜到结果。".to_string(),
            "换一个更常见的歌手名（比如「周杰伦」「邓丽君」）再试一次。\
             如果换词后仍然搜不到，才可能是接口字段变了。"
                .to_string(),
        )
    } else {
        (
            "search-fail",
            "所有平台都连不上，可能是接口地址失效或网络问题。".to_string(),
            "先确认网络能正常访问这些音乐平台。若网络正常仍全部失败，\
             请复制下面的诊断报告发给开发者。"
                .to_string(),
        )
    };

    let report = format!(
        "Aurora Music 诊断报告\n关键词: {}\n分层: {}\n结论: {}\n\n{}\n\n用时 {} ms",
        keyword,
        layer,
        verdict,
        platforms
            .iter()
            .map(|p| format!(
                "  {} | {} | {} 条 | {} ms{}",
                p["sourceId"].as_str().unwrap_or("?"),
                p["stateLabel"].as_str().unwrap_or("?"),
                p["count"].as_u64().unwrap_or(0),
                p["elapsedMs"].as_u64().unwrap_or(0),
                p["message"]
                    .as_str()
                    .filter(|m| !m.is_empty())
                    .map(|m| format!(" | {m}"))
                    .unwrap_or_default()
            ))
            .collect::<Vec<_>>()
            .join("\n"),
        resp.elapsed_ms
    );

    serde_json::json!({
        "keyword": keyword,
        "layer": layer,
        "verdict": verdict,
        "hint": hint,
        "platforms": platforms,
        "report": report,
        "okCount": ok_count,
        "emptyCount": empty_count,
        "failCount": fail_count,
    })
}

/// 用给定关键词实测一次某平台的探测，返回诊断文本。
/// 让用户在改完规则后能立刻验证"规则生效了没有"。
#[tauri::command]
pub async fn sniffer_rules_test(platform: String, probe: String) -> String {
    // 真正执行放到 spawn_blocking，避免阻塞 webview IPC
    tauri::async_runtime::spawn_blocking(move || {
        let resp = crate::download::search::search_all_with(&probe, Quality::Lossless, 5, &[]);
        let rows: Vec<String> = resp
            .results
            .iter()
            .filter(|r| r.source_id == platform)
            .take(5)
            .map(|r| {
                format!(
                    "{} | 探测={} | 档位={:?} | 实际={:?}",
                    r.title, r.qualities_probed, r.available_qualities, r.effective_quality
                )
            })
            .collect();
        if rows.is_empty() {
            format!("[{platform}] 没有拿到结果。检查规则里的 search endpoint 和字段映射。")
        } else {
            format!("[{platform}] 共 {} 条：\n{}", rows.len(), rows.join("\n"))
        }
    })
    .await
    .unwrap_or_else(|e| format!("探测任务异常: {e}"))
}

// ---------------------------------------------------------------- 版本检查（L2）

/// 检查是否有新版本（供设置页手动点「检查更新」或 AU 弹窗手动刷新按钮调用）。
///
/// 统一走 `updatecache::run_manual_check()`（`CheckMode::Manual`）：
/// - 强制不带 `If-None-Match` 取最新完整响应，20 秒防连点 + 在飞请求串行合并 + 限流退避；
/// - 检测到新版本时直接复用响应里的完整说明写本地缓存（0 额外 tag 请求），再广播事件；
/// - 失败返回 `check: "failed"`，本地缓存与已知待升级信息保持不变。
#[tauri::command]
pub async fn update_check(app: tauri::AppHandle) -> serde_json::Value {
    let o = tauri::async_runtime::spawn_blocking(|| {
        crate::download::updatecache::run_manual_check()
    })
    .await;
    match o {
        Ok(o) => {
            crate::download::updatecache::emit_outcome(&app, &o);
            crate::download::updatecache::manual_result_json(&o)
        }
        Err(e) => update_result_json(crate::download::updatecheck::CheckResult::Failed(format!(
            "版本检查任务异常退出: {e}"
        ))),
    }
}

/// 读取更新说明本地缓存快照（纯内存/本地数据，**绝不发起网络请求**，供打开 AU 弹窗与初始化用）。
#[tauri::command]
pub fn get_update_notes_cache() -> serde_json::Value {
    crate::download::updatecache::local_snapshot()
}

/// 当前版本号（前端展示用）
#[tauri::command]
pub fn app_version() -> String {
    crate::download::updatecheck::CURRENT_VERSION.to_string()
}

/// 软件内下载新版本安装包（只下载、不安装、不重启；用户手动运行）。
///
/// - url 只允许 GitHub release 资产（https），防被当成任意下载器；
/// - 落盘到 `<数据目录>/updates/`，文件名取 URL 最后一段（只保留安全字符）；
/// - 支持断点续传（复用 `download_to_file_with_ua`）；
/// - 返回最终文件路径（前端显示"已下载，点击打开所在文件夹"）。
static UPDATE_DL_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[tauri::command]
pub fn update_cancel_download() {
    UPDATE_DL_CANCEL.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[tauri::command]
pub async fn update_download(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    url: String,
    file_name: Option<String>,
    sha256: Option<String>,
) -> Result<serde_json::Value, String> {
    use crate::download::updatecheck as uc;
    // 精确解析 scheme / host / path，杜绝 `evil.example/?x=github.com/...` 子串绕过
    if !uc::is_official_release_url(&url) {
        return Err("只允许下载本仓库（github.com/wunian-dev/aurora-music）的 Release 资产".into());
    }
    let expect_sha_in = sha256.unwrap_or_default().trim().trim_start_matches("sha256:").to_ascii_lowercase();
    if !expect_sha_in.is_empty() && !uc::is_valid_sha256(&expect_sha_in) {
        return Err("SHA-256 格式非法（应为 64 位十六进制）".into());
    }
    let name = {
        let explicit = file_name
            .as_deref()
            .map(uc::sanitize_asset_file_name)
            .unwrap_or_default();
        let from_url = uc::url_asset_file_name(&url);
        let candidate = if explicit.is_empty() { from_url } else { explicit };
        if candidate.is_empty() || candidate == ".exe" || candidate.contains("..") {
            return Err("无法从链接或参数中确定安全的安装包文件名".into());
        }
        candidate
    };
    UPDATE_DL_CANCEL.store(false, std::sync::atomic::Ordering::SeqCst);

    let data_dir = state.dir.clone();
    // 下载候选地址：GitHub 直链 + 国内镜像（gh-proxy 系列）。镜像仅在具备 64 位 SHA-256 时启用。
    // 背景：国内直连 github.com/releases/download 常见超时/502（沙箱实测也是 502）。
    let mut candidates: Vec<String> = vec![url.clone()];
    for mirror in [
        "https://gh-proxy.org/",
        "https://ghproxy.net/",
        "https://gh-fast.5201314.xyz/",
    ] {
        candidates.push(format!("{mirror}{url}"));
    }
    let app_for_emit = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let dir = data_dir.join("updates");
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败: {e}"))?;
        let path = dir.join(&name);
        let client = crate::download::http::client().map_err(|e| e.message())?;
        let mut expect_sha = expect_sha_in;
        if expect_sha.is_empty() {
            if let Some(found) = uc::fetch_asset_sha256(&client, &url) {
                crate::logger::log("[更新] 通过 GitHub API 补查到安装包 SHA-256");
                expect_sha = found;
            }
        }
        // 进度事件节流：最多每 150ms 发一次 `update-download-progress`
        let mut last_emit = std::time::Instant::now() - std::time::Duration::from_millis(200);
        let mut last_err = String::new();
        for (idx, cand) in candidates.iter().enumerate() {
            let is_mirror = idx > 0;
            if is_mirror && !uc::is_valid_sha256(&expect_sha) {
                crate::logger::log("[更新] 无可靠 SHA-256，跳过第三方镜像，只使用 GitHub 官方直链");
                break;
            }
            if UPDATE_DL_CANCEL.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("已取消下载".into());
            }
            crate::logger::log(&format!(
                "[更新] 尝试下载源 {}: {}",
                if is_mirror { "镜像" } else { "直链" },
                cand
            ));
            // 换源时清掉上次的残片：镜像/直链的重定向不同，Range 续传可能接不上
            let mut same_source_attempt = 0;
            let mut skip_this = false;
            while same_source_attempt < 3 && !skip_this {
                if UPDATE_DL_CANCEL.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err("已取消下载".into());
                }
                same_source_attempt += 1;
                if same_source_attempt == 1 && idx > 0 {
                    let _ = std::fs::remove_file(&path);
                }
                match crate::download::http::download_to_file_with_ua(
                    &client,
                    cand,
                    "https://github.com/",
                    "",
                    &path,
                    |done, total| {
                        if last_emit.elapsed().as_millis() >= 150 || (total > 0 && done >= total) {
                            last_emit = std::time::Instant::now();
                            use tauri::Emitter;
                            let _ = app_for_emit.emit(
                                "update-download-progress",
                                serde_json::json!({ "done": done, "total": total, "percent": if total > 0 { (done as f64 / total as f64 * 100.0).round() } else { 0.0 } }),
                            );
                        }
                    },
                    || UPDATE_DL_CANCEL.load(std::sync::atomic::Ordering::SeqCst),
                ) {
                    Ok(_) => {
                        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                        // 至少要 >1MB 且是 PE（MZ 头），防止镜像返回 HTML/JSON 错误页
                        if size < 1_000_000 || !looks_like_exe(&path) {
                            last_err = format!("下载内容不是有效安装包（{size} bytes）");
                            crate::logger::log(&format!("[更新] {last_err}，换下一个源"));
                            skip_this = true;
                            continue;
                        }
                        // SHA-256 校验（GitHub asset digest）。不匹配就删文件换下一个源。
                        if !expect_sha.is_empty() {
                            match sha256_file(&path) {
                                Ok(actual) if actual.eq_ignore_ascii_case(&expect_sha) => {}
                                Ok(actual) => {
                                    last_err = format!(
                                        "安装包校验失败（期望 {}… 实际 {}…），已丢弃",
                                        &expect_sha[..expect_sha.len().min(12)],
                                        &actual[..actual.len().min(12)]
                                    );
                                    crate::logger::log(&format!("[更新] {last_err}，换下一个源"));
                                    let _ = std::fs::remove_file(&path);
                                    skip_this = true;
                                    continue;
                                }
                                Err(e) => {
                                    last_err = format!("校验失败: {e}");
                                    skip_this = true;
                                    continue;
                                }
                            }
                        }
                        crate::logger::log(&format!(
                            "[更新] 安装包已下载并校验通过: {} ({size} bytes, 来源={})",
                            path.display(),
                            if is_mirror { "镜像" } else { "直链" }
                        ));
                        return Ok(serde_json::json!({
                            "path": path.to_string_lossy().to_string(),
                            "fileName": name,
                            "size": size,
                            "source": if is_mirror { "mirror" } else { "github" },
                        }));
                    }
                    Err(e) => {
                        if UPDATE_DL_CANCEL.load(std::sync::atomic::Ordering::SeqCst) {
                            return Err("已取消下载".into());
                        }
                        last_err = e.message();
                        crate::logger::log(&format!(
                            "[更新] 源{} 第 {same_source_attempt} 次失败: {last_err}",
                            if is_mirror { "（镜像）" } else { "（直链）" }
                        ));
                    }
                }
            }
        }
        Err(format!("下载失败（直链与镜像均不可用）: {last_err}"))
    })
    .await
    .map_err(|e| format!("更新下载任务异常: {e}"))?
}

/// 启动已下载的更新安装程序（等价于用户去资源管理器双击它）。
/// 只允许启动 `<数据目录>/updates/` 下的 exe；不静默参数、不自动退出程序、不等待返回。
#[tauri::command]
pub async fn update_install(app: tauri::AppHandle, path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || update_install_blocking(&app, &path))
        .await
        .map_err(|e| format!("安装任务异常退出: {e}"))?
}

fn update_install_blocking(app: &tauri::AppHandle, path: &str) -> Result<(), String> {
    use tauri::Manager;
    let state = app.state::<AppState>();
    let p = std::path::Path::new(&path);
    if !p.is_file() {
        return Err("安装包文件不存在，请重新下载".into());
    }
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext != "exe" {
        return Err("只能启动 .exe 安装包".into());
    }
    // 只允许 updates 目录（用规范化路径防 .. 穿越）
    let updates_dir = state.dir.join("updates");
    let canon_file = std::fs::canonicalize(p).map_err(|e| format!("定位安装包失败: {e}"))?;
    let canon_dir = std::fs::canonicalize(&updates_dir).map_err(|e| format!("定位更新目录失败: {e}"))?;
    if !canon_file.starts_with(&canon_dir) {
        return Err("只允许启动更新目录下的安装包".into());
    }
    let win_path = canon_file.to_string_lossy().to_string();
    crate::logger::log(&format!("[更新] 启动安装程序: {win_path}"));

    #[cfg(target_os = "windows")]
    {
        // 直接启动已 canonicalize 且限定在 updates 目录内的 exe，不经 cmd.exe（无引号/& 解析问题）
        std::process::Command::new(&win_path)
            .spawn()
            .map(|_| {
                // 安装器需要覆盖当前正在运行的 exe：启动安装器后立即走前端 flush 再退出流程
                crate::shutdown::request_flush_then_quit(app, "update-install");
            })
            .map_err(|e| format!("启动安装程序失败: {e}"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win_path;
        Err("仅支持 Windows".into())
    }
}

/// 计算文件 SHA-256（hex 小写），用已有依赖 ring（不新增 crate）
fn sha256_file(path: &std::path::Path) -> Result<String, String> {
    use ring::digest::{Context, SHA256};
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut ctx = Context::new(&SHA256);
    let mut buf = vec![0u8; 256 * 1024];
    use std::io::Read;
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let out = ctx.finish();
    Ok(out.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// 粗校验：文件头是 MZ（Windows PE 可执行）。
fn looks_like_exe(path: &std::path::Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut b = [0u8; 2];
    use std::io::Read;
    if f.read_exact(&mut b).is_err() {
        return false;
    }
    &b == b"MZ"
}

// ---------------------------------------------------------------- 在线收听（边下边播 · 本地缓存）

/// 在线收听：预检（真能播）→ 缓存到本地 → 入库。
/// 失败不入列；已有在线歌/本地下载版直接返回对应歌。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // Tauri IPC 参数列表对应前端字段
pub async fn online_add(
    app: tauri::AppHandle,
    source_id: String,
    track_id: String,
    title: String,
    artist: String,
    album: String,
    cover_url: Option<String>,
    duration_secs: Option<u64>,
) -> serde_json::Value {
    let cover = cover_url.unwrap_or_default();
    let dur = duration_secs.unwrap_or(0);
    let res = tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager;
        let state = app.state::<AppState>();
        let v = crate::online::online_add_via_dir(&source_id, &track_id, &title, &artist, &album, &cover, dur, &state);
        // 缓存就绪（already/added）后广播快照刷新，让列表里「未缓存置灰标记」立即消失
        if matches!(v.get("kind").and_then(|k| k.as_str()), Some("already" | "added")) {
            let _ = app.emit("library-changed", ());
        }
        v
    })
    .await;
    match res {
        Ok(v) => v,
        Err(e) => serde_json::json!({ "kind": "failed", "message": format!("任务异常: {e}") }),
    }
}

/// 清理所有在线缓存（删除缓存文件 + 在线歌记录）
#[tauri::command]
pub async fn online_clear_cache(app: AppHandle) -> serde_json::Value {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let r = crate::online::clear_cache(&state);
        // 广播刷新曲库快照：让各窗口列表里未缓存在线歌的置灰「缺失」标记立即生效
        let _ = app.emit("library-changed", ());
        r
    })
    .await
    .unwrap_or_else(|e| serde_json::json!({ "removed": 0, "removedSongs": 0, "error": format!("{e}") }))
}

/// 在线缓存占用
#[tauri::command]
pub fn online_cache_stats(state: State<'_, AppState>) -> serde_json::Value {
    crate::online::cache_stats(&state)
}

/// 在线歌补全（再次播放时调用）：缺封面就拉封面、缺歌词就拉歌词；本地歌不处理。
#[tauri::command]
pub async fn online_repair(
    app: tauri::AppHandle,
    song_id: String,
) -> serde_json::Value {
    let res = tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager;
        let state = app.state::<AppState>();
        crate::online::repair_online(&state, &song_id)
    })
    .await;
    res.unwrap_or_else(|e| serde_json::json!({ "ok": false, "cover": false, "lyric": false, "message": format!("任务异常: {e}") }))
}

/// 删除单首在线歌（移除记录 + 删缓存文件）
#[tauri::command]
pub async fn online_remove(app: AppHandle, song_id: String) -> Result<Snapshot, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut path: Option<String> = None;
        state.write(|d| {
            if let Some(s) = d.songs.iter().find(|s| s.id == song_id) {
                if s.online.is_some() {
                    path = Some(s.filepath.clone());
                }
            }
            d.songs.retain(|s| !(s.id == song_id && s.online.is_some()));
            // 同步剔除自建歌单里的该 id，避免留下悬空引用导致歌单计数虚高
            for pl in &mut d.playlists {
                pl.song_ids.retain(|id| id != &song_id);
            }
        });
        if let Some(p) = path {
            if !p.is_empty() {
                let loaded = crate::native_playback::loaded_path()
                    .map(|lp| lp.eq_ignore_ascii_case(&p))
                    .unwrap_or(false);
                if loaded {
                    // 与本地删除一致：先立即暂停当前装载，避免边播边删缓存句柄
                    let _ = crate::native_playback::pause_nowait();
                }
                crate::online::remove_cache_files(&p);
            }
        }
        state.save_library();
        Ok(state.snapshot())
    })
    .await
    .map_err(|e| format!("删除在线歌任务异常: {e}"))?
}

/// 把检查结果转成前端 JSON。
pub fn update_result_json(r: crate::download::updatecheck::CheckResult) -> serde_json::Value {
    use crate::download::updatecheck::CheckResult;
    match r {
        CheckResult::Update {
            latest,
            current,
            url,
            notes,
            notes_full,
            published,
            setup_url,
            portable_url,
            setup_sha256,
            portable_sha256,
        } => serde_json::json!({
            "check": "update",
            "latest": latest,
            "current": current,
            "url": url,
            "notes": notes,
            "notesFull": notes_full,
            "published": published,
            "setupUrl": setup_url,
            "portableUrl": portable_url,
            "setupSha256": setup_sha256,
            "portableSha256": portable_sha256,
        }),
        CheckResult::UpToDate => serde_json::json!({
            "check": "up-to-date",
            "current": crate::download::updatecheck::CURRENT_VERSION,
        }),
        CheckResult::Failed(e) => serde_json::json!({
            "check": "failed",
            "message": e,
        }),
    }
}

/// 按当前署名规则**重新解析**文件名里的歌名/艺术家。
///
/// 用于修复历史数据：早期版本把 `歌名-五年.mp3` 拆成了
/// 「标题=五年 / 艺术家=歌名」，这条命令按新规则重算一遍。
///
/// 只处理「文件名能解析出歌名」的曲目；解析不出就保留原值，
/// 不做盲目互换（互换对 `从未爱过（对唱版）-五年` 这种会出错）。
///
/// 界面上没有入口（署名设置项已移除），保留它是因为：
/// 以后改了文件名规则、或用户手工整理了文件后，可能需要重新对齐一次。
/// 需要时从 devtools 调 `window.__TAURI__.core.invoke("reparse_titles")`。
#[tauri::command]
pub fn reparse_titles(state: State<'_, AppState>) -> Snapshot {
    let mut changed = 0usize;

    state.write(|d| {
        for song in d.songs.iter_mut() {
            let path = std::path::Path::new(&song.filepath);
            let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            let (artist, title) = audio_meta::split_artist_title(&stem);
            if title.is_empty() {
                continue;
            }
            // 只在「新结果与旧值不同」时才写，避免无意义改动
            if song.title != title || song.artist != artist {
                crate::logger::log(&format!(
                    "[reparse] {}: ({} / {}) → ({} / {})",
                    stem, song.title, song.artist, title, artist
                ));
                song.title = title;
                song.artist = artist;
                changed += 1;
            }
        }
    });

    if changed > 0 {
        state.save_library();
        crate::logger::log(&format!("[reparse] 共修正 {changed} 首"));
    }
    state.snapshot()
}

// ---------------------------------------------------------------- 删除本地文件

/// 删除本地文件（进回收站）。
///
/// 🔴 与 `remove_songs` 是两个完全不同的动作：
///   - `remove_songs`：只从音乐库索引里移出，文件还在磁盘上
///   - 本命令：把文件送进**回收站**，然后才移出索引
///
/// 五道放行 + 逐条判定在 `local_delete::precheck` 里，任一条不通过就只清索引、
/// 不动文件，并把原因逐条回给前端（结果面板要显示）。
#[tauri::command]
pub async fn delete_local_files(app: AppHandle, ids: Vec<String>) -> crate::local_delete::DeleteReport {
    let handle = app.clone();
    let total_req = ids.len();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        delete_local_files_inner(&state, &ids)
    })
    .await;

    let _ = app.emit("library-changed", ());
    result.unwrap_or_else(|e| {
        crate::logger::log(&format!("[delete] 后台任务失败: {e}"));
        crate::local_delete::DeleteReport {
            trashed: 0,
            missing: 0,
            skipped: total_req,
            items: Vec::new(),
            trashed_lyrics: 0,
        }
    })
}

/// `delete_local_files` 的可单测主体（不依赖 AppHandle）。
/// 本地音频成功移入回收站（或本就不存在需清理索引）后，把其**绑定歌词**（同目录同名 .lrc/.srt
/// 及同目录下 `lrc_path` 关联的歌词）一并移入回收站，避免网上下载的歌删后残留歌词越积越多。
pub(crate) fn delete_local_files_inner(
    state: &AppState,
    ids: &[String],
) -> crate::local_delete::DeleteReport {
    {
        // 把目标和导入目录一次性取出，后面不再持锁。
        // 同时记下哪些是「在线歌」：它们的 filepath 是 stream/ 缓存文件，
        // 删除要直接清缓存（不进回收站、不走 precheck）。另存一份 lrc 路径。
        let mut online_lrc: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut local_lrc: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let targets: Vec<crate::local_delete::Target> = state.read(|d| {
            d.songs
                .iter()
                .filter(|s| ids.contains(&s.id))
                .map(|s| {
                    if !s.lrc_path.is_empty() {
                        if s.online.is_some() {
                            online_lrc.insert(s.id.clone(), s.lrc_path.clone());
                        } else {
                            local_lrc.insert(s.id.clone(), s.lrc_path.clone());
                        }
                    }
                    crate::local_delete::Target {
                        id: s.id.clone(),
                        path: s.filepath.clone(),
                        duration: s.duration,
                        online: s.online.is_some(),
                    }
                })
                .collect()
        });
        let imported: Vec<String> = state
            .get_setting("importedFolders")
            .and_then(|v| v.as_array().cloned())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();

        let playing_path = crate::native_playback::loaded_path().unwrap_or_default();
        let playing = crate::native_playback::is_playing();

        let mut items: Vec<crate::local_delete::DeleteItem> = Vec::new();
        let mut trashed = 0usize;
        let mut missing = 0usize;
        // 本地歌中已成功处理（音频进回收站或本来就不存在）的曲目：(音频路径, 绑定 lrc_path)，稍后统一连带清歌词
        let mut lrc_cleanup: Vec<(String, String)> = Vec::new();

        for t in &targets {
            // ① 在播文件：先暂停引擎释放句柄，然后照删（不再拒绝）
            let is_playing_file = !playing_path.is_empty()
                && t.path.eq_ignore_ascii_case(&playing_path);
            if is_playing_file {
                let _ = crate::native_playback::pause_nowait();
                crate::logger::log(&format!("[delete] 在播文件，先暂停再删: {}", t.path));
            }

            // ── 在线歌：filepath 是 stream/ 缓存文件 → 直接清缓存，不进回收站 ──
            if t.online {
                let existed = std::path::Path::new(&t.path).is_file();
                crate::online::remove_cache_files(&t.path);
                if let Some(lrc) = online_lrc.get(&t.id) {
                    let _ = std::fs::remove_file(lrc);
                }
                if existed {
                    trashed += 1;
                } else {
                    missing += 1;
                }
                crate::logger::log(&format!(
                    "[delete] 在线歌清缓存 {} → {}",
                    t.id, t.path
                ));
                items.push(crate::local_delete::DeleteItem {
                    id: t.id.clone(),
                    path: t.path.clone(),
                    ok: true,
                    reason: if existed { "已清除本地缓存".into() } else { "缓存本来就不存在，已清理索引".into() },
                    warnings: Vec::new(),
                });
                continue;
            }

            match crate::local_delete::precheck(t, &imported, &playing_path, playing) {
                Err(reason) => {
                    // 只有「路径根本不是文件」会走到这里
                    crate::logger::log(&format!("[delete] 跳过 {}: {}", t.path, reason));
                    items.push(crate::local_delete::DeleteItem {
                        id: t.id.clone(),
                        path: t.path.clone(),
                        ok: false,
                        reason,
                        warnings: Vec::new(),
                    });
                }
                Ok(mut warnings) => {
                    // ②③④ 已放宽为软提示：照删，但把原因带回去给用户看
                    if is_playing_file {
                        warnings.insert(0, "删除的是正在播放的文件，已自动暂停".into());
                    }
                    match crate::local_delete::trash(&t.path) {
                        Ok(true) => {
                            trashed += 1;
                            lrc_cleanup.push((
                                t.path.clone(),
                                local_lrc.get(&t.id).cloned().unwrap_or_default(),
                            ));
                            crate::logger::log(&format!("[delete] 已进回收站 {}", t.path));
                            items.push(crate::local_delete::DeleteItem {
                                id: t.id.clone(),
                                path: t.path.clone(),
                                ok: true,
                                reason: "已移入回收站".into(),
                                warnings,
                            });
                        }
                        Ok(false) => {
                            missing += 1;
                            // 音频已被外部删掉但歌词可能残留在目录里 → 同样纳入孤儿歌词清理
                            lrc_cleanup.push((
                                t.path.clone(),
                                local_lrc.get(&t.id).cloned().unwrap_or_default(),
                            ));
                            items.push(crate::local_delete::DeleteItem {
                                id: t.id.clone(),
                                path: t.path.clone(),
                                ok: true,
                                reason: "文件本来就不存在，已清理索引与残留歌词".into(),
                                warnings,
                            });
                        }
                        Err(reason) => {
                            // ⑤ 回收站失败是硬失败：绝不降级成永久删除
                            crate::logger::log(&format!("[delete] 失败 {}: {}", t.path, reason));
                            items.push(crate::local_delete::DeleteItem {
                                id: t.id.clone(),
                                path: t.path.clone(),
                                ok: false,
                                reason,
                                warnings,
                            });
                        }
                    }
                }
            }
        }

        // 只有确实删掉（或本来就是幽灵记录）的才移出索引；
        // 被拦下的保持原样，用户能在列表里看到并处理。
        let removed: Vec<String> = items
            .iter()
            .filter(|i| i.ok)
            .map(|i| i.id.clone())
            .collect();
        if !removed.is_empty() {
            let set: std::collections::HashSet<String> = removed.into_iter().collect();
            state.write(|d| {
                d.songs.retain(|s| !set.contains(&s.id));
                for pl in &mut d.playlists {
                    pl.song_ids.retain(|id| !set.contains(id));
                }
            });
            state.save_library();
        }

        // 连带删除绑定歌词（在索引移除之后执行，此时库里剩下的都是「保留歌曲」，可直接用于共享保护判定）。
        // 同样走回收站（绝不永久删除）；单个歌词失败只记日志，不回滚已删除的音频。
        let mut trashed_lyrics = 0usize;
        if !lrc_cleanup.is_empty() {
            let kept_songs: Vec<(String, String)> = state.read(|d| {
                d.songs
                    .iter()
                    .map(|s| (s.filepath.clone(), s.lrc_path.clone()))
                    .collect()
            });
            for (audio_p, bound_lrc) in &lrc_cleanup {
                let lyrics = crate::local_delete::collect_bound_lyrics(
                    Path::new(audio_p),
                    bound_lrc,
                    &kept_songs,
                );
                for lp in lyrics {
                    let lps = lp.to_string_lossy().to_string();
                    match crate::local_delete::trash(&lps) {
                        Ok(true) => {
                            trashed_lyrics += 1;
                            crate::logger::log(&format!(
                                "[delete] 随音频连带删除歌词已进回收站: {lps}"
                            ));
                        }
                        Ok(false) => {}
                        Err(e) => {
                            crate::logger::log(&format!(
                                "[delete] 连带清理歌词进回收站失败（不影响已删除音频）{lps}: {e}"
                            ));
                        }
                    }
                }
            }
        }

        let skipped = items.iter().filter(|i| !i.ok).count();
        crate::local_delete::DeleteReport {
            trashed,
            missing,
            skipped,
            items,
            trashed_lyrics,
        }
    }
}

// ---------------------------------------------------------------- 曲库体检

/// 体检概览：各维度计数（重复维度会把明细一并带回来，因为算它最贵）。
#[tauri::command]
pub async fn health_scan(app: AppHandle) -> Result<crate::library_health::HealthOverview, String> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let songs = state.read(|d| d.songs.clone());
        crate::library_health::scan_overview(&songs)
    })
    .await
    .map_err(|e| {
        crate::logger::log(&format!("[health] 扫描失败: {e}"));
        format!("体检扫描失败: {e}")
    })
}

/// 某个维度的完整明细。点开维度时才调用 —— 全量预扫太慢。
#[tauri::command]
pub async fn health_detail(app: AppHandle, dim: String) -> crate::library_health::DimensionResult {
    let handle = app.clone();
    let fallback_dim = dim.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let songs = state.read(|d| d.songs.clone());
        crate::library_health::detail(&dim, &songs)
    })
    .await
    .unwrap_or_else(|e| {
        crate::logger::log(&format!("[health] 明细失败: {e}"));
        crate::library_health::DimensionResult {
            key: fallback_dim.clone(),
            label: fallback_dim,
            count: 0,
            items: Vec::new(),
            ids: Vec::new(),
        }
    })
}

// ---------------------------------------------------------------- 听歌成就

/// 成就数据文件路径（独立于 settings.json / library.json —— 不污染设置选项）。
fn achievements_path(state: &State<'_, AppState>) -> std::path::PathBuf {
    state.dir.join("achievements.json")
}

/// 成就数据备份路径（每次写盘前把旧文件拷到这里，主文件缺失/损坏时据此恢复）
fn achievements_bak_path(state: &State<'_, AppState>) -> std::path::PathBuf {
    state.dir.join("achievements.json.bak")
}

/// 读成就数据。主文件不存在 / JSON 损坏时尝试从 `.bak` 恢复；
/// 两者都没有才返回 `{}`（调用方按"全新用户"处理）。
///
/// 🔴 以前这里在主文件缺失时直接返回 `{}`：一旦文件在某次异常中被删/损坏，
///    前端会把空数据当基底继续累计、20 秒后写回 → 历史成就被永久覆盖（用户实测清零）。
///    现在优先回退备份，尽量不丢历史数据。
#[tauri::command]
pub fn achievements_get(state: State<'_, AppState>) -> serde_json::Value {
    let path = achievements_path(&state);
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            return v;
        }
    }
    // 主文件读不到 / 损坏 → 尝试备份
    let bak = achievements_bak_path(&state);
    if let Ok(text) = std::fs::read_to_string(&bak) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            crate::logger::log("[成就] 主文件缺失/损坏，已从 .bak 恢复");
            return v;
        }
    }
    serde_json::json!({})
}

/// 写成就数据（整对象覆盖，原子写盘；写前把旧文件备份到 `.bak`）。
#[tauri::command]
pub async fn achievements_set(app: AppHandle, data: serde_json::Value) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let path = achievements_path(&state);
        let text = serde_json::to_string_pretty(&data).map_err(|e| format!("序列化失败：{e}"))?;
        // 只把**合法 JSON** 的旧主文件备份到 .bak；写主文件失败必须如实返回 Err
        crate::state::write_json_with_backup(&path, text.as_bytes())
            .map_err(|e| format!("成就写入失败：{e}"))
    })
    .await
    .map_err(|e| format!("成就写盘任务异常：{e}"))?
}

fn reset_achievements_files(dir: &Path) -> std::io::Result<()> {
    let path = dir.join("achievements.json");
    let bak = dir.join("achievements.json.bak");
    crate::state::write_atomic(&path, b"{}")?;
    // .bak 也同步写空：防止启动恢复逻辑把重置前的旧数据从 .bak 复活
    if let Err(e) = crate::state::write_atomic(&bak, b"{}") {
        crate::logger::log(&format!("[成就] 重置时同步清理 .bak 失败（主文件已重置）: {e}"));
    }
    Ok(())
}

/// 清空成就数据：主文件与 .bak **同时**原子写入空 JSON 对象 `{}`。
/// 绝不只删主文件留旧 .bak —— 否则一旦写盘前异常退出，启动时「主缺失从 .bak 恢复」会把已重置的旧成就复活。
#[tauri::command]
pub fn achievements_reset(state: State<'_, AppState>) -> Result<(), String> {
    reset_achievements_files(&state.dir).map_err(|e| format!("重置写入失败：{e}"))
}

/// 把文本原子写到指定路径（导出预设 JSON / 体检 CSV 用）。
/// 只允许 .json / .csv / .txt 扩展名，父目录必须已存在（路径由前端 save 对话框选择）。
#[tauri::command]
pub async fn write_text_file(path: String, content: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if content.len() > 20 * 1024 * 1024 {
            return Err("导出内容过大（超过 20MB）".into());
        }
        let p = std::path::Path::new(&path);
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !matches!(ext.as_str(), "json" | "csv" | "txt") {
            return Err("只允许导出 .json / .csv / .txt 文本文件".into());
        }
        if let Some(dir) = p.parent() {
            if !dir.is_dir() {
                return Err(format!("目录不存在：{}", dir.display()));
            }
        }
        if p.is_dir() {
            return Err("目标路径是一个文件夹".into());
        }
        // 原子写：先写同目录唯一 tmp 再 rename，失败不会把用户已有预设/CSV 截断成半截
        crate::state::write_atomic(p, content.as_bytes()).map_err(|e| format!("写入失败：{e}"))
    })
    .await
    .map_err(|e| format!("写文件任务异常退出: {e}"))?
}

/// 读取文本文件（自带 1MB 上限，防误选大文件卡死界面）。
#[tauri::command]
pub async fn read_text_file(path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let p = std::path::Path::new(&path);
        let meta = std::fs::metadata(p).map_err(|e| format!("读取失败：{e}"))?;
        if meta.len() > 1024 * 1024 {
            return Err("文件过大（超过 1MB）".into());
        }
        std::fs::read_to_string(p).map_err(|e| format!("读取失败：{e}"))
    })
    .await
    .map_err(|e| format!("读文件任务异常退出: {e}"))?
}

/// 读取本地图片为 `data:` URL（封面编辑用：选本地图片 → 裁切器显示）。
/// 10MB 上限；真正按文件头魔数嗅探 mime（并拒绝非图片文件）。
#[tauri::command]
pub async fn read_image_data_url(path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        use base64::Engine;
        let p = std::path::Path::new(&path);
        let meta = std::fs::metadata(p).map_err(|e| format!("读取失败：{e}"))?;
        if meta.len() > 10 * 1024 * 1024 {
            return Err("图片过大（超过 10MB）".into());
        }
        let bytes = std::fs::read(p).map_err(|e| format!("读取失败：{e}"))?;
        let mime = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            "image/jpeg"
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            "image/gif"
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            "image/webp"
        } else if bytes.starts_with(b"BM") {
            "image/bmp"
        } else {
            return Err("文件内容不是可识别的图片（仅支持 JPG / PNG / GIF / WebP / BMP）".into());
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(format!("data:{mime};base64,{b64}"))
    })
    .await
    .map_err(|e| format!("读图任务异常退出: {e}"))?
}

// ---------------------------------------------------------------- 批量改名

/// 预演批量改名：**只算不改**。
///
/// 前端拿到这张表后展示「原名 → 新名 + 状态」，用户确认后才调 `rename_apply`。
/// 冲突（目标已存在 / 批内撞名）在这里就判定，且**不会**自动加后缀或覆盖 ——
/// 用户明确要求"直接拒绝提醒"。
#[tauri::command]
pub async fn rename_plan(
    app: AppHandle,
    ids: Vec<String>,
    template: String,
) -> Vec<crate::rename::RenamePlanItem> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let tpl = match template.as_str() {
            "trackTitle" => crate::rename::NameTemplate::TrackTitle,
            "artistTitle" => crate::rename::NameTemplate::ArtistTitle,
            _ => crate::rename::NameTemplate::TitleOnly,
        };
        let state = handle.state::<AppState>();
        let songs = state.read(|d| d.songs.clone());
        crate::rename::plan_rename(&songs, &ids, tpl)
    })
    .await
    .unwrap_or_default()
}

/// 批量改名的返回：执行结果 + **改完之后的整个快照**。
///
/// 🔴 必须回快照，不能只回计数。
///    前端要靠它 `applySnapshot()` 才能让歌曲列表立刻显示新名字。
///    原来只回 `RenameOutcome`，前端拿不到任何新数据，
///    列表就停在旧名字上 —— 用户以为"改名没生效"。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameApplyResult {
    pub outcome: crate::rename::RenameOutcome,
    pub snapshot: crate::state::Snapshot,
}

/// 撤销改名的返回：无论全成功、部分成功或全失败（只要记录合法存在），都携带对齐后的快照，
/// 保证前端一定能拿到真实状态刷新，绝不会出现「磁盘改了一半、界面停在旧状态」。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameUndoReport {
    pub ok: usize,
    pub failed: usize,
    pub message: String,
    pub snapshot: crate::state::Snapshot,
}

/// 执行批量改名。返回执行结果 + 新快照，并把撤销记录写进设置（`renameUndo`）。
#[tauri::command]
pub async fn rename_apply(
    app: AppHandle,
    items: Vec<crate::rename::RenamePlanItem>,
) -> RenameApplyResult {
    tauri::async_runtime::spawn_blocking({
        let app = app.clone();
        move || {
            let state = app.state::<AppState>();
            let res = rename_apply_inner(&state, items);
            if res.outcome.renamed > 0 {
                let _ = app.emit("library-changed", ());
            }
            res
        }
    })
    .await
    .unwrap_or_else(|_| RenameApplyResult {
        outcome: crate::rename::RenameOutcome {
            renamed: 0,
            skipped: 0,
            failed: vec![("".into(), "改名任务异常退出".into())],
            moved: Vec::new(),
            lrc_moved: Vec::new(),
            index_lrc: Vec::new(),
        },
        snapshot: app.state::<AppState>().snapshot(),
    })
}

pub(crate) fn rename_apply_inner(
    state: &AppState,
    items: Vec<crate::rename::RenamePlanItem>,
) -> RenameApplyResult {
    {
        let songs = state.read(|d| d.songs.clone());
        let (outcome, undo) = crate::rename::apply_rename(&songs, &items);

        // 撤销记录：只留**最近一次**批量改名（用户要求"撤销上一次"）。
        if let Some(u) = undo {
            if let Ok(json) = serde_json::to_value(&u) {
                state.set_setting("renameUndo", json);
            }
        }

        // 🔴 只取磁盘上**实际**改名成功的条目（outcome.moved），
        // 并把它们的真实目标路径回写进条目副本，供标签与数据库使用。
        let succeeded_items: Vec<crate::rename::RenamePlanItem> = items
            .iter()
            .filter_map(|i| {
                let (_, real_new) = outcome
                    .moved
                    .iter()
                    .find(|(old, _)| old == &i.old_path)?;
                let real_name = std::path::Path::new(real_new)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())?;
                let mut copy = i.clone();
                copy.new_path = real_new.clone();
                copy.new_name = real_name;
                Some(copy)
            })
            .collect();

        // 只对真实存在的新文件写标签 —— 失败项绝不会被碰到
        crate::rename::sync_tags_after_rename(&songs, &succeeded_items);

        let moved: Vec<(String, String, String, String, String)> = succeeded_items
            .iter()
            .filter_map(|i| {
                // 以落盘后文件内**实际标签**为准回写索引：即使个别写标签失败，索引也与文件标签一致
                let stem = std::path::Path::new(&i.new_name)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| i.new_name.clone());
                let tag_meta = crate::download::tagging::read_track_meta(&i.new_path);
                let (artist, title) = crate::audio_meta::resolve_names_with_tags(
                    &stem,
                    tag_meta.as_ref().and_then(|m| m.title.as_deref()),
                    tag_meta.as_ref().and_then(|m| m.artist.as_deref()),
                );
                let title = if title.trim().is_empty() { stem } else { title };
                // 带上唯一 song.id：回写索引必须按 id 精确定位，避免按旧路径误伤或漏改
                Some((i.id.clone(), i.old_path.clone(), i.new_path.clone(), title, artist))
            })
            .collect();
        if !moved.is_empty() {
            let lrc_moved = &outcome.lrc_moved;
            let index_lrc_map: std::collections::HashMap<String, String> = outcome
                .index_lrc
                .iter()
                .cloned()
                .collect();
            state.write(|d| {
                for song in d.songs.iter_mut() {
                    if let Some((_, _, newp, new_title, new_artist)) =
                        moved.iter().find(|(sid, _, _, _, _)| *sid == song.id)
                    {
                        song.filepath = newp.clone();
                        song.title = new_title.clone();
                        song.artist = new_artist.clone();
                        // 歌词路径：优先采用本次改名同步算好的 index_lrc（覆盖原 lrc_path 为空但已同步改名的情况）；
                        // 若该歌词路径已不存在，回退查找新音频同 stem 歌词，绝不留指向消失文件的歌词路径。
                        let synced_lrc = index_lrc_map
                            .get(&song.id)
                            .cloned()
                            .unwrap_or_default();
                        if !synced_lrc.is_empty() && std::path::Path::new(&synced_lrc).is_file() {
                            song.lrc_path = synced_lrc;
                        } else {
                            let cur_ok = !song.lrc_path.is_empty() && std::path::Path::new(&song.lrc_path).is_file();
                            if !cur_ok {
                                song.lrc_path = audio_meta::find_matching_lrc(newp).unwrap_or_default();
                            } else if let Some((_, new_lrc)) = lrc_moved.iter().find(|(old_l, _)| {
                                old_l.eq_ignore_ascii_case(&song.lrc_path)
                            }) {
                                song.lrc_path = new_lrc.clone();
                            }
                        }
                    }
                }
            });
            // 索引变了要落盘，否则重启后回到旧名字
            state.save_library_blocking();
            // 在播文件被改名 → 同步引擎装载路径记录，避免重建/切设备按旧路径重开失败
            for (_, oldp, newp, _, _) in &moved {
                crate::native_playback::on_file_renamed(oldp, newp);
            }
        }

        let snapshot = state.snapshot();
        RenameApplyResult { outcome, snapshot }
    }
}

/// 撤销上一次批量改名：按磁盘真实回退结果逐条恢复路径、歌名、歌手、歌词与内嵌标签。
#[tauri::command]
pub async fn rename_undo(app: AppHandle) -> Result<RenameUndoReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let res = rename_undo_inner(&state)?;
        let _ = app.emit("library-changed", ());
        Ok(res)
    })
    .await
    .map_err(|e| format!("撤销任务异常: {e}"))?
}

pub(crate) fn rename_undo_inner(state: &AppState) -> Result<RenameUndoReport, String> {
    {
        let raw = state.get_setting("renameUndo");
        let Some(raw) = raw.filter(|v| !v.is_null()) else {
            return Err("没有可撤销的改名记录".to_string());
        };
        let undo: crate::rename::RenameUndo =
            serde_json::from_value(raw).map_err(|e| format!("撤销记录损坏: {e}"))?;
        let entries = undo.normalized_items();
        if entries.is_empty() {
            state.set_setting("renameUndo", serde_json::Value::Null);
            return Err("没有可撤销的改名记录".to_string());
        }

        // 1. 磁盘回退：逐条独立执行，只返回真正在磁盘上改回原名成功的条目
        let (ok_items, errs) = crate::rename::undo_rename_items(&entries);

        // 2. 锁外读取已回退文件的真实标签，确保内存索引与磁盘标签严格一致
        let mut resolved: Vec<(crate::rename::RenameUndoItem, String, String, String)> = Vec::new();
        for item in &ok_items {
            let meta = crate::download::tagging::read_track_meta(&item.old_path);
            let stem = std::path::Path::new(&item.old_path)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| item.old_title.clone());
            let (artist, title) = match &meta {
                Some(m) => audio_meta::resolve_names_with_tags(
                    &stem,
                    m.title.as_deref(),
                    m.artist.as_deref(),
                ),
                None => (item.old_artist.clone(), item.old_title.clone()),
            };
            let lrc = if !item.old_lrc_path.is_empty()
                && std::path::Path::new(&item.old_lrc_path).is_file()
            {
                item.old_lrc_path.clone()
            } else {
                audio_meta::find_matching_lrc(&item.old_path).unwrap_or_default()
            };
            resolved.push((item.clone(), title, artist, lrc));
        }

        // 3. 只回写**磁盘真正撤销成功**的条目；未成功的保持改名后的路径不动（绝不一刀切全改回）
        state.write(|d| {
            for (item, title, artist, lrc) in &resolved {
                let cur_key = path_key(&item.new_path);
                let orig_key = path_key(&item.old_path);
                for song in d.songs.iter_mut() {
                    let sk = path_key(&song.filepath);
                    if sk == cur_key || sk == orig_key {
                        song.filepath = item.old_path.clone();
                        if !title.is_empty() {
                            song.title = title.clone();
                        }
                        song.artist = artist.clone();
                        song.lrc_path = lrc.clone();
                        break;
                    }
                }
            }
        });
        // 🔴 必须落盘 library.json（原实现漏掉这一步，重启后索引退回改名后路径成为缺失幽灵）
        if !resolved.is_empty() {
            state.save_library_blocking();
            for item in &ok_items {
                crate::native_playback::on_file_renamed(&item.new_path, &item.old_path);
            }
        }

        // 4. 撤销记录：全成功清空；部分失败只保留未成功项供再次撤销重试
        if errs.is_empty() {
            state.set_setting("renameUndo", serde_json::Value::Null);
        } else {
            let remaining = crate::rename::RenameUndo {
                at: undo.at,
                items: errs.iter().map(|(it, _)| it.clone()).collect(),
                pairs: Vec::new(),
            };
            if let Ok(v) = serde_json::to_value(&remaining) {
                state.set_setting("renameUndo", v);
            }
        }

        let ok = resolved.len();
        let failed = errs.len();
        let message = if failed == 0 {
            format!("已撤销 {ok} 个改名（文件名、内嵌标签、关联歌词与索引均已还原）")
        } else if ok > 0 {
            format!(
                "已还原 {ok} 首，{failed} 首未还原（{}）；未还原项已保留，可再次点击撤销重试",
                errs[0].1
            )
        } else {
            format!("未能撤销（{failed} 首未还原）：{}", errs[0].1)
        };
        let snapshot = state.snapshot();
        Ok(RenameUndoReport {
            ok,
            failed,
            message,
            snapshot,
        })
    }
}

/// 是否有可撤销的改名记录（前端据此决定按钮是否可点）
#[tauri::command]
pub fn rename_can_undo(state: State<'_, AppState>) -> bool {
    state
        .get_setting("renameUndo")
        .map(|v| !v.is_null())
        .unwrap_or(false)
}

// ---------------------------------------------------------------- 歌词 / 封面抓取

/// 第一步：扫出缺项。
#[tauri::command]
pub async fn enrich_scan(
    app: AppHandle,
    req: crate::download::enrich::ScanRequest,
) -> crate::download::enrich::ScanResult {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let songs: Vec<Song> = state.read(|d| {
            if req.ids.is_empty() {
                d.songs.clone()
            } else {
                d.songs
                    .iter()
                    .filter(|s| req.ids.contains(&s.id))
                    .cloned()
                    .collect()
            }
        });
        let total = songs.len();
        let mut items: Vec<crate::download::enrich::ScanItem> = Vec::new();
        for s in &songs {
            let (has_lyric, has_cover, has_artist) =
                crate::download::enrich::scan_one(&s.filepath, &s.lrc_path);
            let item = crate::download::enrich::ScanItem {
                id: s.id.clone(),
                path: s.filepath.clone(),
                title: s.title.clone(),
                artist: s.artist.clone(),
                has_lyric,
                has_cover,
                has_artist,
            };
            // 缺项判定与 want / overwrite 相关，逻辑留在 enrich 模块里
            if crate::download::enrich::should_process(&item, req.want, req.overwrite) {
                items.push(item);
            }
        }
        let clean = total.saturating_sub(items.len());
        crate::logger::log(&format!(
            "[enrich] 扫描完成：共 {total} 首，待处理 {} 首",
            items.len()
        ));
        crate::download::enrich::ScanResult {
            items,
            clean,
            total,
        }
    })
    .await
    .unwrap_or_else(|e| {
        crate::logger::log(&format!("[enrich] 扫描失败: {e}"));
        crate::download::enrich::ScanResult {
            items: Vec::new(),
            clean: 0,
            total: 0,
        }
    })
}

/// 第二步：联网匹配 + 写回。
///
/// `apply` 为空 = 只匹配（预演，什么也不写）；
/// 非空 = 对列出的这几项执行写回。
/// 进度通过 `enrich:progress` 事件回推，前端显示进度条。
/// 补全写入成功后，从磁盘读回最新标签并同步进内存索引（title / artist / album / lrc_path）。
fn sync_index_after_enrich(
    state: &AppState,
    song: &Song,
    r: &crate::download::enrich::ApplyItemResult,
) {
    let new_lyric_path = if r.wrote_lyric && !r.lyric_path.is_empty() {
        r.lyric_path.clone()
    } else if !song.lrc_path.is_empty() && std::path::Path::new(&song.lrc_path).is_file() {
        song.lrc_path.clone()
    } else {
        audio_meta::find_matching_lrc(&song.filepath).unwrap_or_default()
    };
    let fresh = crate::download::tagging::read_track_meta(&song.filepath);
    let (title, artist, album) = if let Some(m) = &fresh {
        let stem = std::path::Path::new(&song.filepath)
            .file_stem()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_else(|| song.title.clone());
        let (a, t) = audio_meta::resolve_names_with_tags(
            &stem,
            m.title.as_deref(),
            m.artist.as_deref(),
        );
        let al = m
            .album
            .as_deref()
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .unwrap_or("")
            .to_string();
        (t, a, al)
    } else {
        (song.title.clone(), song.artist.clone(), song.album.clone())
    };
    let sid = song.id.clone();
    state.write(|d| {
        if let Some(s) = d.songs.iter_mut().find(|s| s.id == sid) {
            s.title = title;
            s.artist = artist;
            s.album = album;
            s.lrc_path = new_lyric_path;
        }
    });
}

#[tauri::command]
pub async fn enrich_run(
    app: AppHandle,
    ids: Vec<String>,
    want: crate::download::enrich::Want,
    overwrite: bool,
    apply: Vec<crate::download::enrich::ApplyItem>,
) -> crate::download::enrich::RunReport {
    let handle = app.clone();
    let total_req = ids.len();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let creds = state.credentials.all();

        let songs: Vec<Song> = state.read(|d| {
            d.songs
                .iter()
                .filter(|s| ids.contains(&s.id))
                .cloned()
                .collect()
        });

        if apply.is_empty() {
            // ---------- 只匹配
            let total = songs.len();
            let mut matches: Vec<crate::download::enrich::MatchItem> = Vec::new();
            for (i, s) in songs.iter().enumerate() {
                let _ = app.emit(
                    "enrich:progress",
                    serde_json::json!({ "phase": "match", "done": i, "total": total, "title": s.title }),
                );
                let (need_lyric, need_cover) =
                    crate::download::enrich::gaps_of(&s.filepath, &s.lrc_path);
                let lyric_wanted = want.lyric && (overwrite || need_lyric);
                let cover_wanted = want.cover && (overwrite || need_cover);
                // 标签：缺专辑/缺歌手都必须写（tags 维度一键补全走这里）
                let tag_wanted = want.tag;
                match crate::download::enrich::match_one(
                    &s.title, &s.artist, s.duration, &creds,
                ) {
                    Some(mut m) => {
                        m.id = s.id.clone();
                        m.will_write_lyric = lyric_wanted && m.has_lyric;
                        m.will_write_cover = cover_wanted && m.has_cover;
                        if lyric_wanted && !m.has_lyric {
                            m.note = "这个来源没有歌词".into();
                        } else if cover_wanted && !m.has_cover {
                            m.note = "这个来源没有封面".into();
                        } else if tag_wanted {
                            m.note = "可补标签（歌手/专辑）".into();
                        }
                        matches.push(m);
                    }
                    None => matches.push(crate::download::enrich::MatchItem {
                        id: s.id.clone(),
                        title: s.title.clone(),
                        artist: s.artist.clone(),
                        source: String::new(),
                        source_id: String::new(),
                        track_id: String::new(),
                        found_title: String::new(),
                        found_artist: String::new(),
                        duration_delta_ms: 0,
                        found_duration_secs: 0,
                        score: 0.0,
                        confidence: "none".into(),
                        has_lyric: false,
                        has_cover: false,
                        will_write_lyric: false,
                        will_write_cover: false,
                        note: "没有找到匹配的曲目".into(),
                        candidates: Vec::new(),
                    }),
                }
            }
            let _ = app.emit(
                "enrich:progress",
                serde_json::json!({ "phase": "match", "done": total, "total": total, "title": "" }),
            );
            crate::download::enrich::RunReport {
                applied: crate::download::enrich::ApplyReport {
                    ok: 0,
                    failed: 0,
                    items: Vec::new(),
                },
                matches,
            }
        } else {
            // ---------- 写回
            let by_id: std::collections::HashMap<String, Song> =
                songs.into_iter().map(|s| (s.id.clone(), s)).collect();
            let total = apply.len();
            let mut report = crate::download::enrich::ApplyReport {
                ok: 0,
                failed: 0,
                items: Vec::new(),
            };
            for (i, req) in apply.iter().enumerate() {
                let Some(song) = by_id.get(&req.id) else {
                    report.failed += 1;
                    report.items.push(crate::download::enrich::ApplyItemResult {
                        id: req.id.clone(),
                        ok: false,
                        wrote_lyric: false,
                        wrote_cover: false,
                        wrote_tag: false,
                        lyric_path: String::new(),
                        message: "这首歌已不在音乐库中".into(),
                    });
                    continue;
                };
                let _ = app.emit(
                    "enrich:progress",
                    serde_json::json!({ "phase": "apply", "done": i, "total": total, "title": song.title }),
                );
                let r = crate::download::enrich::apply_one(&song.filepath, req, &creds);
                if r.ok {
                    report.ok += 1;
                } else {
                    report.failed += 1;
                }
                // 写入成功后立即把文件最新标签回写内存索引（title/artist/album/lrc_path）：
                // 否则体检 tag_gap 读内存 artist/album 会把刚补好的歌继续报「标签残缺」，红点永不消。
                if r.ok {
                    sync_index_after_enrich(&state, song, &r);
                }
                report.items.push(r);
            }
            state.save_library();
            let _ = app.emit(
                "enrich:progress",
                serde_json::json!({ "phase": "apply", "done": total, "total": total, "title": "" }),
            );
            let _ = app.emit("library-changed", ());
            crate::download::enrich::RunReport {
                applied: report,
                matches: Vec::new(),
            }
        }
    })
    .await;

    result.unwrap_or_else(|e| {
        crate::logger::log(&format!("[enrich] 执行失败: {e}"));
        crate::download::enrich::RunReport {
            applied: crate::download::enrich::ApplyReport {
                ok: 0,
                failed: total_req,
                items: Vec::new(),
            },
            matches: Vec::new(),
        }
    })
}

#[cfg(test)]
mod reorder_tests {
    use super::{rearrange_ids, reorder_online_ids};

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    fn song(id: &str, online: bool) -> crate::state::Song {
        crate::state::Song {
            id: id.to_string(),
            online: online.then(crate::state::OnlineMeta::default),
            ..Default::default()
        }
    }

    #[test]
    fn moves_one_to_front() {
        // 把第 3 首挪到最前
        let old = v(&["a", "b", "c", "d"]);
        let got = rearrange_ids(&old, &v(&["c", "a", "b", "d"])).unwrap();
        assert_eq!(got, v(&["c", "a", "b", "d"]));
    }

    #[test]
    fn partial_prefix_keeps_rest_in_original_order() {
        // 只传了前 2 首（可见 2 首），后两首必须按原相对顺序补在尾部
        let old = v(&["a", "b", "c", "d"]);
        let got = rearrange_ids(&old, &v(&["b", "a"])).unwrap();
        assert_eq!(got, v(&["b", "a", "c", "d"]));
    }

    #[test]
    fn ignores_unknown_ids_and_duplicates() {
        let old = v(&["a", "b", "c"]);
        // 多的 id 忽略，重复只算一次
        let got = rearrange_ids(&old, &v(&["c", "c", "zzz", "a"])).unwrap();
        assert_eq!(got, v(&["c", "a", "b"]));
    }

    #[test]
    fn all_invalid_returns_none() {
        let old = v(&["a", "b"]);
        // 一个都匹配不上 → 放弃重排（不丢歌）
        assert!(rearrange_ids(&old, &v(&["x", "y"])).is_none());
        // 空输入 → 也放弃
        assert!(rearrange_ids(&[], &v(&["a"])).is_none());
        assert!(rearrange_ids(&old, &[]).is_none());
    }

    #[test]
    fn result_never_loses_or_adds_ids() {
        let old = v(&["a", "b", "c", "d", "e"]);
        let got = rearrange_ids(&old, &v(&["d", "b"])).unwrap();
        assert_eq!(got.len(), old.len());
        let mut s = got.clone(); s.sort();
        let mut o = old.clone(); o.sort();
        assert_eq!(s, o);
    }

    #[test]
    fn online_reorder_only_moves_online_slots() {
        // 本地歌穿插在在线歌之间，槽位与本地歌 id 必须完全不动
        let songs = vec![
            song("L1", false),
            song("O1", true),
            song("L2", false),
            song("O2", true),
            song("O3", true),
            song("L3", false),
        ];
        let got = reorder_online_ids(&songs, &v(&["O3", "O1", "O2"])).unwrap();
        assert_eq!(got, v(&["L1", "O3", "L2", "O1", "O2", "L3"]));
    }

    #[test]
    fn online_reorder_partial_wanted_keeps_rest() {
        let songs = vec![song("L1", false), song("O1", true), song("O2", true), song("O3", true)];
        let got = reorder_online_ids(&songs, &v(&["O3", "O2"])).unwrap();
        assert_eq!(got, v(&["L1", "O3", "O2", "O1"]));
    }

    #[test]
    fn online_reorder_rejects_non_online_wanted() {
        let songs = vec![song("L1", false), song("O1", true), song("O2", true)];
        // 前端传错（全是本地歌 id）→ 放弃重排，绝不改全局 songs
        assert!(reorder_online_ids(&songs, &v(&["L1"])).is_none());
        assert!(reorder_online_ids(&songs, &[]).is_none());
    }
}

// ---------------------------------------------------------------- 自定义音源

/// 自定义音源列表 + 当前启用 id（不含脚本原文）。
#[tauri::command]
pub fn sources_list() -> serde_json::Value {
    crate::sources::state_json()
}

/// 本地导入：从磁盘读取 `.js` 原文，**复制内容**压缩存储；原文件路径只作展示。
#[tauri::command]
pub fn sources_import_file(path: String) -> Result<serde_json::Value, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取文件失败: {e}"))?;
    let text = crate::sources::check_remote_script(&bytes)?;
    crate::sources::import_script(&text, Some(path), None)
}

/// 在线导入：按 http/https 链接拉取脚本文本（9MB 上限），复制内容存储。
#[tauri::command]
pub async fn sources_import_url(url: String) -> Result<serde_json::Value, String> {
    let url = url.trim().to_string();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err("只支持 http/https 链接".into());
    }
    let resp = tauri::async_runtime::spawn_blocking({
        let url = url.clone();
        move || {
            let client = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .map_err(|e| format!("创建网络客户端失败: {e}"))?;
            client
                .get(&url)
                .send()
                .map_err(|e| format!("下载脚本失败: {e}"))?
                .bytes()
                .map_err(|e| format!("读取响应失败: {e}"))
        }
    })
    .await
    .map_err(|e| format!("任务失败: {e}"))??;
    let text = crate::sources::check_remote_script(&resp)?;
    crate::sources::import_script(&text, None, Some(url))
}

/// 删除音源：**只删副本**，不碰用户原文件。返回新列表。
#[tauri::command]
pub fn sources_remove(ids: Vec<String>) -> serde_json::Value {
    let list = crate::sources::remove(&ids);
    serde_json::json!({ "apis": list, "activeId": crate::sources::active_id() })
}

/// 启用 / 停用音源（`id` 传空停用）。只改激活标记，脚本沙箱后续接入。
#[tauri::command]
pub fn sources_set_active(id: Option<String>) -> Result<serde_json::Value, String> {
    let next = crate::sources::set_active(id)?;
    Ok(serde_json::json!({ "activeId": next }))
}

// ---------------------------------------------------------------- 自定义音源运行层

/// 启动音源时取：元信息 + 已解压脚本原文（前端沙箱 iframe 执行用）。
#[tauri::command]
pub fn sources_script(id: String) -> Option<serde_json::Value> {
    crate::sources::script_for_runtime(&id)
}

/// 脚本 `lx.request` 的 Rust 端执行（避 CORS、统一 UA/超时）。
#[tauri::command]
pub async fn sources_http(url: String, opts: Option<serde_json::Value>) -> Result<serde_json::Value, String> {
    let opts = opts.unwrap_or_else(|| serde_json::json!({}));
    tauri::async_runtime::spawn_blocking(move || crate::sources::bridge::http_request(&url, &opts))
        .await
        .map_err(|e| format!("音源请求任务异常: {e}"))?
}

/// 脚本 `lx.utils.*` 的 Rust 端执行（md5/aes/rsa/random/inflate/deflate）。
#[tauri::command]
pub async fn sources_crypto(
    op: String,
    args: Vec<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    // RSA modpow / zlib inflate 都是 CPU/内存密集操作，放 spawn_blocking，
    // 绝不占 WebView 主线程；桥内实现本身已做长度/畸形输入防 panic。
    tauri::async_runtime::spawn_blocking(move || {
        let arr = serde_json::Value::Array(args);
        crate::sources::bridge::crypto_call(&op, &arr)
    })
    .await
    .map_err(|e| format!("音源工具任务异常: {e}"))?
}

/// 自定义音源健康状态列表（只在设置页展示）。
#[tauri::command]
pub fn sources_health_list() -> serde_json::Value {
    crate::sources::health::all_json()
}

/// 上报/结算脚本健康事件：kind = init_ok | init_fail | manual_result。
#[tauri::command]
pub fn sources_health_report(script_id: String, payload: serde_json::Value) -> serde_json::Value {
    crate::sources::health::report_from_frontend(&script_id, &payload)
}

/// 手动检测：对脚本返回的音频 URL 做严格 Range 64KB + 魔数 + 防 SSRF 预检（不落盘）。
#[tauri::command]
pub async fn sources_probe_audio_url(
    url: String,
    referer: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::sources::health::probe_audio_url(&url, referer.as_deref().unwrap_or(""))
    })
    .await
    .map_err(|e| format!("音频链接预检任务异常: {e}"))?
}

/// 沙箱 `inited` 后把声明（已白名单求交）推给后端；取链前据此判断能否处理。
#[tauri::command]
pub fn sources_set_declared(sources: serde_json::Value) {
    crate::sources::runtime::set_declared(sources);
}

/// 取链前检查：当前启用音源能否处理该平台 + 返回给前端的请求所需信息。
#[tauri::command]
pub fn sources_runtime_status() -> serde_json::Value {
    crate::sources::runtime::status_json()
}

/// 前端轮询：取走一个待执行的脚本取链请求（返回 `[slotId, reqJson]`；没有则 None）。
/// 由 `sources-runtime.ts` 的 50ms 定时器调用。
#[tauri::command]
pub fn sources_bridge_poll() -> Option<(u64, String)> {
    crate::sources::runtime::poll_request()
}

/// 前端回填脚本取链结果。`ok=false` 时 `json` 是错误消息。
#[tauri::command]
pub fn sources_bridge_respond(slot_id: u64, ok: bool, json: String) -> bool {
    crate::sources::runtime::respond(slot_id, ok, json)
}

/// 清掉挂起请求（前端停用/切换音源时调）。
#[tauri::command]
pub fn sources_bridge_cancel() {
    crate::sources::runtime::cancel_pending();
}

/// 自定义音源 `local` 源 · `lyric` 动作：脚本返回 `{lyric,...}`，这里转成 ParsedLyrics。
/// 没启用音源 / 未声明 local·lyric / 脚本失败 → `Ok(None)`（调用方回退本地 .lrc）。
#[tauri::command]
pub async fn sources_local_lyric(
    name: String,
    artist: String,
    album: String,
    path: String,
) -> Result<Option<crate::lrc::ParsedLyrics>, String> {
    let handle = tauri::async_runtime::spawn_blocking(move || {
        let res = crate::sources::try_lyric(&name, &artist, &album, &path)?;
        match res {
            Ok(v) => {
                let lyric = v.get("lyric").and_then(|x| x.as_str()).unwrap_or("");
                if lyric.trim().is_empty() {
                    return None;
                }
                Some(crate::lrc::parse_text(lyric))
            }
            Err(e) => {
                crate::logger::log(&format!("[sources] local lyric 失败: {e}"));
                None
            }
        }
    });
    handle.await.map_err(|e| format!("歌词任务异常: {e}"))
}

/// 自定义音源 `local` 源 · `pic` 动作：脚本返回封面 URL，这里代取成 data 可用的 CoverArt。
/// 没启用 / 未声明 / 失败 → `Ok(None)`（调用方回退内嵌封面）。
#[tauri::command]
pub async fn sources_local_pic(
    name: String,
    artist: String,
    album: String,
    path: String,
) -> Result<Option<CoverArt>, String> {
    let handle = tauri::async_runtime::spawn_blocking(move || {
        let res = crate::sources::try_pic(&name, &artist, &album, &path)?;
        match res {
            Ok(url) => match crate::download::tagging::fetch_remote_cover(&url, "") {
                Ok(c) => Some(c),
                Err(e) => {
                    crate::logger::log(&format!("[sources] local pic 抓取失败: {e}"));
                    None
                }
            },
            Err(e) => {
                crate::logger::log(&format!("[sources] local pic 失败: {e}"));
                None
            }
        }
    });
    handle.await.map_err(|e| format!("封面任务异常: {e}"))
}

/// updateAlert：脚本发来更新提示 → 按开关决定是否收下待展示。
#[tauri::command]
pub fn sources_alert_push(name: String, log: String, update_url: Option<String>) -> bool {
    crate::sources::push_update_alert(&name, &log, update_url.as_deref())
}

/// 前端取走待展示的 updateAlert（只取一次）。
#[tauri::command]
pub fn sources_alert_take() -> Option<serde_json::Value> {
    crate::sources::alert::take()
}

/// 设置某音源是否允许弹更新提示（设置页开关）。
#[tauri::command]
pub fn sources_set_allow_update_alert(id: String, allow: bool) -> bool {
    crate::sources::set_allow_update_alert(&id, allow)
}

/// 启动同步：对库内所有本地歌曲按「内嵌标签优先，标签缺项按文件名解析」刷新
/// `title` / `artist`（tag album 非空时同步刷新 album；tag album 空时保留库内原值）。
///
/// 只读文件头标签、**不改音频文件本身**；IO 不持任何锁。幂等：第二次运行改动数为 0、
/// 不写盘、不发事件。返回本次实际修正的歌曲数。
pub fn sync_library_from_tags(state: &AppState) -> usize {
    struct Candidate {
        filepath: String,
        stem: String,
        title: String,
        artist: String,
        album: String,
    }
    let candidates: Vec<Candidate> = state.read(|d| {
        d.songs
            .iter()
            .filter(|s| s.online.is_none() && !s.filepath.is_empty())
            .map(|s| Candidate {
                filepath: s.filepath.clone(),
                stem: std::path::Path::new(&s.filepath)
                    .file_stem()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_else(|| s.title.clone()),
                title: s.title.clone(),
                artist: s.artist.clone(),
                album: s.album.clone(),
            })
            .collect()
    });

    let mut planned: Vec<(String, String, String, String)> = Vec::new();
    for c in candidates {
        let p = std::path::Path::new(&c.filepath);
        if !p.is_file() {
            continue;
        }
        let Some(meta) = crate::download::tagging::read_track_meta(&c.filepath) else {
            continue;
        };
        let (artist, title) = audio_meta::resolve_names_with_tags(
            &c.stem,
            meta.title.as_deref(),
            meta.artist.as_deref(),
        );
        // 歌手/歌名按内嵌标签优先、文件名兜底（resolve_names_with_tags 内部口径）；
        // album 在文件标签非空时刷新，标签为空时保留库内原值（与上方注释口径一致，不丢历史专辑信息）
        let album = match meta.album.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(a) => a.to_string(),
            None => c.album.clone(),
        };
        if title != c.title || artist != c.artist || album != c.album {
            planned.push((c.filepath, title, artist, album));
        }
    }
    if planned.is_empty() {
        return 0;
    }

    let changed = state.write(|d| {
        let mut n = 0usize;
        for (fp, title, artist, album) in &planned {
            let key = path_key(fp);
            for s in d.songs.iter_mut() {
                if s.online.is_none()
                    && path_key(&s.filepath) == key
                    && (s.title != *title || s.artist != *artist || s.album != *album)
                {
                    if n < 10 {
                        let fname = std::path::Path::new(&s.filepath)
                            .file_name()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_else(|| s.filepath.clone());
                        crate::logger::log(&format!(
                            "[标签优先同步] {fname}: 「{} / {}」→「{title} / {artist}」",
                            s.title, s.artist
                        ));
                    }
                    s.title = title.clone();
                    s.artist = artist.clone();
                    s.album = album.clone();
                    n += 1;
                    break;
                }
            }
        }
        n
    });
    if changed > 0 {
        state.save_library();
        crate::logger::log(&format!("[标签优先同步] 共按内嵌标签修正 {changed} 首本地歌曲"));
    }
    changed
}

#[cfg(test)]
mod tag_first_tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("aurora_tag_first_{tag}_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_test_wav(path: &std::path::Path) {
        let data_size: u32 = 1764;
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_size).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&44_100u32.to_le_bytes());
        buf.extend_from_slice(&176_400u32.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());
        buf.extend(std::iter::repeat(0u8).take(data_size as usize));
        std::fs::File::create(path).unwrap().write_all(&buf).unwrap();
    }

    #[test]
    fn make_song_and_startup_sync_prefer_tags_over_swapped_filename() {
        let dir = temp_dir("sync");
        let audio = dir.join("七剑战歌 - 川井憲次.wav");
        write_test_wav(&audio);
        let fp = audio.to_string_lossy().to_string();
        crate::download::tagging::write_edit_to_file(&fp, Some("七剑战歌"), Some("川井憲次"), Some("武侠音乐"), None)
            .expect("写测试标签成功");

        let st = AppState::load(dir.clone());
        // 模拟新入库：标签优先（即使文件名长度规则会判反）
        let song = make_song(&st, &fp).expect("make_song");
        assert_eq!(song.title, "七剑战歌");
        assert_eq!(song.artist, "川井憲次");
        assert_eq!(song.album, "武侠音乐");

        // 模拟历史存量错误（title/artist 对调）→ 启动同步修正，第二次幂等返回 0
        st.write(|d| {
            let mut wrong = song.clone();
            wrong.title = "川井憲次".into();
            wrong.artist = "七剑战歌".into();
            d.songs.push(wrong);
        });
        assert_eq!(sync_library_from_tags(&st), 1);
        let (t, a, al) = st.read(|d| {
            let s = &d.songs[0];
            (s.title.clone(), s.artist.clone(), s.album.clone())
        });
        assert_eq!((t.as_str(), a.as_str(), al.as_str()), ("七剑战歌", "川井憲次", "武侠音乐"));
        assert_eq!(sync_library_from_tags(&st), 0, "第二次运行必须幂等无改动");
        AppState::flush_pending_saves();

        let reloaded = AppState::load(dir.clone());
        assert_eq!(reloaded.read(|d| d.songs[0].title.clone()), "七剑战歌");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod p0_consistency_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn sample_bytes() -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../public/boot/boot-theme-1.mp3"),
        )
        .expect("读取仓库内测试 mp3")
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aurora_p0_{tag}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_tagged_mp3(path: &Path, title: &str, artist: &str, album: &str) {
        std::fs::write(path, sample_bytes()).unwrap();
        crate::download::tagging::write_edit_to_file(
            &path.to_string_lossy(),
            Some(title),
            Some(artist),
            Some(album),
            None,
        )
        .expect("写测试标签");
    }

    #[test]
    fn rename_apply_and_undo_sync_and_persist_everything() {
        let dir = temp_dir("full");
        let a1 = dir.join("夜行_旧.mp3");
        let a2 = dir.join("远山_旧.mp3");
        write_tagged_mp3(&a1, "夜行_旧", "五年", "旧专辑");
        write_tagged_mp3(&a2, "远山_旧", "五年", "旧专辑");
        let lrc1 = dir.join("夜行_旧.lrc");
        std::fs::write(&lrc1, "[00:01.00]歌词一").unwrap();

        let st = AppState::load(dir.clone());
        let s1 = make_song(&st, &a1.to_string_lossy()).unwrap();
        let s2 = make_song(&st, &a2.to_string_lossy()).unwrap();
        let ids = vec![s1.id.clone(), s2.id.clone()];
        st.write(|d| d.songs = vec![s1, s2]);
        st.save_library_blocking();

        let plan = crate::rename::plan_rename(
            &st.read(|d| d.songs.clone()),
            &ids,
            crate::rename::NameTemplate::TrackTitle,
        );
        let res = rename_apply_inner(&st, plan);
        assert_eq!(res.outcome.renamed, 2, "两首应全部改名成功: {:?}", res.outcome.failed);

        let songs_after = st.read(|d| d.songs.clone());
        for s in &songs_after {
            let p = PathBuf::from(&s.filepath);
            assert!(p.is_file(), "新音频文件应在磁盘存在: {}", s.filepath);
            assert!(p.file_name().unwrap().to_string_lossy().contains(". "), "文件名带序号模板");
            assert!(!s.title.contains("01.") && !s.title.contains("02."), "索引歌名不得混入序号: {}", s.title);
            let meta = crate::download::tagging::read_track_meta(&s.filepath).unwrap();
            assert_eq!(meta.title.as_deref(), Some(s.title.as_str()), "索引歌名与文件标签一致");
            assert_eq!(s.artist, "五年");
            assert_eq!(s.album, "旧专辑", "专辑不得被改名清空");
        }
        let first = songs_after.iter().find(|s| s.title.contains("夜行")).unwrap();
        assert!(first.lrc_path.ends_with(".lrc") && Path::new(&first.lrc_path).is_file(), "歌词已跟随改名");
        assert_ne!(first.lrc_path, lrc1.to_string_lossy());

        // 执行撤销
        let report = rename_undo_inner(&st).expect("撤销应成功");
        assert_eq!(report.failed, 0, "撤销不应有失败: {}", report.message);
        assert_eq!(report.ok, 2);
        assert!(a1.is_file() && a2.is_file(), "原文件名均已恢复");
        assert!(lrc1.is_file(), "原歌词文件名已恢复");
        assert!(st.get_setting("renameUndo").map(|v| v.is_null()).unwrap_or(false), "撤销记录已清空");

        let m1 = crate::download::tagging::read_track_meta(&a1.to_string_lossy()).unwrap();
        assert_eq!(m1.title.as_deref(), Some("夜行_旧"), "内嵌标签 title 已恢复");
        assert_eq!(m1.album.as_deref(), Some("旧专辑"), "内嵌标签 album 保留");

        // 重启从 library.json 读取：验证落盘已同步
        AppState::flush_pending_saves();
        let reloaded = AppState::load(dir.clone());
        let disk_songs = reloaded.read(|d| d.songs.clone());
        assert!(disk_songs.iter().any(|s| s.filepath == a1.to_string_lossy() && s.title == "夜行_旧" && s.lrc_path == lrc1.to_string_lossy()),
            "重启后 library.json 的索引与磁盘一致，不回退成改名后路径");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_undo_partial_failure_only_updates_succeeded_and_keeps_rest_undoable() {
        let dir = temp_dir("partial");
        let a_old = dir.join("Alpha.mp3");
        let b_old = dir.join("Beta.mp3");
        write_tagged_mp3(&a_old, "Alpha", "Singer", "");
        write_tagged_mp3(&b_old, "Beta", "Singer", "");

        let st = AppState::load(dir.clone());
        let s1 = make_song(&st, &a_old.to_string_lossy()).unwrap();
        let s2 = make_song(&st, &b_old.to_string_lossy()).unwrap();
        st.write(|d| d.songs = vec![s1, s2]);
        st.save_library_blocking();

        let (id_a, id_b) = st.read(|d| (d.songs[0].id.clone(), d.songs[1].id.clone()));
        let plan = vec![
            crate::rename::RenamePlanItem {
                id: id_a.clone(),
                old_name: "Alpha.mp3".into(),
                new_name: "RenamedA.mp3".into(),
                old_path: a_old.to_string_lossy().to_string(),
                new_path: dir.join("RenamedA.mp3").to_string_lossy().to_string(),
                status: "ok".into(),
                message: String::new(),
                template: "titleOnly".into(),
            },
            crate::rename::RenamePlanItem {
                id: id_b.clone(),
                old_name: "Beta.mp3".into(),
                new_name: "RenamedB.mp3".into(),
                old_path: b_old.to_string_lossy().to_string(),
                new_path: dir.join("RenamedB.mp3").to_string_lossy().to_string(),
                status: "ok".into(),
                message: String::new(),
                template: "titleOnly".into(),
            },
        ];
        assert_eq!(rename_apply_inner(&st, plan).outcome.renamed, 2);

        // 占用 Alpha.mp3 原名 → 撤销时 Alpha 失败、Beta 成功
        std::fs::write(&a_old, b"OCCUPIED").unwrap();
        let report = rename_undo_inner(&st).expect("部分失败也应返回 Ok 报告供前端刷新");
        assert_eq!(report.ok, 1);
        assert_eq!(report.failed, 1);

        let renamed_a = dir.join("RenamedA.mp3");
        let songs_mid = st.read(|d| d.songs.clone());
        let sa = songs_mid.iter().find(|s| s.id == id_a).unwrap();
        let sb = songs_mid.iter().find(|s| s.id == id_b).unwrap();
        assert_eq!(path_key(&sa.filepath), path_key(&renamed_a.to_string_lossy()), "未撤销成功的 Alpha 索引保持新路径（与磁盘一致）");
        assert_eq!(sa.title, "RenamedA", "未撤销成功的 Alpha 歌名与磁盘标签一致");
        assert_eq!(sa.filepath != a_old.to_string_lossy(), true);
        assert_eq!(path_key(&sb.filepath), path_key(&b_old.to_string_lossy()), "撤销成功的 Beta 索引恢复原路径");

        // 剩余撤销记录只保留 Alpha
        let raw_u = st.get_setting("renameUndo").unwrap();
        let u: crate::rename::RenameUndo = serde_json::from_value(raw_u).unwrap();
        assert_eq!(u.normalized_items().len(), 1);

        // 去掉占位文件后重试撤销 → 全部完成
        std::fs::remove_file(&a_old).unwrap();
        let report2 = rename_undo_inner(&st).unwrap();
        assert_eq!((report2.ok, report2.failed), (1, 0));
        assert!(a_old.is_file(), "重试后 Alpha 原文件恢复");
        assert_eq!(st.get_setting("renameUndo").unwrap(), Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_song_meta_copies_external_lyric_without_moving_source() {
        let dir = temp_dir("lyriccopy");
        let music = dir.join("music");
        let other = dir.join("other");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let audio = music.join("旧曲.mp3");
        write_tagged_mp3(&audio, "旧曲", "甲", "专");

        let ext_lrc = other.join("外部词.lrc");
        std::fs::write(&ext_lrc, "[00:01.00]外部歌词第一行").unwrap();

        let st = AppState::load(dir.clone());
        let s = make_song(&st, &audio.to_string_lossy()).unwrap();
        st.write(|d| d.songs.push(s.clone()));
        st.save_library_blocking();

        let snap = update_song_meta_inner(
            &st,
            s.id.clone(),
            Some("新歌名".into()),
            Some("乙".into()),
            Some("新专".into()),
            None,
            None,
            Some(ext_lrc.to_string_lossy().to_string()),
            Some(true),
        )
        .expect("跨目录外部歌词复制应成功");

        assert!(ext_lrc.is_file(), "外部原歌词绝不能被剪切搬走");
        assert_eq!(std::fs::read_to_string(&ext_lrc).unwrap(), "[00:01.00]外部歌词第一行");
        let expected_copy = music.join("新歌名.lrc");
        assert!(expected_copy.is_file(), "音频目录应生成同名 .lrc 副本");
        let updated = snap.songs.iter().find(|x| x.title == "新歌名").unwrap();
        assert_eq!(PathBuf::from(&updated.lrc_path), expected_copy);
        assert!(music.join("新歌名.mp3").is_file());
        assert!(updated.filepath.ends_with("新歌名.mp3"));

        // .txt 外部歌词同步时归一化为 .lrc 以便 find_matching_lrc 识别
        let txt_lrc = other.join("纯文本词.txt");
        std::fs::write(&txt_lrc, "纯文本歌词行").unwrap();
        let snap2 = update_song_meta_inner(
            &st,
            updated.id.clone(),
            Some("第二曲名".into()),
            None,
            None,
            None,
            None,
            Some(txt_lrc.to_string_lossy().to_string()),
            Some(true),
        )
        .unwrap();
        let u2 = snap2.songs.iter().find(|x| x.id == updated.id).unwrap();
        assert!(txt_lrc.is_file(), "txt 源歌词也保留");
        assert!(u2.lrc_path.ends_with("第二曲名.lrc"), "txt 已归一化为 lrc 后缀: {}", u2.lrc_path);
        assert!(Path::new(&u2.lrc_path).is_file());
        assert_eq!(audio_meta::find_matching_lrc(&u2.filepath).as_deref(), Some(u2.lrc_path.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enrich_sync_updates_index_and_clears_tag_gap_red_dot() {
        let dir = temp_dir("enrichsync");
        let audio = dir.join("缺标签.mp3");
        std::fs::write(&audio, sample_bytes()).unwrap();
        // 保证文件本身无 artist / album 标签
        let _ = crate::download::tagging::write_edit_to_file(
            &audio.to_string_lossy(), Some("缺标签"), Some(""), Some(""), None,
        );

        let st = AppState::load(dir.clone());
        let mut s = make_song(&st, &audio.to_string_lossy()).unwrap();
        s.artist = String::new();
        s.album = String::new();
        st.write(|d| d.songs.push(s.clone()));

        let before_songs = st.read(|d| d.songs.clone());
        assert_eq!(crate::library_health::detail("tags", &before_songs).count, 1, "补全前缺歌手/专辑应被体检计入");

        // 模拟 enrich 已把新歌手/专辑写进文件标签，但内存索引还未更新
        crate::download::tagging::write_edit_to_file(
            &audio.to_string_lossy(), None, Some("补全歌手"), Some("补全专辑"), None,
        )
        .unwrap();
        let fake_result = crate::download::enrich::ApplyItemResult {
            id: s.id.clone(),
            ok: true,
            wrote_lyric: false,
            wrote_cover: false,
            wrote_tag: true,
            lyric_path: String::new(),
            message: "ok".into(),
        };
        sync_index_after_enrich(&st, &s, &fake_result);

        let after_songs = st.read(|d| d.songs.clone());
        assert_eq!(after_songs[0].artist, "补全歌手");
        assert_eq!(after_songs[0].album, "补全专辑");
        assert_eq!(crate::library_health::detail("tags", &after_songs).count, 0, "补全后体检标签残缺应立即归零（红点消除）");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_soft_flag_keeps_playlist_and_relinks_back_same_id() {
        // 音乐目录必须与 AppState 数据目录分离（collect_disk_audio_files 刻意跳过数据目录内的文件夹）
        let root = temp_dir("missingrelink_root");
        let data_dir = root.join("appdata");
        let lib_a = root.join("import_a");
        let lib_b = root.join("import_b");
        std::fs::create_dir_all(&lib_a).unwrap();
        std::fs::create_dir_all(&lib_b).unwrap();
        let original = lib_a.join("独特曲名.mp3");
        write_tagged_mp3(&original, "独特曲名", "歌手甲", "专辑甲");

        let st = AppState::load(data_dir);
        let song = make_song(&st, &original.to_string_lossy()).unwrap();
        let sid = song.id.clone();
        st.write(|d| {
            d.songs.push(song);
            d.playlists.push(crate::state::Playlist {
                id: "pl1".into(),
                name: "我的收藏".into(),
                song_ids: vec![sid.clone()],
            });
        });

        // ① 文件被移到了另一个导入目录 lib_b（同文件名唯一）
        let moved_to = lib_b.join("独特曲名.mp3");
        std::fs::rename(&original, &moved_to).unwrap();
        let folders = vec![lib_a.to_string_lossy().to_string(), lib_b.to_string_lossy().to_string()];
        let disk_files = collect_disk_audio_files(&st, &folders);
        reconcile_local_missing(&st, &folders, &disk_files);
        let out = import_paths(&st, disk_files);
        assert_eq!(out.added, 0, "relink 后同一路径不应再被当新歌重复导入");

        {
            let songs = st.read(|d| d.songs.clone());
            assert_eq!(songs.len(), 1, "曲库仍只有一条记录");
            assert_eq!(songs[0].id, sid, "id 完全不变");
            assert!(!songs[0].missing, "relink 后恢复可用状态");
            assert_eq!(path_key(&songs[0].filepath), path_key(&moved_to.to_string_lossy()));
            let pls = st.read(|d| d.playlists.clone());
            assert_eq!(pls[0].song_ids, vec![sid.clone()], "歌单引用原位保留不断链");
        }

        // ② 文件暂时移出所有导入目录 → 打 missing 软标记、歌单仍保留 id
        let outside = root.join("outside_hold.mp3");
        std::fs::rename(&moved_to, &outside).unwrap();
        let disk_files2 = collect_disk_audio_files(&st, &folders);
        reconcile_local_missing(&st, &folders, &disk_files2);
        {
            let songs = st.read(|d| d.songs.clone());
            assert_eq!(songs.len(), 1, "缺失不再物理删除索引");
            assert_eq!(songs[0].id, sid);
            assert!(songs[0].missing, "应打上 missing 软标记");
            assert_eq!(path_key(&songs[0].filepath), path_key(&moved_to.to_string_lossy()), "保留最后已知路径供恢复原位");
            let pls = st.read(|d| d.playlists.clone());
            assert_eq!(pls[0].song_ids, vec![sid.clone()], "歌单仍保留缺失曲目引用");
        }

        // ③ 用户手动重新定位到 outside（手动导入路径不经过文件名 relink 也可由 relocate_song 恢复）
        relocate_song_inner(&st, &sid, &outside.to_string_lossy()).expect("手动重定位成功");
        assert!(!st.read(|d| d.songs[0].missing));
        assert_eq!(path_key(&st.read(|d| d.songs[0].filepath.clone())), path_key(&outside.to_string_lossy()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn storage_offline_detects_missing_drive_root() {
        // 系统盘临时目录下不存在的文件：盘根在线，不算存储离线
        let p = std::env::temp_dir().join(format!("aurora_offline_test_{}.mp3", std::process::id()));
        let s = Song { filepath: p.to_string_lossy().to_string(), ..Default::default() };
        assert!(!crate::library_health::storage_offline(&s));
        // 不存在的盘根路径（若盘根不存在则 storage_offline 为 true）
        let s_drive = Song { filepath: "Q:/no_such_dir_abc/x.mp3".into(), ..Default::default() };
        if !Path::new("Q:\\").exists() {
            assert!(crate::library_health::storage_offline(&s_drive));
        }
    }

    #[test]
    fn health_missing_dimension_skips_online_songs() {
        // 路径放在系统盘临时目录下（盘根在线、文件不存在），避免触发存储根离线保护
        let tmp = std::env::temp_dir();
        let online_s = Song {
            id: "o1".into(),
            title: "在线歌".into(),
            filepath: tmp.join(format!("aurora_nonexistent_online_{}.mp3", std::process::id())).to_string_lossy().to_string(),
            online: Some(crate::state::OnlineMeta::default()),
            ..Default::default()
        };
        let local_s = Song {
            id: "l1".into(),
            title: "本地缺失".into(),
            filepath: tmp.join(format!("aurora_nonexistent_local_{}.mp3", std::process::id())).to_string_lossy().to_string(),
            ..Default::default()
        };
        let songs = vec![online_s.clone(), local_s];
        let missing = crate::library_health::detail("missing", &songs);
        assert_eq!(missing.count, 1, "缺失维度只统计本地歌，在线歌缓存缺失不列入（交给起播自愈）");
        assert_eq!(missing.items[0].id, "l1");
    }

    #[test]
    fn achievements_reset_overwrites_main_and_bak_so_never_resurrects() {
        let dir = temp_dir("ach_reset");
        // 先写入含历史成就的「旧数据」主文件，再触发一次备份写入使 .bak 也有旧数据
        crate::state::write_atomic(&dir.join("achievements.json"), b"{\"listeningMs\":999999,\"hidden\":{\"h1\":123}}").unwrap();
        crate::state::write_json_with_backup(&dir.join("achievements.json"), b"{\"listeningMs\":888888}").unwrap();
        assert!(std::fs::read_to_string(dir.join("achievements.json.bak")).unwrap().contains("999999"));

        reset_achievements_files(&dir).expect("重置文件成功");
        let main_txt = std::fs::read_to_string(dir.join("achievements.json")).unwrap();
        let bak_txt = std::fs::read_to_string(dir.join("achievements.json.bak")).unwrap();
        assert_eq!(main_txt, "{}");
        assert_eq!(bak_txt, "{}", ".bak 不得残留旧成就数据，防止启动恢复复活");

        // 模拟主文件意外丢失：从 .bak 恢复的也必须是空对象 {}
        std::fs::remove_file(dir.join("achievements.json")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("achievements.json.bak")).unwrap(), "{}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_ingest_normal_inherits_online_id_and_preserves_local_files() {
        let dir = temp_dir("ingest_normal");
        let stream = dir.join("stream");
        std::fs::create_dir_all(&stream).unwrap();
        let st = AppState::load(dir.clone());

        // ① 库里已有一条在线歌 o1（netease:1001）
        let cache1 = stream.join("online_id_1.mp3");
        std::fs::write(&cache1, b"fake cache bytes").unwrap();
        let o1 = Song {
            id: "online_id_1".into(),
            filepath: cache1.to_string_lossy().to_string(),
            title: "歌甲".into(),
            artist: "歌手甲".into(),
            duration: 180_000,
            added_at: 1111,
            online: Some(crate::state::OnlineMeta {
                source_id: "netease".into(), track_id: "1001".into(), key: "netease:1001".into(), cached_at: 1, quality: "high".into(),
            }),
            ..Default::default()
        };
        // ② 另一平台同名同歌手在线歌 o2（不应被普通下载误删）
        let cache2 = stream.join("online_id_2.mp3");
        std::fs::write(&cache2, b"fake cache2").unwrap();
        let o2 = Song {
            id: "online_id_2".into(),
            filepath: cache2.to_string_lossy().to_string(),
            title: "歌甲".into(),
            artist: "歌手甲".into(),
            online: Some(crate::state::OnlineMeta {
                source_id: "qqmusic".into(), track_id: "2002".into(), key: "qqmusic:2002".into(), cached_at: 1, quality: "high".into(),
            }),
            ..Default::default()
        };
        // ③ 用户本地已有一首同名本地文件 C（普通下载绝不能删它）
        let local_c_path = dir.join("本地已有歌甲.mp3");
        std::fs::write(&local_c_path, sample_bytes()).unwrap();
        let mut lc = make_song(&st, &local_c_path.to_string_lossy()).unwrap();
        lc.id = "local_old_c".into();
        lc.title = "歌甲".into();
        lc.artist = "歌手甲".into();

        st.write(|d| {
            d.songs = vec![o1, o2, lc];
            d.playlists.push(crate::state::Playlist {
                id: "pl1".into(), name: "收藏".into(), song_ids: vec!["online_id_1".into(), "local_old_c".into()],
            });
        });

        // 下载完成的新文件（同名同源 netease:1001）
        let dl_path = dir.join("下载版歌甲.mp3");
        std::fs::write(&dl_path, sample_bytes()).unwrap();
        let mut fresh = make_song(&st, &dl_path.to_string_lossy()).unwrap();
        fresh.title = "歌甲".into();
        fresh.artist = "歌手甲".into();

        let snap = ingest_local_download_core(&st, fresh, "netease", "1001", false);
        assert_eq!(snap.songs.len(), 3, "原位替换原在线歌不新增条数（o1→本地 + o2 + lc 共 3 条）");
        let merged = snap.songs.iter().find(|s| s.id == "online_id_1").unwrap();
        assert!(merged.online.is_none(), "原位继承后已变为本地歌（online=None）");
        assert_eq!(path_key(&merged.filepath), path_key(&dl_path.to_string_lossy()));
        assert_eq!(merged.added_at, 1111, "保留原 addedAt 入库时间");
        assert_eq!(st.read(|d| d.playlists[0].song_ids.clone()), vec!["online_id_1", "local_old_c"], "歌单 id 原位保留无需映射不断链");
        assert!(snap.songs.iter().any(|s| s.id == "online_id_2" && s.online.is_some()), "普通下载不误删其它平台在线歌");
        assert!(snap.songs.iter().any(|s| s.id == "local_old_c"), "普通下载不移除本地已有低码率条目");
        assert!(local_c_path.is_file(), "本地原文件磁盘原样保留未被送回收站");
        assert!(!cache1.exists(), "已被替换且未装载的旧在线缓存已清理");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_lru_and_clear_only_remove_audio_media_keep_songs_and_playlists() {
        let dir = temp_dir("lru_keep");
        let stream = dir.join("stream");
        std::fs::create_dir_all(&stream).unwrap();
        let a1 = stream.join("a1.mp3");
        let a2 = stream.join("a2.mp3");
        std::fs::write(&a1, vec![1u8; 200]).unwrap();
        std::fs::write(&a2, vec![2u8; 200]).unwrap();
        let lrc1 = stream.join("a1.lrc");
        let part2 = stream.join("a2.part");
        std::fs::write(&lrc1, b"lyric").unwrap();
        std::fs::write(&part2, b"partial").unwrap();

        let st = AppState::load(dir.clone());
        let mk_online = |id: &str, fp: &Path, cached_at: i64| Song {
            id: id.into(),
            filepath: fp.to_string_lossy().to_string(),
            title: id.into(),
            online: Some(crate::state::OnlineMeta {
                source_id: "netease".into(), track_id: id.into(), key: format!("netease:{id}"), cached_at, quality: "high".into(),
            }),
            ..Default::default()
        };
        st.write(|d| {
            d.songs = vec![mk_online("a1", &a1, 100), mk_online("a2", &a2, 999)];
            d.playlists.push(crate::state::Playlist {
                id: "pl".into(), name: "在线收藏".into(), song_ids: vec!["a1".into(), "a2".into()],
            });
        });

        // LRU 限额设为 250 字节（总音频 400 字节）：淘汰 cached_at 最旧（100）的 a1.mp3，保留较新的 a2.mp3
        crate::online::enforce_cache_limit_with(&st, 250);
        assert!(!a1.exists(), "LRU 应淘汰最旧未使用的音频缓存 a1.mp3");
        assert!(a2.exists(), "较新缓存 a2.mp3 保留");
        assert!(lrc1.is_file(), "歌词 .lrc 不作为 LRU 音频文件被淘汰");
        assert!(part2.is_file(), "下载临时 .part 文件不进入 LRU 淘汰");
        assert_eq!(st.read(|d| d.songs.len()), 2, "LRU 清理缓存介质后曲库在线歌记录全部保留");
        assert_eq!(st.read(|d| d.playlists[0].song_ids.clone()), vec!["a1", "a2"], "歌单引用一首不少");
        // 未缓存的在线歌标 missing=true（列表置灰显示缺失），仍有缓存的不标
        assert!(st.read(|d| d.songs.iter().find(|s| s.id == "a1").unwrap().missing), "被 LRU 淘汰缓存的 a1 应标缺失置灰");
        assert!(!st.read(|d| d.songs.iter().find(|s| s.id == "a2").unwrap().missing), "仍有缓存的 a2 不应标缺失");

        // 手动清理缓存：删剩余音频 a2，不碰曲库与歌单，但把 a2 也同步标为未缓存缺失
        let r = crate::online::clear_cache(&st);
        assert!(!a2.exists(), "手动清理已移除剩余音频缓存");
        assert_eq!(r["removedSongs"].as_u64(), Some(0), "清理缓存不移除在线歌记录");
        assert_eq!(st.read(|d| d.songs.len()), 2, "手动清理后曲库记录仍全部保留");
        assert_eq!(st.read(|d| d.playlists[0].song_ids.clone()), vec!["a1", "a2"]);
        assert!(st.read(|d| d.songs.iter().all(|s| s.missing)), "清理全部缓存后两首在线歌都应显示缺失置灰");
        // 在线歌标缺失绝不进入体检「缺失文件」红点（避免误删收藏）
        assert_eq!(crate::library_health::detail("missing", &st.read(|d| d.songs.clone())).count, 0);

        // 模拟再次播放自动重新缓存 a2 成功（缓存文件落盘）→ 同步后仅 a2 恢复可播不置灰，a1 仍保持未缓存标记
        std::fs::write(&a2, b"recached bytes").unwrap();
        crate::online::sync_online_cache_missing(&st);
        assert!(!st.read(|d| d.songs.iter().find(|s| s.id == "a2").unwrap().missing), "重新缓存成功后 a2 应取消缺失置灰");
        assert!(st.read(|d| d.songs.iter().find(|s| s.id == "a1").unwrap().missing), "仍未缓存的 a1 继续保持缺失置灰");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_for_play_relocates_or_marks_missing_live() {
        // 布局：dir/appdata 为应用数据目录，dir/music_a 与 dir/music_b 为其兄弟目录（不被数据目录隔离规则跳过）
        let root = temp_dir("resolve_play_live");
        let data_dir = root.join("appdata");
        let lib_a = root.join("music_a");
        let lib_b = root.join("music_b");
        let outside_dir = root.join("outside_not_imported");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_a).unwrap();
        std::fs::create_dir_all(&lib_b).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let st = AppState::load(data_dir.clone());
        st.set_setting(
            "importedFolders",
            serde_json::json!([lib_a.to_string_lossy(), lib_b.to_string_lossy()]),
        );

        let p_orig = lib_a.join("实时核验曲目.mp3");
        write_tagged_mp3(&p_orig, "实时核验曲目", "歌手", "专辑");
        let song = make_song(&st, &p_orig.to_string_lossy()).unwrap();
        let sid = song.id.clone();
        st.write(|d| {
            d.songs.push(song.clone());
            d.playlists.push(crate::state::Playlist {
                id: "pl1".into(),
                name: "测试歌单".into(),
                song_ids: vec![sid.clone()],
            });
        });
        st.save_library_blocking();

        // ① 原路径在 → ok
        let (status, s1) = resolve_song_for_play_inner(&st, &sid).unwrap();
        assert_eq!(status, "ok");
        assert_eq!(s1.unwrap().filepath, p_orig.to_string_lossy());

        // ② 软件开着时外部移到另一已导入文件夹（不先重扫，直接点播放触发预检）→ relocated
        let p_b = lib_b.join("实时核验曲目.mp3");
        std::fs::rename(&p_orig, &p_b).unwrap();
        let (status, s2) = resolve_song_for_play_inner(&st, &sid).unwrap();
        assert_eq!(status, "relocated");
        let s2 = s2.unwrap();
        assert_eq!(s2.id, sid, "自动重定位必须保留原 Song.id");
        assert_eq!(path_key(&s2.filepath), path_key(&p_b.to_string_lossy()));
        assert!(!s2.missing);
        assert_eq!(st.read(|d| d.playlists[0].song_ids.clone()), vec![sid.clone()], "歌单引用不断");

        // ③ 外部移出所有已导入文件夹 → missing 软标记，不物理删、歌单保留
        let p_out = outside_dir.join("实时核验曲目.mp3");
        std::fs::rename(&p_b, &p_out).unwrap();
        let (status, s3) = resolve_song_for_play_inner(&st, &sid).unwrap();
        assert_eq!(status, "missing");
        assert!(s3.unwrap().missing);
        assert_eq!(st.read(|d| d.songs.len()), 1, "缺失曲目不得被物理删除");
        assert!(st.read(|d| d.songs[0].missing));
        assert_eq!(st.read(|d| d.playlists[0].song_ids.clone()), vec![sid.clone()]);

        // ④a 外部移回 lib_a（当前记录 filepath 是 lib_b）→ 自动 relink 找回 lib_a 并清掉 missing
        std::fs::rename(&p_out, &p_orig).unwrap();
        let (status, s4) = resolve_song_for_play_inner(&st, &sid).unwrap();
        assert_eq!(status, "relocated");
        assert_eq!(path_key(&s4.unwrap().filepath), path_key(&p_orig.to_string_lossy()));
        assert!(!st.read(|d| d.songs[0].missing));

        // ④b 再移出导入目录标 missing 后，放回到当前记录的 filepath 原位 → 直接返回 ok 且清标
        std::fs::rename(&p_orig, &p_out).unwrap();
        let (status, _) = resolve_song_for_play_inner(&st, &sid).unwrap();
        assert_eq!(status, "missing");
        std::fs::rename(&p_out, &p_orig).unwrap();
        let (status, s4b) = resolve_song_for_play_inner(&st, &sid).unwrap();
        assert_eq!(status, "ok");
        assert!(!s4b.unwrap().missing);
        assert!(!st.read(|d| d.songs[0].missing));

        // 落盘持久化核验（重启后状态一致）
        let reloaded = AppState::load(data_dir.clone());
        assert!(!reloaded.read(|d| d.songs[0].missing));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn external_rename_relinks_by_fingerprint_and_prunes_ghost_duplicates() {
        let root = temp_dir("external_relink");
        let data_dir = root.join("appdata");
        let lib_a = root.join("music_a");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_a).unwrap();
        let st = AppState::load(data_dir.clone());
        st.set_setting("importedFolders", serde_json::json!([lib_a.to_string_lossy()]));

        let f_orig = lib_a.join("扎西尕尔 - 美丽的神话 不灭亦不休.mp3");
        write_tagged_mp3(&f_orig, "美丽的神话（不灭亦不休）", "扎西尕尔", "美丽的神话");
        let song = make_song(&st, &f_orig.to_string_lossy()).unwrap();
        let sid = song.id.clone();
        assert!(song.duration > 0, "测试样本应有时长");
        st.write(|d| {
            d.songs.push(song.clone());
            d.playlists.push(crate::state::Playlist {
                id: "pl1".into(), name: "收藏".into(), song_ids: vec![sid.clone()],
            });
        });

        // ① 外部在资源管理器里改文件名（加【】，文件名不再相同）→ 指纹 relink 接回原 id，不产生第二条
        let f_renamed = lib_a.join("扎西尕尔 - 美丽的神话 【不灭亦不休】.mp3");
        std::fs::rename(&f_orig, &f_renamed).unwrap();
        let disk = collect_disk_audio_files(&st, &[lib_a.to_string_lossy().to_string()]);
        reconcile_local_missing(&st, &[lib_a.to_string_lossy().to_string()], &disk);
        let imp = import_paths(&st, disk);
        assert_eq!(imp.added, 0, "外部改名文件 relink 后不得再被当新歌导入");
        assert_eq!(st.read(|d| d.songs.len()), 1, "外部改文件名后曲库仍只有 1 条索引");
        let s_now = st.read(|d| d.songs[0].clone());
        assert_eq!(s_now.id, sid, "必须保留原 Song.id");
        assert_eq!(path_key(&s_now.filepath), path_key(&f_renamed.to_string_lossy()));
        assert!(!s_now.missing);
        assert_eq!(st.read(|d| d.playlists[0].song_ids.clone()), vec![sid.clone()]);

        // ② 模拟历史存量幽灵 missing 记录（同目录、时长与在盘新记录一致）→ 合并清理且不再误报重复曲目
        let ghost = Song {
            id: "ghost_old_id".into(),
            filepath: lib_a.join("扎西尕尔 - 美丽的神话 不灭亦不休_旧路径已消失.mp3").to_string_lossy().to_string(),
            title: s_now.title.clone(),
            artist: s_now.artist.clone(),
            duration: s_now.duration,
            missing: true,
            ..Default::default()
        };
        st.write(|d| {
            d.songs.push(ghost);
            d.playlists[0].song_ids.push("ghost_old_id".into());
        });
        // 排除 missing 后：幽灵存在时体检重复曲目也不应把它算成第 2 首
        assert_eq!(crate::library_health::detail("duplicate", &st.read(|d| d.songs.clone())).count, 0);
        let pruned = prune_superseded_missing(&st);
        assert_eq!(pruned, 1, "同目录时长一致的存量幽灵 missing 应被合并清理");
        assert_eq!(st.read(|d| d.songs.len()), 1);
        assert_eq!(st.read(|d| d.playlists[0].song_ids.clone()), vec![sid.clone()], "歌单引用合并回原曲不丢失");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn align_meta_names_preserves_all_symbols_and_syncs_lyric_and_writes_empty_title() {
        let root = temp_dir("align_meta_names");
        let data_dir = root.join("appdata");
        let music = root.join("align_music");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&music).unwrap();
        let st = AppState::load(data_dir.clone());

        // A：内嵌歌名含下划线/英文括号/中文括号/【】/横杠等全部符号 → 文件名必须原样变成它，一个符号都不丢
        let f_a = music.join("乱七八糟旧文件名.mp3");
        let rich_title = "歌_名 (现场版)（治愈） - Live【DJ】& More";
        write_tagged_mp3(&f_a, rich_title, "歌手甲", "专辑X");
        // 关联一个名字与音频 stem 不同的歌词文件，验证跟随改名
        let lrc_a = music.join("自定义名字的旧歌词.lrc");
        std::fs::write(&lrc_a, "[00:01.00]测试歌词").unwrap();
        let mut sa = make_song(&st, &f_a.to_string_lossy()).unwrap();
        sa.lrc_path = lrc_a.to_string_lossy().to_string();

        // B：无内嵌 title 标签 → 把文件名原样写进内嵌 title（文件名不动）
        let f_b = music.join("纯文件名_含（括号）[标记]-测试.mp3");
        write_tagged_mp3(&f_b, "", "歌手乙", "");
        let sb = make_song(&st, &f_b.to_string_lossy()).unwrap();
        assert!(crate::download::tagging::read_track_meta(&f_b.to_string_lossy()).and_then(|m| m.title).unwrap_or_default().is_empty());

        // C：已一致 → 不应出现在体检维度里
        let f_c = music.join("已经一致.mp3");
        write_tagged_mp3(&f_c, "已经一致", "歌手丙", "");
        let sc = make_song(&st, &f_c.to_string_lossy()).unwrap();

        st.write(|d| d.songs = vec![sa.clone(), sb.clone(), sc.clone()]);
        let before_dim = crate::library_health::detail("metaname", &st.read(|d| d.songs.clone()));
        assert_eq!(before_dim.count, 2, "只有 A、B 应被体检「歌名与文件名不同」检出");

        let (renamed, wrote, failed) = align_meta_names_inner(&st, &[]);
        assert_eq!(failed.len(), 0, "不应有失败: {failed:?}");
        assert_eq!(renamed, 1);
        assert_eq!(wrote, 1);

        let expected_a = music.join(format!("{rich_title}.mp3"));
        assert!(expected_a.is_file(), "文件名必须精确保留全部括号/下划线/【】/& 符号: {}", expected_a.display());
        assert!(!f_a.exists());
        let meta_a = crate::download::tagging::read_track_meta(&expected_a.to_string_lossy()).unwrap();
        assert_eq!(meta_a.title.as_deref(), Some(rich_title), "改文件名不得改动文件内嵌歌名标签");
        let s_a_after = st.read(|d| d.songs.iter().find(|x| x.id == sa.id).unwrap().clone());
        assert_eq!(path_key(&s_a_after.filepath), path_key(&expected_a.to_string_lossy()));
        assert_eq!(s_a_after.id, sa.id, "按 id 原位更新路径，不换 id");
        let expected_lrc = music.join(format!("{rich_title}.lrc"));
        assert!(expected_lrc.is_file(), "关联歌词必须跟随改名到新文件名 stem");
        assert_eq!(path_key(&s_a_after.lrc_path), path_key(&expected_lrc.to_string_lossy()));
        assert!(!lrc_a.exists());

        assert!(f_b.is_file(), "写入标签分支不得改动原文件名");
        let meta_b = crate::download::tagging::read_track_meta(&f_b.to_string_lossy()).unwrap();
        assert_eq!(meta_b.title.as_deref(), Some("纯文件名_含（括号）[标记]-测试"), "无内嵌歌名时应把原文件名（含符号）写进 title");
        assert_eq!(meta_b.artist.as_deref(), Some("歌手乙"), "写 title 不得误改歌手等其他标签");

        let after_dim = crate::library_health::detail("metaname", &st.read(|d| d.songs.clone()));
        assert_eq!(after_dim.count, 0, "一键对齐后该体检维度应清零");

        // D：目标文件名已被其它文件占用 → 跳过不覆盖、记 failed、不改索引
        let f_d1 = music.join("冲突旧名1.mp3");
        write_tagged_mp3(&f_d1, "已占用目标名", "甲", "");
        let f_d2 = music.join("已占用目标名.mp3");
        write_tagged_mp3(&f_d2, "另一首内容占位", "乙", "");
        let s_d1 = make_song(&st, &f_d1.to_string_lossy()).unwrap();
        let s_d2 = make_song(&st, &f_d2.to_string_lossy()).unwrap();
        // 把 f_d2 的内部 title 改成别的，但它文件名已经是「已占用目标名.mp3」
        st.write(|d| {
            d.songs.push(s_d1.clone());
            d.songs.push(s_d2);
        });
        let before_bytes = std::fs::read(&f_d2).unwrap();
        let (_, _, failed2) = align_meta_names_inner(&st, &[s_d1.id.clone()]);
        assert_eq!(failed2.len(), 1, "目标文件已存在应拒绝覆盖并记入 failed");
        assert_eq!(std::fs::read(&f_d2).unwrap(), before_bytes, "冲突目标文件内容绝不能被改动");
        assert!(f_d1.is_file(), "冲突时源文件保持原名不动");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_apply_syncs_lyric_filename_and_undo_restores_it() {
        let root = temp_dir("rename_lrc_sync");
        let st = AppState::load(root.clone());
        let music = root.join("music_sub"); // 独立子目录不影响 AppState 测试（不扫盘）
        std::fs::create_dir_all(&music).unwrap();

        // ① 原索引 lrc_path 为空，但目录下有同 stem 歌词 → 批量改名必须一起改成新名，并写回索引 lrc_path
        let a1 = music.join("歌_一【DJ】.mp3");
        write_tagged_mp3(&a1, "歌 一", "五年", "");
        let l1 = music.join("歌_一【DJ】.lrc");
        std::fs::write(&l1, "[00:01.00]第一句").unwrap();
        let mut s1 = make_song(&st, &a1.to_string_lossy()).unwrap();
        s1.lrc_path = String::new();

        // ② 关联了一个不同 stem 的歌词（原音频是【】括号，歌词是圆括号+歌手后缀）→ 批量改名也必须带着它一起改
        let a2 = music.join("一生相伴【治愈版】 - 情的风铃.mp3");
        write_tagged_mp3(&a2, "一生相伴最难得（治愈版）", "情的风铃", "");
        let l2 = music.join("一生相伴最难得（治愈版） - 情的风铃.lrc");
        std::fs::write(&l2, "[00:02.00]人间情多").unwrap();
        let mut s2 = make_song(&st, &a2.to_string_lossy()).unwrap();
        s2.lrc_path = l2.to_string_lossy().to_string();

        st.write(|d| d.songs = vec![s1.clone(), s2.clone()]);

        let items = vec![
            crate::rename::RenamePlanItem {
                id: s1.id.clone(),
                old_name: "歌_一【DJ】.mp3".into(),
                new_name: "歌 一.mp3".into(),
                old_path: a1.to_string_lossy().to_string(),
                new_path: music.join("歌 一.mp3").to_string_lossy().to_string(),
                status: "ok".into(),
                message: String::new(),
                template: "titleOnly".into(),
            },
            crate::rename::RenamePlanItem {
                id: s2.id.clone(),
                old_name: "一生相伴【治愈版】 - 情的风铃.mp3".into(),
                new_name: "一生相伴最难得（治愈版）.mp3".into(),
                old_path: a2.to_string_lossy().to_string(),
                new_path: music.join("一生相伴最难得（治愈版）.mp3").to_string_lossy().to_string(),
                status: "ok".into(),
                message: String::new(),
                template: "titleOnly".into(),
            },
        ];
        let res = rename_apply_inner(&st, items);
        assert_eq!(res.outcome.renamed, 2, "两首音频都应改名成功: {:?}", res.outcome.failed);
        assert_eq!(res.outcome.failed.len(), 0);

        let new_a1 = music.join("歌 一.mp3");
        let new_l1 = music.join("歌 一.lrc");
        assert!(new_a1.is_file() && new_l1.is_file(), "原索引无 lrc_path 的同名歌词也必须同步改名: {}", new_l1.display());
        assert!(!l1.exists());
        let song1_now = res.snapshot.songs.iter().find(|s| s.id == s1.id).unwrap();
        assert_eq!(path_key(&song1_now.lrc_path), path_key(&new_l1.to_string_lossy()), "歌词新路径必须写回索引");

        let new_a2 = music.join("一生相伴最难得（治愈版）.mp3");
        let new_l2 = music.join("一生相伴最难得（治愈版）.lrc");
        assert!(new_a2.is_file() && new_l2.is_file(), "不同 stem 的关联歌词也必须同步改名到新音频名");
        assert!(!l2.exists(), "旧名字歌词文件已被搬走");
        let song2_now = res.snapshot.songs.iter().find(|s| s.id == s2.id).unwrap();
        assert_eq!(path_key(&song2_now.lrc_path), path_key(&new_l2.to_string_lossy()));
        assert!(crate::audio_meta::find_matching_lrc(&song2_now.filepath).is_some(), "改完后同名歌词查找立即可命中");

        // 撤销：音频与歌词文件名必须全部还原到进入前状态
        let undo_rep = rename_undo_inner(&st).expect("撤销应成功");
        assert_eq!(undo_rep.failed, 0, "撤销歌词不应失败");
        assert!(a1.is_file() && l1.is_file(), "撤销后 s1 音频与原歌词名都应恢复");
        assert!(!new_l1.exists());
        assert!(a2.is_file() && l2.is_file(), "撤销后 s2 音频与原关联歌词名都应恢复");
        assert!(!new_l2.exists());
        let s2_undo = undo_rep.snapshot.songs.iter().find(|s| s.id == s2.id).unwrap();
        assert_eq!(path_key(&s2_undo.lrc_path), path_key(&l2.to_string_lossy()), "撤销后索引 lrc_path 必须还原为原歌词路径");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 删除本地文件时必须连带把绑定歌词移入回收站，同时绝不误删共享歌词、其它保留歌曲与非歌词文件。
    #[test]
    fn delete_local_files_removes_bound_lyrics_and_keeps_shared() {
        if !cfg!(windows) {
            return; // 回收站目前仅 Windows 实现
        }
        let dir = temp_dir("delete_with_lrc");
        let music = dir.join("music");
        let outside_dir = dir.join("outside_lyrics");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        // A：同名 .lrc + 同目录绑定但不同名的 .lrc，外加同名 .txt（绝不能删）
        let a_mp3 = music.join("下载歌A.mp3");
        std::fs::write(&a_mp3, b"fake-audio-a").unwrap();
        let a_lrc = music.join("下载歌A.lrc");
        std::fs::write(&a_lrc, "[00:01]A").unwrap();
        let a_custom = music.join("歌手 - 歌A歌词.lrc");
        std::fs::write(&a_custom, "[00:01]custom").unwrap();
        let a_txt = music.join("下载歌A.txt");
        std::fs::write(&a_txt, "说明文档").unwrap();

        // B：与 A 同目录，但完全独立的保留歌曲
        let b_mp3 = music.join("保留歌B.mp3");
        std::fs::write(&b_mp3, b"fake-audio-b").unwrap();
        let b_lrc = music.join("保留歌B.lrc");
        std::fs::write(&b_lrc, "[00:01]B").unwrap();

        // C：外部目录绑定歌词（放在 outside_dir 的独立文件），验证跨目录不删
        let c_mp3 = music.join("跨目录歌C.mp3");
        std::fs::write(&c_mp3, b"fake-audio-c").unwrap();
        let c_ext_lrc = outside_dir.join("外部存放的歌C.lrc");
        std::fs::write(&c_ext_lrc, "[00:01]C").unwrap();

        // D：音频已被外部删除的孤儿记录（missing），目录里残留同名歌词
        let d_mp3 = music.join("孤儿歌D.mp3");
        let d_lrc = music.join("孤儿歌D.lrc");
        std::fs::write(&d_lrc, "[00:01]orphan").unwrap();

        let st = AppState::load(dir.clone());
        st.set_setting("importedFolders", serde_json::json!([music.to_string_lossy()]));
        let mk = |p: &std::path::Path, lrc: &std::path::Path| {
            let mut s = Song {
                id: crate::state::new_id(),
                title: p.file_stem().unwrap().to_string_lossy().to_string(),
                filepath: p.to_string_lossy().to_string(),
                lrc_path: if lrc.to_string_lossy().is_empty() { String::new() } else { lrc.to_string_lossy().to_string() },
                duration: 0,
                ..Default::default()
            };
            s.missing = !p.exists();
            s
        };
        let sa = mk(&a_mp3, &a_custom);
        let sb = mk(&b_mp3, &b_lrc);
        let sc = mk(&c_mp3, &c_ext_lrc);
        let sd = mk(&d_mp3, &d_lrc);
        let (ida, idb, idc, idd) = (sa.id.clone(), sb.id.clone(), sc.id.clone(), sd.id.clone());
        st.write(|d| {
            d.songs = vec![sa, sb, sc, sd];
            d.playlists.push(crate::state::Playlist {
                id: "pl1".into(),
                name: "测试歌单".into(),
                song_ids: vec![ida.clone(), idb.clone(), idc.clone(), idd.clone()],
            });
        });

        // 删除 A、C、D，保留 B
        let rep = delete_local_files_inner(&st, &[ida.clone(), idc.clone(), idd.clone()]);
        assert_eq!(rep.trashed, 2, "A 和 C 的音频进回收站，D 音频本就不存在");
        assert_eq!(rep.missing, 1, "D 计入 missing");
        assert_eq!(rep.skipped, 0);
        assert_eq!(rep.trashed_lyrics, 3, "A 的同名+自定义绑定歌词 2 个 + D 的孤儿歌词 1 个应进回收站");

        assert!(!a_mp3.exists() && !a_lrc.exists() && !a_custom.exists(), "A 音频与两个绑定歌词都应已删除");
        assert!(a_txt.is_file(), "非歌词 .txt 文件绝不动");
        assert!(!d_lrc.exists(), "D 的孤儿残留歌词必须清掉");
        assert!(c_ext_lrc.is_file(), "位于音频目录之外的绑定歌词绝不删（防误删外部歌词库）");
        assert!(b_mp3.is_file() && b_lrc.is_file(), "未删除的 B 音频和歌词必须完整保留");

        let left = st.read(|d| d.songs.iter().map(|s| s.id.clone()).collect::<Vec<_>>());
        assert_eq!(left, vec![idb.clone()], "索引只保留 B");
        assert_eq!(
            st.read(|d| d.playlists[0].song_ids.clone()),
            vec![idb],
            "歌单引用同步只保留 B"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
