//! 在线收听（边下边播 · 本地缓存）：把「搜索结果 → 可播音频缓存文件」这条链路封装起来。
//!
//! 设计（2026-12-17 用户确认）：
//! - **缓存文件即本地歌曲**：下载到 `<数据目录>/stream/<id>.<ext>`，播放引擎直接播它；
//!   缓存保留到磁盘（上限 1GB，LRU 淘汰），重启后仍能播放，和普通本地歌一样。
//! - **先预检再入列**：`online_add` 先取链（320k 优先）→ Range 拉前 64KB 验证真是音频
//!   （魔数）→ 通过才写入缓存与音乐库；失败不入列。
//! - **音质**：在线收听固定 320k 优先（不跟下载音质偏好）；如果用户之后下载了同一首歌
//!   的更高音质，按下载流程替换（下载完成后移除对应的在线歌）。
//! - **冲突**：
//!   - 同一首歌再次「在线收听」→ 复用已有歌（缓存完好就返回 already）；
//!   - 已下载为本地歌曲 → 直接返回已有本地歌（不新建在线歌）；
//!   - 在线歌后来被下载 → `library_dedupe_online` 清理（在下载完成回调里调用）。
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::download::http;
use crate::download::Quality;
use crate::state::{new_id, now_ts, path_key, AppState, OnlineMeta, Song};

/// 在线缓存目录
pub fn stream_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("stream")
}

/// 在线缓存上限：1GB（超出按 cached_at 最旧淘汰）
pub const CACHE_LIMIT_BYTES: u64 = 1024 * 1024 * 1024;

/// 去重键：platform + track_id
pub fn online_key(source_id: &str, track_id: &str) -> String {
    format!("{}:{}", source_id.trim().to_ascii_lowercase(), track_id.trim())
}

/// 在线收听优先音质链（320k 优先；只有更低/更高时才降/升）
fn online_quality_chain() -> Vec<Quality> {
    vec![Quality::High, Quality::Standard, Quality::Lossless, Quality::Master]
}

/// 音频魔数判断（前 12 字节）
pub fn sniff_audio(head: &[u8]) -> Option<&'static str> {
    if head.len() < 4 {
        return None;
    }
    // ID3 → mp3
    if &head[0..3] == b"ID3" {
        return Some("mp3");
    }
    // fLaC
    if &head[0..4] == b"fLaC" {
        return Some("flac");
    }
    // RIFF....WAVE
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        return Some("wav");
    }
    // OggS
    if &head[0..4] == b"OggS" {
        return Some("ogg");
    }
    // MPEG 帧同步（0xFF Ex/Fx）
    if head[0] == 0xFF && (head[1] & 0xE0) == 0xE0 {
        return Some("mp3");
    }
    // ADTS AAC（0xFF F1/F9）
    if head[0] == 0xFF && (head[1] & 0xF0) == 0xF0 {
        return Some("aac");
    }
    None
}

/// 探测直链是否为可用音频（Range 拉前 64KB，看魔数）。
/// 返回 Ok(Some(ext)) 说明能听。
pub(crate) fn probe_url(client: &reqwest::blocking::Client, url: &str, referer: &str) -> Result<Option<String>, String> {
    let mut req = client
        .get(url)
        .header("Range", "bytes=0-65535")
        .header("User-Agent", http::ua_pc());
    if !referer.is_empty() {
        req = req.header("Referer", referer);
    }
    let mut resp = req.send().map_err(|e| format!("请求失败: {e}"))?;
    let status = resp.status().as_u16();
    if status != 200 && status != 206 {
        return Err(format!("服务器返回 {status}"));
    }
    let mut buf = vec![0u8; 65536];
    let mut n = 0usize;
    while n < buf.len() {
        match resp.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) => return Err(format!("读取失败: {e}")),
        }
    }
    let head = &buf[..n.min(12)];
    match sniff_audio(head) {
        Some(ext) => Ok(Some(ext.to_string())),
        None => Err("返回内容不是音频".into()),
    }
}

/// 把 URL 流式下载到缓存文件（带 referer/参考 UA，无进度回调；由调用方在后台线程跑）
fn download_cache(
    client: &reqwest::blocking::Client,
    url: &str,
    referer: &str,
    dest: &Path,
    cancelled: impl FnMut() -> bool,
) -> Result<u64, String> {
    let tmp = dest.with_extension("part");
    let _ = std::fs::remove_file(&tmp);
    match http::download_to_file_with_ua(client, url, referer, "", &tmp, |_d, _t| {}, cancelled) {
        Ok(_) => {
            let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
            std::fs::rename(&tmp, dest).map_err(|e| format!("落盘失败: {e}"))?;
            Ok(size)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e.message())
        }
    }
}

/// 结果结构（JSON 返回前端）
pub fn add_result_json(kind: &str, song: &Song, message: &str) -> serde_json::Value {
    json!({
        "kind": kind,           // added / already / exists_local / failed
        "message": message,
        "song": song,
    })
}

/// 在线收听入口：`online_add(sourceId, trackId, title, artist, album, coverUrl, durationSecs)`
///
/// 返回：
/// - `added`：新建在线歌（缓存文件已就绪）
/// - `already`：这首歌已在在线歌里且缓存完好（直接返回它）
/// - `exists_local`：已有本地下载版（返回本地歌，不新建）
/// - `failed`：取链/预检/下载失败（不入列），message 说明原因
#[allow(clippy::too_many_arguments)] // Tauri IPC 参数列表对应前端字段
pub fn online_add_via_dir(
    source_id: &str,
    track_id: &str,
    title: &str,
    artist: &str,
    album: &str,
    cover_url: &str,
    duration_secs: u64,
    state: &AppState,
) -> serde_json::Value {
    online_add_impl(state, source_id, track_id, title, artist, album, cover_url, duration_secs)
}

#[allow(clippy::too_many_arguments)]
fn online_add_impl(
    state: &AppState,
    source_id: &str,
    track_id: &str,
    title: &str,
    artist: &str,
    album: &str,
    cover_url: &str,
    duration_secs: u64,
) -> serde_json::Value {
    let key = online_key(source_id, track_id);
    let nc = |s: &str| s.trim().to_lowercase();

    // 1) 已有同 online key 的在线歌？
    // 🔴 2026-12-30 修复：缓存文件丢失时**绝不先删旧记录**。
    //    旧做法是「先删库记录并 save_library → 再联网取链下载」，一旦取链/下载失败，
    //    在线歌就从曲库和歌单里永久丢失；重建成功换新 id 也会让歌单里的旧 id 失效。
    //    现在保留旧记录（reuse_old），复用原 id 下载，全部成功后才原位替换；失败原样保留。
    let mut reuse_old: Option<Song> = None;
    if let Some(hit) = state.read(|d| {
        d.songs
            .iter()
            .find(|s| s.online.as_ref().map(|o| o.key == key).unwrap_or(false))
            .cloned()
    }) {
        if !hit.filepath.is_empty() && Path::new(&hit.filepath).is_file() {
            // 真 LRU：命中已有缓存时刷新最近使用时间 cached_at（60 秒节流落盘，避免频繁写库）
            let mut fresh_hit = hit.clone();
            let mut touched = false;
            if fresh_hit.missing {
                // 本地缓存文件确认存在 → 清除「未缓存缺失」置灰标记
                fresh_hit.missing = false;
                touched = true;
            }
            if let Some(om) = &mut fresh_hit.online {
                let now = now_ts();
                if now - om.cached_at >= 60 {
                    om.cached_at = now;
                    touched = true;
                }
            }
            if touched {
                let updated_meta = fresh_hit.online.clone();
                let hid = fresh_hit.id.clone();
                state.write(|d| {
                    if let Some(s) = d.songs.iter_mut().find(|s| s.id == hid) {
                        s.online = updated_meta;
                        s.missing = false;
                    }
                });
                state.save_library();
            }
            return add_result_json("already", &fresh_hit, "已在歌曲列表中");
        }
        crate::logger::log(&format!(
            "[在线收听] 缓存暂缺，保留原在线索引尝试重新缓存：{} - {} (id={})",
            hit.title, hit.artist, hit.id
        ));
        reuse_old = Some(hit);
    }

    // 2) 已有本地下载版（按 标题+歌手 匹配，且是本地歌）？
    let title_n = nc(title);
    let artist_n = nc(artist);
    if let Some(local) = state.read(|d| {
        d.songs
            .iter()
            .find(|s| {
                s.online.is_none()
                    && !s.filepath.is_empty()
                    && Path::new(&s.filepath).is_file()
                    && nc(&s.title) == title_n
                    && (artist_n.is_empty() || nc(&s.artist) == artist_n)
            })
            .cloned()
    }) {
        return add_result_json("exists_local", &local, "已有本地下载版");
    }

    // 3) 取链（自定义音源优先，内置兜底；320k 优先）
    //    未启用自定义音源、或自定义音源未声明该平台/取链失败时，都尝试内置 adapter 兜底。
    let mut streams_opt: Option<Vec<crate::download::types::AudioStream>> = None;
    let mut custom_err: Option<String> = None;
    match crate::sources::try_resolve(source_id, track_id, title, artist, album, Quality::High) {
        Some(Ok(v)) if !v.is_empty() => streams_opt = Some(v),
        Some(Err(e)) => custom_err = Some(e),
        _ => {}
    }
    if streams_opt.is_none() {
        let creds = state.credentials.all();
        if let Some(v) = builtin_resolve(source_id, track_id, title, artist, album, &creds) {
            streams_opt = Some(v);
        }
    }
    let Some(streams) = streams_opt else {
        let msg = if let Some(e) = custom_err {
            format!("自定义音源与内置取链均未取得播放地址：{e}")
        } else if crate::sources::active_id().is_none() {
            "内置通道未取得可用播放地址（可在设置中启用自定义音源提高成功率）".to_string()
        } else {
            "当前音源未返回该平台可用链接，内置兜底也未成功".to_string()
        };
        return add_result_json("failed", &Song::default(), &msg);
    };

    // 4) 按「320k 优先」挑选能听的候选：预检第一个可用
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .connect_timeout(std::time::Duration::from_secs(10))
        .user_agent(http::ua_pc())
        .build()
    {
        Ok(c) => c,
        Err(e) => return add_result_json("failed", &Song::default(), &format!("网络初始化失败: {e}")),
    };
    let ordered: Vec<&crate::download::types::AudioStream> = {
        let want = online_quality_chain();
        let mut v: Vec<&crate::download::types::AudioStream> = Vec::new();
        for q in want {
            for s in &streams {
                if s.quality == q {
                    v.push(s);
                }
            }
        }
        for s in &streams {
            if !v.iter().any(|x| std::ptr::eq(*x, s)) {
                v.push(s);
            }
        }
        v
    };
    let mut picked: Option<(&crate::download::types::AudioStream, String)> = None;
    let mut last_err = String::new();
    for s in ordered {
        match probe_url(&client, &s.url, &s.referer) {
            Ok(Some(ext)) => {
                crate::sources::health::note_stream_url_result(&s.url, true, "");
                picked = Some((s, ext));
                break;
            }
            Ok(None) => {
                crate::sources::health::note_stream_url_result(&s.url, false, "返回内容不是音频");
                last_err = "返回内容不是音频".into();
            }
            Err(e) => {
                crate::sources::health::note_stream_url_result(&s.url, false, &e);
                last_err = e;
            }
        }
    }
    let Some((stream, ext)) = picked else {
        return add_result_json(
            "failed",
            &Song::default(),
            &format!("该歌曲无法在线收听：{last_err}"),
        );
    };

    // 5) 流式下载到缓存文件（边下边播的数据源）
    //    重建场景复用原 id：歌单 song_ids 里引用的就是这个 id，不变则歌单不断链。
    let id = reuse_old
        .as_ref()
        .map(|s| s.id.clone())
        .unwrap_or_else(new_id);
    let dir = stream_dir(&state.dir);
    let _ = std::fs::create_dir_all(&dir);
    let ext_clean = if ext.is_empty() { "mp3".to_string() } else { ext };
    let dest = dir.join(format!("{id}.{ext_clean}"));
    if let Err(e) = download_cache(&client, &stream.url, &stream.referer, &dest, || false) {
        crate::sources::health::note_stream_url_result(&stream.url, false, &format!("缓存下载失败：{e}"));
        return add_result_json("failed", &Song::default(), &format!("下载缓存失败：{e}"));
    }
    let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    if size < 1024 {
        let _ = std::fs::remove_file(&dest);
        crate::sources::health::note_stream_url_result(&stream.url, false, "下载缓存内容过小（<1KB）");
        return add_result_json("failed", &Song::default(), "缓存内容过小，可能不是有效音频");
    }
    // 5.2) 平台错误提示音哨兵（2026-12-26）：未登录/音源失效的酷我会返回一段
    //      合法 mp3 提示音（约 6 秒），魔数校验拦不住 → 用实际时长 vs 声明的
    //      duration_secs 识别，命中就删缓存并判失败（不入库）。
    if duration_secs > 0 {
        if let Some(actual_ms) = crate::download::quality::detect_error_prompt_file(
            &dest,
            duration_secs.saturating_mul(1000),
        ) {
            let _ = std::fs::remove_file(&dest);
            let msg = format!(
                "取到的是平台错误提示音（实际 {:.1}s，声明 {}s），可能是未登录或音源失效，请登录/更换音源后再试",
                actual_ms as f64 / 1000.0,
                duration_secs
            );
            crate::logger::log(&format!("[在线收听] {msg}"));
            crate::sources::health::note_stream_url_result(&stream.url, false, &msg);
            return add_result_json("failed", &Song::default(), &msg);
        }
    }

    // 5.5) 封面：有远程封面 URL → 下载并内嵌进缓存文件（列表/播放页的封面与本地歌一致）
    if !cover_url.trim().is_empty() {
        match crate::download::tagging::fetch_remote_cover(cover_url, "") {
            Ok(cover) => {
                if let Err(e) = crate::download::tagging::write_cover_only(&dest.to_string_lossy(), &cover) {
                    crate::logger::log(&format!("[在线收听] 封面内嵌失败（忽略）: {e}"));
                }
            }
            Err(e) => crate::logger::log(&format!("[在线收听] 封面下载失败（忽略）: {e}")),
        }
    }

    // 5.6) 歌词：读内置 adapter 的 lyric（网易/酷狗/QQ 都有），写成同目录 .lrc，
    //      这样播放时的 findLyric(cache path) 能直接找到
    let lrc_path = fetch_lyric_to_file(source_id, track_id, title, artist, album, &dest, &state.credentials.all());
    let lrc_path_str = lrc_path.unwrap_or_default();

    // 6) 入库：在线歌（filepath 指向缓存文件）
    //    重建场景原位更新同 id 记录并保留 added_at，歌单引用完全不受影响。
    let song = Song {
        id: id.clone(),
        filepath: dest.to_string_lossy().to_string(),
        title: title.to_string(),
        artist: artist.to_string(),
        album: album.to_string(),
        duration: duration_secs.saturating_mul(1000),
        lrc_path: lrc_path_str,
        added_at: reuse_old.as_ref().map(|o| o.added_at).unwrap_or_else(now_ts),
        online: Some(OnlineMeta {
            source_id: source_id.to_string(),
            track_id: track_id.to_string(),
            quality: format!("{:?}", stream.quality).to_ascii_lowercase(),
            cached_at: now_ts(),
            key: key.clone(),
        }),
        missing: false,
    };
    state.write(|d| {
        if let Some(existing) = d.songs.iter_mut().find(|s| s.id == id) {
            *existing = song.clone();
        } else {
            d.songs.push(song.clone());
        }
    });
    state.save_library();
    // 若重建后缓存扩展名变化导致路径不同，清理旧缓存残留（避免孤儿文件占 LRU 额度）
    if let Some(old) = &reuse_old {
        if !old.filepath.is_empty() && path_key(&old.filepath) != path_key(&song.filepath) {
            remove_cache_files(&old.filepath);
        }
    }
    crate::logger::log(&format!(
        "[在线收听] 已缓存并入库 {} - {} · {} ({size} bytes) → {}",
        song.title, song.artist, key, dest.display()
    ));
    // LRU：超过 1GB 淘汰最旧缓存
    enforce_cache_limit(state);
    add_result_json("added", &song, "已加入歌曲列表")
}

/// 内置 adapter 降级取链（暂时只有三家平台实现了内置 resolve；失败返回 None）。
/// 🔴 必须带登录凭据 `creds`（2026-12-30 修复：此前硬编码空 `Vec::new()`，导致已登录用户在在线收听内置兜底时
///    QQ 完全无 Cookie 取链失败、网易/酷狗拿不到会员音质——典型的「真登录、假取链」）。
fn builtin_resolve(
    source_id: &str,
    track_id: &str,
    title: &str,
    artist: &str,
    album: &str,
    creds: &[crate::download::credential::PlatformCredential],
) -> Option<Vec<crate::download::types::AudioStream>> {
    let _ = (title, artist, album);
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(http::ua_pc())
        .build()
        .ok()?;
    let adapter = crate::download::adapters::find_with(source_id, creds)?;
    let song = adapter
        .resolve_track(
            &client,
            track_id,
            &crate::download::types::normalize_chain(&[Quality::High, Quality::Standard, Quality::Low]),
        )
        .ok()?;
    if song.streams.is_empty() {
        None
    } else {
        Some(song.streams)
    }
}

/// 判断路径是否为在线音频缓存文件（只认音频扩展名；`.lrc` 歌词、`.part` 下载临时文件一律排除）
pub(crate) fn is_stream_audio_file(p: &Path) -> bool {
    if !p.is_file() {
        return false;
    }
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "mp3" | "flac" | "wav" | "ogg" | "aac" | "m4a" | "opus")
}

/// 当前引擎已装载的缓存文件受保护（**含暂停中**：只要文件仍是引擎当前装载路径就不删）。
fn cache_file_protected(path: &str, loaded: Option<&str>) -> bool {
    !path.is_empty()
        && loaded
            .map(|lp| !lp.is_empty() && lp.eq_ignore_ascii_case(path))
            .unwrap_or(false)
}

pub(crate) fn is_active_play_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    cache_file_protected(path, crate::native_playback::loaded_path().as_deref())
}

/// LRU 淘汰（2026-12-30 收藏与缓存解耦拍板）：
/// - 缓存音频总量超过 1GB 时，按 `online.cached_at`（最近使用时间）从最旧开始清理**音频缓存文件**；
/// - **只清理缓存介质，绝不删除曲库里的在线歌记录，绝不动任何自建歌单的引用** ——
///   下次播放该歌时由 `online_add` 的 `reuse_old` 机制自动重新下载缓存；
/// - `.lrc` 歌词与 `.part` 临时文件不纳入淘汰；当前引擎装载的文件（含暂停中）不淘汰。
pub fn enforce_cache_limit(state: &AppState) {
    enforce_cache_limit_with(state, CACHE_LIMIT_BYTES);
}

pub(crate) fn enforce_cache_limit_with(state: &AppState, limit_bytes: u64) {
    let dir = stream_dir(&state.dir);
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    // path_key → 最近使用时间（秒），优先取持久化的 cached_at，回退文件 mtime
    let cached_map: std::collections::HashMap<String, i64> = state.read(|d| {
        let mut m = std::collections::HashMap::new();
        for s in &d.songs {
            if let Some(o) = &s.online {
                m.insert(path_key(&s.filepath), o.cached_at);
            }
        }
        m
    });
    let mut files: Vec<(PathBuf, u64, i64)> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if !is_stream_audio_file(&p) {
            continue; // 跳过 .lrc / .part 等非音频文件
        }
        let meta = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let mtime_sec = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let last_used = cached_map
            .get(&path_key(&p.to_string_lossy()))
            .copied()
            .filter(|v| *v > 0)
            .unwrap_or(mtime_sec);
        files.push((p, meta.len(), last_used));
    }
    let total: u64 = files.iter().map(|f| f.1).sum();
    if total <= limit_bytes {
        return;
    }
    files.sort_by_key(|f| f.2);
    let mut remaining = total;
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;
    for (p, len, _) in files {
        if remaining <= limit_bytes {
            break;
        }
        if is_active_play_path(&p.to_string_lossy()) {
            continue;
        }
        if std::fs::remove_file(&p).is_ok() {
            remaining = remaining.saturating_sub(len);
            freed_bytes += len;
            removed_files += 1;
        }
    }
    if removed_files > 0 {
        // LRU 淘汰掉的在线歌缓存同步标 missing=true（置灰显示「缺失」），曲库与歌单保留
        sync_online_cache_missing(state);
        crate::logger::log(&format!(
            "[在线收听] LRU 仅清理音频缓存介质 {removed_files} 个（释放 {} MB），曲库索引与歌单引用全部保留",
            freed_bytes / (1024 * 1024)
        ));
    }
}

/// 同步在线歌的「本地缓存缺失」标记：当且仅当本地缓存音频文件不在磁盘上时 `missing = true`。
///
/// 口径（2026-12-30 用户拍板）：
/// - 清理在线缓存 / LRU 淘汰后，曲库与歌单引用保留，但这些在线歌要在列表里**置灰并显示「缺失」标记**；
/// - 与本地歌不同：在线歌 `missing=true` **不阻止播放**，点击时照常走 onlineAdd 自动重下缓存，重下成功后自动清回 `false`；
/// - 绝不删除 Song 记录或歌单引用。
pub fn sync_online_cache_missing(state: &AppState) -> usize {
    let pending: Vec<(String, bool, bool)> = state.read(|d| {
        d.songs
            .iter()
            .filter(|s| s.online.is_some())
            .map(|s| {
                let want_missing = s.filepath.is_empty() || !Path::new(&s.filepath).is_file();
                (s.id.clone(), s.missing, want_missing)
            })
            .filter(|(_, cur, want)| cur != want)
            .collect()
    });
    let n = pending.len();
    if n > 0 {
        state.write(|d| {
            for (id, _, want_missing) in &pending {
                if let Some(s) = d.songs.iter_mut().find(|s| &s.id == id) {
                    s.missing = *want_missing;
                }
            }
        });
        state.save_library();
    }
    n
}

/// 清理所有在线缓存（设置里「清理在线缓存」按钮，2026-12-30 解耦口径）：
/// 只删除音频缓存文件释放磁盘空间（当前引擎装载的曲目跳过），**不删除曲库在线歌记录、不动歌单引用**。
pub fn clear_cache(state: &AppState) -> serde_json::Value {
    let dir = stream_dir(&state.dir);
    let mut removed = 0usize;
    let mut freed_bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if !is_stream_audio_file(&p) {
                continue;
            }
            if is_active_play_path(&p.to_string_lossy()) {
                continue;
            }
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            if std::fs::remove_file(&p).is_ok() {
                removed += 1;
                freed_bytes += len;
            }
        }
    }
    // 清理后把本地已无缓存的在线歌同步标为 missing=true（列表置灰显示「缺失」，点击自动重下）
    let marked_missing = sync_online_cache_missing(state);
    crate::logger::log(&format!(
        "[在线收听] 已清理在线音频缓存 {removed} 个（释放 {} MB），曲库与歌单收藏保留（{marked_missing} 首未缓存已标灰，再次播放自动重下）",
        freed_bytes / (1024 * 1024)
    ));
    json!({ "removed": removed, "removedSongs": 0, "freedBytes": freed_bytes, "markedMissing": marked_missing })
}

/// 当前在线缓存占用（字节 + 文件数）
pub fn cache_stats(state: &AppState) -> serde_json::Value {
    let dir = stream_dir(&state.dir);
    let mut bytes = 0u64;
    let mut count = 0usize;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    bytes += m.len();
                    count += 1;
                }
            }
        }
    }
    json!({ "bytes": bytes, "files": count, "limit": CACHE_LIMIT_BYTES, "dir": dir.to_string_lossy() })
}

/// 下载完成后：若存在同 online key 的在线歌（用户下载了同一首的更高比特率/本地版），
/// 移除在线歌并删除其缓存文件（保留本地下载文件）。
/// 返回被移除的在线歌 id（供调用方替换歌单里的引用）。
pub fn remove_online_after_download(state: &AppState, source_id: &str, track_id: &str) -> Vec<String> {
    if source_id.is_empty() || track_id.is_empty() {
        return Vec::new();
    }
    let key = online_key(source_id, track_id);
    let mut removed_files: Vec<String> = Vec::new();
    let mut removed_ids: Vec<String> = Vec::new();
    state.write(|d| {
        d.songs.retain(|s| match &s.online {
            Some(o) if o.key == key => {
                removed_ids.push(s.id.clone());
                if !s.filepath.is_empty() {
                    removed_files.push(s.filepath.clone());
                }
                false
            }
            _ => true,
        });
    });
    for f in &removed_files {
        // 当前引擎正装载的缓存文件不删（保护在播/暂停曲目）
        if !is_active_play_path(f) {
            remove_cache_files(f);
        }
    }
    if !removed_files.is_empty() {
        state.save_library();
        crate::logger::log(&format!("[在线收听] 下载完成，移除同款在线歌并清理缓存: {key}"));
    }
    removed_ids
}

/// 下载完成入库时用：按 标题+歌手 找在线歌并移除（下载源可能和在线收听用的源不同）。
/// 返回被移除的在线歌 id。
/// 显式「重下高音质」专用：跨平台找同款在线歌并移除（严格校验歌手非空且时长差 ≤ 3 秒，
/// 避免把同名 Live 版/翻唱版或无歌手同名歌误并）。普通下载不调此函数（只按精确 online.key 原位继承）。
pub fn remove_online_after_download_by_meta(
    state: &AppState,
    title: &str,
    artist: &str,
    duration_ms: u64,
) -> Vec<String> {
    let tn = title.trim().to_lowercase();
    let an = artist.trim().to_lowercase();
    if tn.is_empty() || an.is_empty() {
        return Vec::new();
    }
    let mut removed_files: Vec<String> = Vec::new();
    let mut removed_ids: Vec<String> = Vec::new();
    state.write(|d| {
        d.songs.retain(|s| {
            let dur_match = duration_ms == 0
                || s.duration == 0
                || s.duration.abs_diff(duration_ms) <= 3_000;
            let hit = s.online.is_some()
                && s.title.trim().to_lowercase() == tn
                && s.artist.trim().to_lowercase() == an
                && dur_match;
            if hit {
                removed_ids.push(s.id.clone());
                if !s.filepath.is_empty() && Path::new(&s.filepath).is_file() {
                    removed_files.push(s.filepath.clone());
                }
            }
            !hit
        });
    });
    if !removed_ids.is_empty() {
        for f in &removed_files {
            if !is_active_play_path(f) {
                remove_cache_files(f);
            }
        }
        state.save_library();
        crate::logger::log(&format!("[在线收听] 重下高音质入库，移除跨源同款在线缓存: {title} - {artist}"));
    }
    removed_ids
}

/// 判定「旧文件该被新的高码率文件替换」：旧码率 > 0 且确实低于新码率。
/// 任一未知（0）都不替换 —— 宁可保留旧文件，也不能误删。
pub fn should_replace_low_bitrate(old_bitrate: u32, new_bitrate: u32) -> bool {
    old_bitrate > 0 && new_bitrate > old_bitrate
}

/// 「重下高音质」：新文件入库后，把库里**同歌名+歌手的低码率本地旧条目**移出索引，
/// 并尝试把旧文件送进回收站（绝不永久删除）。
///
/// 仅当新文件码率确实高于旧文件时才替换，避免误删等码率的已有文件。
/// 返回被移除的旧 id（供调用方把歌单 id 替换成新歌 id）。
/// 显式「重下高音质」专用替换（普通下载默认不调用）：
/// - 歌手非空且严格相等，双方时长已知时时长差 ≤ 3 秒（防误删不同版本）；
/// - 码率确实更高；不删除当前引擎装载中的文件；
/// - **只有成功送进回收站（或文件本就不存在）才真正移出索引**，trash 失败保留索引防重扫幽灵复活。
pub fn replace_low_bitrate_local(
    state: &AppState,
    new_id: &str,
    title: &str,
    artist: &str,
    new_bitrate: u32,
    new_duration_ms: u64,
) -> Vec<String> {
    let tn = title.trim().to_lowercase();
    let an = artist.trim().to_lowercase();
    if tn.is_empty() || an.is_empty() || new_bitrate == 0 {
        return Vec::new();
    }
    // 锁外收集候选并读码率判断，避免持锁做磁盘/回收站 IO
    let candidates: Vec<(String, String)> = state.read(|d| {
        d.songs
            .iter()
            .filter(|s| {
                s.id != new_id
                    && s.online.is_none()
                    && s.title.trim().to_lowercase() == tn
                    && s.artist.trim().to_lowercase() == an
                    && (new_duration_ms == 0
                        || s.duration == 0
                        || s.duration.abs_diff(new_duration_ms) <= 3_000)
            })
            .map(|s| (s.id.clone(), s.filepath.clone()))
            .collect()
    });
    let mut removed_ids: Vec<String> = Vec::new();
    for (id, fp) in candidates {
        if is_active_play_path(&fp) {
            continue; // 正在装载播放/暂停的文件绝不动
        }
        let old_br = crate::download::tagging::read_track_meta(&fp)
            .and_then(|m| m.bitrate)
            .unwrap_or(0);
        if !should_replace_low_bitrate(old_br, new_bitrate) {
            continue;
        }
        if !Path::new(&fp).is_file() {
            removed_ids.push(id);
            continue;
        }
        match crate::local_delete::trash(&fp) {
            Ok(_) => {
                crate::logger::log(&format!("[重下高音质] 旧低码率文件已移入回收站: {fp}"));
                removed_ids.push(id);
            }
            Err(e) => crate::logger::log(&format!(
                "[重下高音质] 旧低码率文件移回收站失败（保留索引）: {fp} · {e}"
            )),
        }
    }
    if !removed_ids.is_empty() {
        let set: std::collections::HashSet<String> = removed_ids.iter().cloned().collect();
        state.write(|d| {
            d.songs.retain(|s| !set.contains(&s.id));
        });
        state.save_library();
    }
    removed_ids
}

/// 在线歌被本地下载版替换后，把用户歌单里的旧 id **原位替换**成新本地歌 id。
///
/// 否则在线歌从 `d.songs` 移除后，歌单里会留下悬空 id，这首歌直接从歌单消失。
/// 目标 id 已存在时只删旧 id（去重），不打乱歌单其余顺序。
pub fn replace_song_ids_in_playlists(state: &AppState, old_ids: &[String], new_id: &str) {
    if old_ids.is_empty() || new_id.is_empty() {
        return;
    }
    state.write(|d| {
        for pl in &mut d.playlists {
            if !pl.song_ids.iter().any(|id| old_ids.contains(id)) {
                continue;
            }
            map_playlist_ids(&mut pl.song_ids, old_ids, new_id);
        }
    });
}

/// 原位替换 + 去重（纯函数，便于单测）
fn map_playlist_ids(song_ids: &mut Vec<String>, old_ids: &[String], new_id: &str) {
    let mut seen = std::collections::HashSet::new();
    let mut next = Vec::with_capacity(song_ids.len());
    for id in song_ids.drain(..) {
        let mapped = if old_ids.contains(&id) {
            new_id.to_string()
        } else {
            id
        };
        if seen.insert(mapped.clone()) {
            next.push(mapped);
        }
    }
    *song_ids = next;
}

#[cfg(test)]
mod cache_protect_tests {
    use super::cache_file_protected;

    #[test]
    fn protects_loaded_file_even_when_paused() {
        // 当前装载的文件无论正在播放还是暂停中都受保护（不再要求 playing == true）
        assert!(cache_file_protected("C:/stream/a.mp3", Some("c:/stream/A.mp3")));
        assert!(!cache_file_protected("C:/stream/a.mp3", Some("C:/stream/b.mp3")));
        assert!(!cache_file_protected("C:/stream/a.mp3", None));
        assert!(!cache_file_protected("", Some("C:/stream/a.mp3")));
    }
}

#[cfg(test)]
mod online_playlist_tests {
    use super::map_playlist_ids;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn replaces_old_id_in_place() {
        let mut ids = v(&["a", "old", "b", "c"]);
        map_playlist_ids(&mut ids, &v(&["old"]), "new");
        assert_eq!(ids, v(&["a", "new", "b", "c"]));
    }

    #[test]
    fn dedupes_when_new_id_already_present() {
        let mut ids = v(&["a", "new", "old", "b"]);
        map_playlist_ids(&mut ids, &v(&["old"]), "new");
        assert_eq!(ids, v(&["a", "new", "b"]));
    }

    #[test]
    fn handles_multiple_old_ids() {
        let mut ids = v(&["o1", "a", "o2", "b"]);
        map_playlist_ids(&mut ids, &v(&["o1", "o2"]), "new");
        assert_eq!(ids, v(&["new", "a", "b"]));
    }
}

/// 取歌词写到缓存文件旁 `<name>.lrc`，返回路径（无歌词返回 None）。
///
/// 优先级：**自定义音源脚本的平台 lyric（优先）→ 内置接口兜底**。
/// - 网易/酷狗/QQ：脚本 lyric（若声明）→ 内置 adapter 的 lyric。
/// - 酷我/咪咕：脚本 kw/mg 的 lyric → 内置公开接口（酷我 songinfoandlrc / 咪咕 search 接口）。
fn fetch_lyric_to_file(
    source_id: &str,
    track_id: &str,
    name: &str,
    artist: &str,
    album: &str,
    audio_path: &Path,
    creds: &[crate::download::credential::PlatformCredential],
) -> Option<String> {
    let text = fetch_lyric_text(source_id, track_id, name, artist, album, creds)?;
    let text = text.trim();
    if text.is_empty() || text.contains("纯音乐") {
        return None;
    }
    let lrc = audio_path.with_extension("lrc");
    if std::fs::write(&lrc, text.as_bytes()).is_err() {
        return None;
    }
    Some(lrc.to_string_lossy().to_string())
}

/// 歌词文本来源：脚本优先，内置兜底
fn fetch_lyric_text(
    source_id: &str,
    track_id: &str,
    name: &str,
    artist: &str,
    album: &str,
    creds: &[crate::download::credential::PlatformCredential],
) -> Option<String> {
    // 1) 脚本：当前音源声明了该平台的 lyric 动作
    if let Some(Ok(lyric)) =
        crate::sources::try_platform_lyric(source_id, track_id, name, artist, album)
    {
        return Some(lyric);
    }
    // 2) 内置接口：只有原有的三家（网易/酷狗/QQ）adapter 自带 lyric；
    //    酷我/咪咕不再做内置歌词接口（2026-12-17 用户要求：接口失效不好处理），只走脚本 lyric。
    match source_id {
        "netease" | "kugou" | "qqmusic" => builtin_adapter_lyric(source_id, track_id, creds),
        _ => None,
    }
}

/// 内置 adapter 的 lyric（网易/酷狗/QQ 有实现；走 resolve_track 顺手拿 lyric_text）
fn builtin_adapter_lyric(
    source_id: &str,
    track_id: &str,
    creds: &[crate::download::credential::PlatformCredential],
) -> Option<String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent(http::ua_pc())
        .build()
        .ok()?;
    let adapter = crate::download::adapters::find_with(source_id, creds)?;
    let chain = crate::download::types::normalize_chain(&[Quality::High]);
    let song = adapter.resolve_track(&client, track_id, &chain).ok()?;
    Some(song.lyric_text)
}



/// 删除一个缓存音频及其同名 .lrc / .part
pub fn remove_cache_files(audio: &str) {
    let p = Path::new(audio);
    let _ = std::fs::remove_file(p);
    let lrc = p.with_extension("lrc");
    let _ = std::fs::remove_file(&lrc);
    let part = p.with_extension("part");
    let _ = std::fs::remove_file(&part);
}


/// 在线歌补全（再次播放时调用）：缓存文件缺少封面/歌词时，按已有来源再拉一次。
/// 只对在线歌生效；本地歌直接返回 false。
pub fn repair_online(state: &AppState, song_id: &str) -> serde_json::Value {
    let Some(song) = state.read(|d| d.songs.iter().find(|s| s.id == song_id).cloned()) else {
        return json!({ "ok": false, "cover": false, "lyric": false });
    };
    let Some(meta) = song.online.clone() else {
        return json!({ "ok": false, "cover": false, "lyric": false });
    };
    let path = Path::new(&song.filepath);
    if song.filepath.is_empty() || !path.is_file() {
        return json!({ "ok": false, "cover": false, "lyric": false });
    }
    // 1) 封面：检查内嵌封面是否已存在（read_cover）
    let mut cover_ok = crate::download::tagging::read_cover(&song.filepath).is_some();
    if !cover_ok {
        // 找封面 URL：先看本地是否有对应搜索结果缓存？没有则从内置 adapter/脚本元信息里拿
        if let Some(url) = cover_url_for(&meta.source_id, &meta.track_id, &song.title, &song.artist, &state.credentials.all()) {
            match crate::download::tagging::fetch_remote_cover(&url, "") {
                Ok(cover) => {
                    if crate::download::tagging::write_cover_only(&song.filepath, &cover).is_ok() {
                        cover_ok = true;
                        crate::logger::log(&format!("[在线收听] 补全封面成功: {} - {}", song.title, song.artist));
                    }
                }
                Err(e) => crate::logger::log(&format!("[在线收听] 补全封面失败: {e}")),
            }
        }
    }
    // 2) 歌词：已有 .lrc（lrc_path 或同级同名）→ 跳过；否则再拉一次
    let mut lyric_path = song.lrc_path.clone();
    let has_lrc = !lyric_path.is_empty() && Path::new(&lyric_path).is_file();
    let mut lyric_ok = has_lrc;
    if !lyric_ok {
        if let Some(lp) = fetch_lyric_to_file(
            &meta.source_id,
            &meta.track_id,
            &song.title,
            &song.artist,
            &song.album,
            path,
            &state.credentials.all(),
        ) {
            lyric_path = lp;
            lyric_ok = true;
            state.write(|d| {
                if let Some(s) = d.songs.iter_mut().find(|s| s.id == song.id) {
                    s.lrc_path = lyric_path.clone();
                }
            });
            state.save_library();
            crate::logger::log(&format!("[在线收听] 补全歌词成功: {} - {}", song.title, song.artist));
        }
    }
    json!({
        "ok": true,
        "cover": cover_ok,
        "lyric": lyric_ok,
        "lrcPath": lyric_path,
    })
}

/// 尝试获取在线歌的封面 URL：内置 adapter 的搜索/详情里拿（酷我 PICPATH 为空时拿不到）。
/// 目前仅网易/酷狗/QQ 的 adapter 或脚本可能提供；拿不到返回 None。
fn cover_url_for(
    source_id: &str,
    track_id: &str,
    _title: &str,
    _artist: &str,
    creds: &[crate::download::credential::PlatformCredential],
) -> Option<String> {
    match source_id {
        "netease" | "kugou" | "qqmusic" => {
            let client = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .user_agent(http::ua_pc())
                .build()
                .ok()?;
            let adapter = crate::download::adapters::find_with(source_id, creds)?;
            let chain = crate::download::types::normalize_chain(&[Quality::High]);
            let song = adapter.resolve_track(&client, track_id, &chain).ok()?;
            if song.cover_url.is_empty() {
                None
            } else {
                Some(song.cover_url)
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod replace_tests {
    use super::should_replace_low_bitrate;

    #[test]
    fn replaces_only_when_new_is_strictly_higher() {
        assert!(should_replace_low_bitrate(96, 320));
        assert!(should_replace_low_bitrate(96, 1000));
        // 相等 / 更低 / 未知码率都不替换
        assert!(!should_replace_low_bitrate(320, 320));
        assert!(!should_replace_low_bitrate(320, 96));
        assert!(!should_replace_low_bitrate(0, 320));
        assert!(!should_replace_low_bitrate(96, 0));
        assert!(!should_replace_low_bitrate(0, 0));
    }
}
