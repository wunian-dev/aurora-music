//! 单个任务的执行流程：预处理 → 传输（含音质降级 / 续传 / 链接刷新）
//! → 后处理（标签 / 内嵌封面 / 歌词）。
//!
//! 这个文件是**唯一**知道"一次下载具体怎么走"的地方。并发、排队、重试节奏
//! 由 `manager` 决定，这里只管走一趟。
//!
//! 两个必须守住的点：
//! 1. **先写 `.part` 再 rename** —— 否则断点续传半截文件会被当成成品被音乐库收录。
//! 2. **落盘后校验音频可解析** —— 平台有时返回 HTML 错误页（200 状态），
//!    只看字节数会把它当 mp3 存下来，播放时才炸。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::download::adapters;
use crate::download::http::{self, NetError};
use crate::download::probe;
use crate::download::quality::{self, Verdict};
use crate::download::tagging;
use crate::download::tasks::{self, DownloadSettings, DownloadTask, TaskControl, TaskState};
use crate::download::types::{AudioStream, Quality};

/// 一次执行的结果
pub enum Outcome {
    /// 完成（含"已存在跳过"）
    Done { audio_path: PathBuf, lrc_path: Option<PathBuf> },
    /// 失败但值得重试（`attempt` 为当时已尝试次数）
    Retry {
        error: NetError,
        #[allow(dead_code)]
        attempt: u32,
    },
    /// 需要刷新链接后重排
    Refresh { reason: String },
    /// 用户暂停 / 取消
    Interrupted(TaskState),
    /// 彻底失败
    Failed(String),
}

/// 后处理需要的上下文
pub struct RunCtx<'a> {
    pub songs_dir: &'a Path,
    pub lyrics_dir: &'a Path,
    pub settings: &'a DownloadSettings,
    /// 写进界面 / 日志
    pub log: &'a dyn Fn(&str),
    /// 进度回调（已写入字节, 总大小估计；总量 0 = 未知）
    pub on_progress: &'a dyn Fn(u64, u64),
}

/// 扩展名决策：**魔数优先**，头部其次，最后才看接口提示。
///
/// 优先级（`probe` 里已经排好，这里只做调用）：
///   魔数 → Content-Disposition → Content-Type → URL 后缀
///
/// 为什么不能反过来：实测网易云请求 `encodeType=flac` 但曲库无无损时
/// 返回 320k mp3（`type=mp3`）；而某些 CDN 又给 `audio/flac` 头装着 mp3。
/// 只有文件头字节不会撒谎。
///
/// 传入 `head`（落盘文件的开头字节）时用魔数；`head` 为空（例如续传拿不到
/// 开头）时退回头部信息 + 接口提示 —— 与改动前行为一致，不会更差。
fn ext_hint(stream: &AudioStream, content_type: &str, head: &[u8]) -> String {
    let mut p = probe::Probe::default();
    let ext = probe::infer_ext(
        &stream.url,
        &stream.url,
        content_type,
        "",
        head,
        &mut p,
    );
    if let Some(e) = ext {
        return e;
    }
    // 全部推断失败 → 退回接口自己的提示（改动前的逻辑，保证不会更差）
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("flac") || stream.ext == "flac" {
        return "flac".into();
    }
    if ct.contains("mp4") || ct.contains("m4a") || ct.contains("aac") {
        return "m4a".into();
    }
    if ct.contains("mpeg") || stream.ext == "mp3" {
        return "mp3".into();
    }
    if ct.contains("ogg") || stream.ext == "ogg" {
        return "ogg".into();
    }
    if stream.ext.is_empty() {
        "mp3".into()
    } else {
        stream.ext.clone()
    }
}

/// 读文件开头 16 字节（读不到返回空 —— 由调用方退回头部推断）
fn read_head(path: &Path) -> Vec<u8> {
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut buf = [0u8; 16];
    let n = f.read(&mut buf).unwrap_or(0);
    buf[..n].to_vec()
}

/// 已有同曲目的成品文件（任意音频扩展名）→ 直接复用
fn existing_audio(dir: &Path, task: &DownloadTask) -> Option<PathBuf> {
    use lofty::file::AudioFile;
    let stem = tasks::file_stem(&task.song);
    let want_ms = task.song.duration;
    for ext in ["flac", "mp3", "m4a", "ogg", "wav"] {
        let p = dir.join(format!("{stem}.{ext}"));
        if !(p.is_file() && p.metadata().map(|m| m.len() > 4096).unwrap_or(false)) {
            continue;
        }
        // 同名同歌手可能是 Live / DJ / 重制版：时长明显不同（差 >12s 且 >10%）不能误判为同一首复用
        if want_ms > 0 {
            if let Ok(probe) = lofty::probe::Probe::open(&p) {
                if let Ok(tagged) = probe.read() {
                    let d_ms = tagged.properties().duration().as_millis() as u64;
                    if d_ms > 0 {
                        let diff = d_ms.abs_diff(want_ms);
                        if diff > 12_000 && diff.saturating_mul(10) > want_ms {
                            continue;
                        }
                    }
                }
            }
        }
        return Some(p);
    }
    None
}

/// 复用已有成品时推断真实落盘档位（避免复用了 mp3 却仍显示“无损”）
fn quality_of_existing(path: &Path) -> Quality {
    use lofty::file::AudioFile;
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if let Ok(probe) = lofty::probe::Probe::open(path) {
        if let Ok(tagged) = probe.read() {
            let br = tagged.properties().overall_bitrate().unwrap_or(0);
            if ext == "flac" || br >= 750 {
                return Quality::Lossless;
            }
            if br >= 250 {
                return Quality::High;
            }
            if br > 0 {
                return Quality::Standard;
            }
        }
    }
    if ext == "flac" { Quality::Lossless } else { Quality::High }
}

/// 落盘校验：能不能被解析成音频
///
/// 🔴 判据只能看**文件头魔数**，不能看扩展名。
/// 临时文件名是 `xxx.part`，按扩展名判断的话每首歌都会被判成「不是音频」，
/// 而且错误信息还会误导成「服务器返回了错误页」。
///
/// 魔数表统一走 `probe::sniff_container` —— 那里维护了全部容器签名，
/// 这里不再自己写一份（两份表迟早会不一致）。
fn verify_audio(path: &Path) -> bool {
    let Ok(m) = std::fs::metadata(path) else {
        return false;
    };
    if m.len() < 1024 {
        return false;
    }
    let head = read_head(path);
    if head.len() < 4 {
        return false;
    }
    if probe::looks_like_error_page(&head) {
        return false;
    }
    probe::sniff_container(&head).is_some()
}

/// 基于曲目稳定身份（platform + song_id）的 FNV-1a 64 位哈希（纯算法跨进程恒定，不依赖 RandomState）。
/// 用稳定键而不是随机 task.id 命名 .part：同一首歌取消后重下、或重启恢复后仍能命中同一个 .part 续传。
pub(crate) fn stable_part_key(task: &DownloadTask) -> String {
    let src = format!("{}:{}", task.song.platform, task.song.song_id);
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in src.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// 稳定的 `.part` 临时文件路径（按曲目稳定键而非随机 task.id 命名）。
pub fn part_path(songs_dir: &Path, task: &DownloadTask) -> PathBuf {
    let stem = tasks::file_stem(&task.song);
    songs_dir.join(format!("{stem}.{}.part", stable_part_key(task)))
}

/// 清理指定任务可能产生的残留 `.part` 与 `.part.url`（兼容旧版按 task.id 命名的文件），不碰成品音频。
pub fn clean_part_files(songs_dir: &Path, task: &DownloadTask) {
    let tmp = part_path(songs_dir, task);
    clean_part(&tmp);
    let stem = tasks::file_stem(&task.song);
    let safe_id: String = task
        .id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if !safe_id.is_empty() {
        let legacy = songs_dir.join(format!("{stem}.{safe_id}.part"));
        clean_part(&legacy);
    }
}

/// `.part` 旁路标记：记录这段半截文件是从哪个 URL 下出来的。
/// 只有标记 URL 与当前 URL 完全一致时才允许 Range 续传，否则从零开始。
fn part_url_marker(tmp: &Path) -> PathBuf {
    let mut os = tmp.as_os_str().to_os_string();
    os.push(".url");
    PathBuf::from(os)
}

fn clean_part(tmp: &Path) {
    let _ = std::fs::remove_file(tmp);
    let _ = std::fs::remove_file(part_url_marker(tmp));
}

fn prepare_part_for_url(tmp: &Path, url: &str) {
    let marker = part_url_marker(tmp);
    if tmp.is_file() {
        let recorded = std::fs::read_to_string(&marker).unwrap_or_default();
        if recorded.trim() != url {
            // URL 变了（换音质、换 CDN、换音质降级链）→ 绝不接着旧半截写
            let _ = std::fs::remove_file(tmp);
        }
    } else {
        let _ = std::fs::remove_file(&marker);
    }
    // 记录当前 URL（失败也只影响续传精度，影响不到正确性）
    let _ = std::fs::write(&marker, url);
}

/// 走一趟下载。
///
/// `resume_streams` 会被原地更新（刷新链接后换新地址）。
pub fn run(
    task: &mut DownloadTask,
    ctl: &Arc<TaskControl>,
    ctx: &RunCtx<'_>,
    client: &reqwest::blocking::Client,
    streams: &mut [AudioStream],
) -> Outcome {
    let cancelled = || ctl.cancel.load(std::sync::atomic::Ordering::SeqCst);
    let paused = || ctl.pause.load(std::sync::atomic::Ordering::SeqCst);

    if cancelled() {
        return Outcome::Interrupted(TaskState::Cancelled);
    }
    if paused() {
        return Outcome::Interrupted(TaskState::Paused);
    }

    std::fs::create_dir_all(ctx.songs_dir).ok();
    std::fs::create_dir_all(ctx.lyrics_dir).ok();

    // ---------- 已有成品：直接完成（重复导入不重复下载）
    if let Some(existing) = existing_audio(ctx.songs_dir, task) {
        (ctx.log)(&format!("已存在同曲目文件，跳过下载: {}", existing.display()));
        let lrc = tasks::lrc_target(ctx.lyrics_dir, &task.song);
        let lrc_ok = if ctx.settings.save_lyrics && !task.song.lyric_text.trim().is_empty() {
            write_lyric(&lrc, &task.song.lyric_text)
        } else {
            lrc.is_file()
        };
        task.size = std::fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
        task.actual_quality = Some(quality_of_existing(&existing));
        task.progress = 100.0;
        return Outcome::Done {
            audio_path: existing,
            lrc_path: lrc_ok.then_some(lrc),
        };
    }

    if streams.is_empty() {
        return Outcome::Refresh { reason: "没有可用的音频地址".into() };
    }

    // 封面与音频并行预取：音频传输通常数秒到数十秒，封面（共享 8s 短超时连接池）在后台线程同步拉，
    // 音频落盘后最多再等 2s 收尾即可拿到封面内嵌，不再串行干等封面。
    // 若主线程超时放弃，发送端 tx 失败即自动丢弃结果，后台线程最长活到 8s 超时自然退出，零泄漏。
    let (cover_tx, cover_rx) = std::sync::mpsc::channel::<Result<crate::download::types::CoverArt, String>>();
    if ctx.settings.embed_cover && !task.song.cover_url.is_empty() {
        let cover_url = task.song.cover_url.clone();
        let cover_referer = streams.first().map(|s| s.referer.clone()).unwrap_or_default();
        let cover_ua = streams.first().map(|s| s.ua.clone()).unwrap_or_default();
        let spawned = std::thread::Builder::new()
            .name("aurora-dl-cover".into())
            .spawn(move || {
                let res = tagging::fetch_remote_cover_with_ua(&cover_url, &cover_referer, &cover_ua);
                let _ = cover_tx.send(res);
            });
        if let Err(e) = spawned {
            (ctx.log)(&format!("封面预取线程启动失败（不影响音频）: {e}"));
        }
    } else {
        drop(cover_tx);
    }

    // ---------- 音质降级链：逐个候选流尝试，第一个成功的即采用
    // 每轮重试重建本链的尝试轨迹（quality_trail 只反映「最终这一轮」怎么拿到这个音质，避免跨重试重复堆积）
    task.quality_trail.clear();
    let mut last_transient: Option<NetError> = None;
    let mut saw_expired_url = false;
    let mut last_content_fail: Option<String> = None;
    let mut last_local_io: Option<String> = None;
    let mut chosen: Option<(AudioStream, PathBuf, bool, u64)> = None;

    for stream in streams.iter() {
        if cancelled() {
            return Outcome::Interrupted(TaskState::Cancelled);
        }
        if paused() {
            return Outcome::Interrupted(TaskState::Paused);
        }
        let trail_idx = task.quality_trail.len();
        task.quality_trail.push(tasks::QualityAttempt {
            requested: stream.quality,
            result: "尝试中".into(),
            ok: false,
        });
        let stem = tasks::file_stem(&task.song);
        let tmp = part_path(ctx.songs_dir, task);
        if let Some(parent) = tmp.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        prepare_part_for_url(&tmp, &stream.url);
        (ctx.log)(&format!(
            "尝试音质 {} → {}",
            stream.quality.label(),
            stream.url.chars().take(90).collect::<String>()
        ));

        let progress = ctx.on_progress;
        // 暂停与取消都必须立刻中断 HTTP 传输，只保留 .part 供续传
        let stop_transfer = || cancelled() || paused();
        let res = http::download_to_file_with_ua(
            client,
            &stream.url,
            &stream.referer,
            &stream.ua,
            &tmp,
            progress,
            &stop_transfer,
        );

        match res {
            Ok(out) => {
                // 扩展名以**落盘文件的魔数**为准，头信息只做兜底
                let head = read_head(&tmp);
                let ext = ext_hint(stream, &out.content_type, &head);
                let final_path = ctx.songs_dir.join(format!("{stem}.{ext}"));
                if !verify_audio(&tmp) {
                    // HTML / 空文件：删掉重来，换下一个音质
                    clean_part(&tmp);
                    let p = probe::probe_url(client, &stream.url, &stream.referer);
                    (ctx.log)(&format!("失败原因探测 → {}", p.summary()));

                    let msg = if p.error_page {
                        format!("{} 返回的是错误页（不是音频）", stream.quality.label())
                    } else {
                        format!("{} 返回的不是音频", stream.quality.label())
                    };
                    (ctx.log)(&msg);
                    // 注意：过期签名 URL 在部分 CDN 上不是回 403，而是 HTTP 200 装 HTML/XML 错误页！
                    // 因此「非音频/错误页」也归入可能地址过期类：先试完手头所有候选流，全部非音频时才 Refresh 换新 URL
                    // （仍受最多 5 次刷新上限保护，不会无限循环）。而假无损/提示音是真实音频内容，不触发刷新。
                    task.quality_trail[trail_idx].result = msg.clone();
                    crate::sources::health::note_stream_url_result(&stream.url, false, &msg);
                    saw_expired_url = true;
                    last_content_fail = Some(msg);
                    continue;
                }
                // 🔴 平台错误提示音哨兵（2026-12-26）：酷我等平台未登录/登录过期时
                //    返回的是一段合法 mp3 提示音（约 6 秒，「请登录后再试」），魔数
                //    校验拦不住 → 用实际时长 vs 搜索结果的预期时长识别并拒绝。
                if let Some(actual_ms) =
                    quality::detect_error_prompt_file(&tmp, task.song.duration)
                {
                    clean_part(&tmp);
                    let msg = format!(
                        "取到的是平台错误提示音（实际 {:.1}s，声明 {:.0}s），可能是未登录或音源失效",
                        actual_ms as f64 / 1000.0,
                        task.song.duration as f64 / 1000.0
                    );
                    (ctx.log)(&format!("{} 失败: {msg}", stream.quality.label()));
                    task.quality_trail[trail_idx].result = msg.clone();
                    crate::sources::health::note_stream_url_result(&stream.url, false, &msg);
                    last_content_fail = Some(msg);
                    continue;
                }
                // 🔴 容器是 mp3 但请求的是无损 → 这一档是假的，删掉并继续降级链。
                if stream.quality.is_lossless() && !probe::is_lossless_ext(&ext) {
                    clean_part(&tmp);
                    let msg = format!("{} 实为有损容器 {ext}（假无损档位）", stream.quality.label());
                    (ctx.log)(&format!(
                        "请求{}，实际容器是 {ext} —— 该档位是假的，继续降级",
                        stream.quality.label()
                    ));
                    task.quality_trail[trail_idx].result = msg.clone();
                    last_content_fail = Some(msg);
                    continue;
                }
                // 🔴 改名失败绝不能当成下载成功：否则标签会写进同名的旧成品文件。
                //    刚落盘的文件常被杀毒/资源管理器索引短暂占用，原地短退避重试几次（无需重下音频）。
                match rename_with_retry(&tmp, &final_path, &cancelled, &paused) {
                    Ok(()) => {}
                    Err(msg) => {
                        (ctx.log)(&msg);
                        task.quality_trail[trail_idx].result = msg.clone();
                        if cancelled() {
                            clean_part(&tmp);
                            return Outcome::Interrupted(TaskState::Cancelled);
                        }
                        if paused() {
                            return Outcome::Interrupted(TaskState::Paused);
                        }
                        // 本地文件命名/权限冲突属于终态失败原因（重试网络传输无意义），交由下一候选流或终态报告
                        last_local_io = Some(msg);
                        clean_part(&tmp);
                        continue;
                    }
                }
                let _ = std::fs::remove_file(part_url_marker(&tmp));
                task.quality_trail[trail_idx].ok = true;
                task.quality_trail[trail_idx].result = "下载成功".into();
                crate::sources::health::note_stream_url_result(&stream.url, true, "");
                chosen = Some((stream.clone(), final_path, out.resumed, out.bytes));
                break;
            }
            Err(e) => {
                (ctx.log)(&format!("音质 {} 失败: {}", stream.quality.label(), e.message()));
                task.quality_trail[trail_idx].result = e.message();
                if cancelled() {
                    clean_part(&tmp);
                    return Outcome::Interrupted(TaskState::Cancelled);
                }
                if paused() {
                    // 保留 .part 和 URL 标记，恢复后按同 URL 断点续传
                    return Outcome::Interrupted(TaskState::Paused);
                }
                crate::sources::health::note_stream_url_result(&stream.url, false, &e.message());
                if e.needs_refresh() {
                    // 403/404 地址过期：不再立刻中断整个降级链，先试完手头其余候选音质，
                    // 全部候选都失败后再决定是否 Refresh（避免白白消耗最多 5 次的刷新额度）。
                    saw_expired_url = true;
                    continue;
                }
                if e.retryable() {
                    last_transient = Some(e);
                    continue;
                }
                // Local（本地磁盘写失败等）或其它错误
                last_local_io = Some(e.message());
            }
        }
    }

    let Some((stream, path, resumed, bytes)) = chosen else {
        // 所有候选流均失败后的优先级：
        // ① 有 URL 过期（403/404）→ 先 Refresh 换新地址（受最多 5 次刷新上限保护）；
        // ② 纯网络瞬断/超时/5xx → 退避 Retry（受 max_attempts 上限保护）；
        // ③ 全是假文件/提示音/本地冲突等内容与磁盘原因 → 明确终态 Failed（重试多少次结果都一样，不空转）。
        if saw_expired_url {
            return Outcome::Refresh {
                reason: "音频地址已过期".into(),
            };
        }
        if let Some(err) = last_transient {
            return Outcome::Retry {
                error: err,
                attempt: task.attempt,
            };
        }
        let msg = last_content_fail
            .or(last_local_io)
            .unwrap_or_else(|| "所有候选音质均不可用".into());
        return Outcome::Failed(msg);
    };

    task.resumed = resumed;
    task.downloaded = bytes;
    task.total = bytes;
    task.actual_quality = Some(stream.quality);
    task.size = bytes;
    task.progress = 100.0;
    (ctx.log)(&format!(
        "落盘完成 {} · {} · {}",
        path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        stream.quality.label(),
        if resumed { "续传" } else { "全量" }
    ));

    // ---------- 真无损判定（只记日志，不改行为）
    //
    // 判出「疑似有损转码」时**不删文件、不重下** —— 平台可能已经给了
    // 它能给的最高档，删了用户就什么都没有。只把结论写进日志和
    // 任务 message，让用户知道拿到的是什么。
    let real_ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let verdict = quality::judge_file(&path, &real_ext, task.song.duration);
    if verdict.is_noteworthy() {
        (ctx.log)(&format!("真实性判定: {}", verdict.describe()));
        // 拿到的是假无损 → 如实把档位下调，避免 UI 显示「无损」而实际是 320k
        if let Verdict::FakeLossless { .. } = verdict {
            if stream.quality.is_lossless() {
                task.actual_quality = Some(Quality::High);
            }
        }
        // 记进 message：前端在任务详情里能看到
        if task.message.trim().is_empty() || task.message == "传输中…" {
            task.message = verdict.describe();
        }
        // 同步到音质轨迹最后一条成功项（例如假无损降档到 320k 的说明）
        if let Some(last) = task.quality_trail.last_mut() {
            last.result = verdict.describe();
        }
    } else {
        (ctx.log)(&format!("真实性判定: {}", verdict.describe()));
    }

    if cancelled() {
        return Outcome::Interrupted(TaskState::Cancelled);
    }
    if paused() {
        return Outcome::Interrupted(TaskState::Paused);
    }

    // ---------- 后处理：封面 → 标签 → 歌词（封面在音频传输期间已并行预取，这里只收尾接收）
    let cover = if ctx.settings.embed_cover && !task.song.cover_url.is_empty() {
        // 若预取线程未启动成功，其 sender 已 drop，recv_timeout 会立即返回 Err 而不会傻等
        match cover_rx.recv_timeout(std::time::Duration::from_secs(2)) {
            Ok(Ok(c)) => Some(c),
            Ok(Err(e)) => {
                (ctx.log)(&format!("封面获取失败（不影响音频）: {e}"));
                None
            }
            Err(_) => {
                (ctx.log)(&format!(
                    "封面预取未及时完成（音频 {}{}，已跳过内嵌封面不影响成品）",
                    stream.quality.label(),
                    if cancelled() { "（已取消）" } else { "" }
                ));
                None
            }
        }
    } else {
        None
    };

    if !cancelled() && !paused() {
        let payload = tagging::TagPayload {
            title: &task.song.name,
            artist: &task.song.artist,
            album: &task.song.album,
            track_no: None,
            cover: cover.clone(),
        };
        match tagging::write_tags(&path.to_string_lossy(), &payload) {
            Ok((wrote, cover_ok)) => {
                task.cover_embedded = cover_ok;
                (ctx.log)(&format!(
                    "标签写入{}，封面{}",
                    if wrote { "成功" } else { "跳过" },
                    if cover_ok { "已内嵌" } else { "未内嵌" }
                ));
            }
            Err(e) => {
                (ctx.log)(&format!("标签写入失败（不影响音频）: {e}"));
            }
        }
    }

    let mut lrc_path = None;
    if !cancelled() && !paused() && ctx.settings.save_lyrics && !task.song.lyric_text.trim().is_empty() {
        let lrc = tasks::lrc_target(ctx.lyrics_dir, &task.song);
        write_lyric(&lrc, &task.song.lyric_text);
        if lrc.is_file() {
            lrc_path = Some(lrc);
        }
    }

    Outcome::Done {
        audio_path: path,
        lrc_path,
    }
}

/// 歌词文件原子写入：只在内容真正不同（忽略 CRLF/LF 换行符差异）时写入，避免无意义改动 mtime。
fn write_lyric(path: &Path, text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let norm = |s: &str| s.replace("\r\n", "\n").trim_end().to_string();
    if let Ok(old) = std::fs::read_to_string(path) {
        if norm(&old) == norm(text) {
            return true;
        }
    }
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    // 先写同目录唯一临时文件再原子改名，杜绝中途异常写出一半的 .lrc，也防并发写同名冲突
    static LRC_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = LRC_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let fname = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "lrc".into());
    let tmp = path.with_file_name(format!(".{fname}.{seq}.dltmp"));
    if std::fs::write(&tmp, text.as_bytes()).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

/// 刚落盘的文件可能被杀毒/索引器短暂锁定：原地短退避重试改名，避免为一次瞬态占用重下整个音频。
fn rename_with_retry(
    from: &Path,
    to: &Path,
    cancelled: &dyn Fn() -> bool,
    paused: &dyn Fn() -> bool,
) -> Result<(), String> {
    let mut last_err = String::new();
    for attempt in 0..5 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e.to_string();
                if attempt < 4 {
                    if cancelled() || paused() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
        }
    }
    Err(format!(
        "临时文件改名为成品失败（{} → {}）：{last_err}",
        from.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        to.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
    ))
}

/// 链接刷新：按平台重新解析（adapter 自己知道怎么拿新地址）
pub fn refresh_streams(
    platform: &str,
    song: &crate::download::types::RemoteSong,
    chain: &[Quality],
    creds: &[crate::download::credential::PlatformCredential],
) -> Vec<AudioStream> {
    // 🔴 自定义音源优先（2026-12-16）：脚本地址过期（如 404）时优先问脚本要新地址；
    //    与 resolve_track_with 同一口径。成功后不再回退内置 adapter。
    if crate::sources::active_id().is_some() {
        if let Some(preferred) = chain.first().copied() {
            match crate::sources::try_resolve(
                platform,
                &song.song_id,
                &song.name,
                &song.artist,
                &song.album,
                preferred,
            ) {
                Some(Ok(streams)) if !streams.is_empty() => return streams,
                Some(Err(e)) => {
                    crate::logger::log(&format!("[sources] 刷新脚本取链失败，降级内置源: {e}"));
                }
                _ => {}
            }
        }
    }
    let Some(adapter) = adapters::find_with(platform, creds) else {
        return Vec::new();
    };
    let Ok(client) = http::client() else {
        return Vec::new();
    };
    adapter
        .refresh_streams(&client, song, chain)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::types::AudioStream;

    fn stream(ext: &str, quality: Quality) -> AudioStream {
        AudioStream {
            url: "https://x/song".into(),
            quality,
            ext: ext.into(),
            referer: String::new(),
                ua: String::new(),
        }
    }

    /// 魔数表已迁到 `probe`，这里只验「通过 jobs 的入口能不能正确识别」
    #[test]
    fn sniffs_real_containers() {
        for head in [
            &b"ID3\x03\x00\x00\x00\x00\x00\x22TSSE"[..],
            &b"fLaC\x00\x00\x00\x22"[..],
            &b"OggS\x00\x02\x00\x00"[..],
            &b"RIFF\x24\x08\x00\x00WAVE"[..],
            &b"\x00\x00\x00\x20ftypM4A "[..],
            &b"\xFF\xFB\x90\x00"[..],
        ] {
            assert!(
                probe::sniff_container(head).is_some(),
                "应识别为音频: {head:02X?}"
            );
        }
    }

    #[test]
    fn rejects_error_pages() {
        for head in [
            &b"<!DOCTYPE html><html>"[..],
            &b"<html><head>"[..],
            &b"<?xml version="[..],
            &b"Not Found"[..],
        ] {
            assert!(probe::looks_like_error_page(head), "应判为错误页: {head:?}");
            assert!(probe::sniff_container(head).is_none());
        }
    }

    /// `.part` 后缀必须能通过校验 —— 扩展名不参与判断
    #[test]
    fn part_extension_still_valid() {
        let dir = std::env::temp_dir().join(format!("aurora_verify_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("song.part");
        let mut data = b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec();
        data.resize(2048, 0);
        std::fs::write(&p, &data).unwrap();
        let ok = verify_audio(&p);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok);
    }

    /// 🔴 核心：请求无损但落盘是 mp3 → ext_hint 必须给出 mp3
    #[test]
    fn ext_hint_magic_beats_request() {
        let s = stream("flac", Quality::Lossless);
        let ext = ext_hint(&s, "audio/flac", b"\xFF\xFB\x90\x00");
        assert_eq!(ext, "mp3", "魔数必须压过请求档位和 Content-Type");
    }

    /// 没有字节时退回头部 / 接口提示（与改动前行为一致）
    #[test]
    fn ext_hint_falls_back_without_bytes() {
        let s = stream("flac", Quality::Lossless);
        assert_eq!(ext_hint(&s, "audio/flac", &[]), "flac");
        assert_eq!(ext_hint(&s, "", &[]), "flac");
        let s2 = stream("", Quality::High);
        assert_eq!(ext_hint(&s2, "audio/mpeg", &[]), "mp3");
        let s3 = stream("", Quality::High);
        assert_eq!(ext_hint(&s3, "", &[]), "mp3", "全无线索时兜底 mp3");
    }

    /// 真 flac 字节 → 就是 flac
    #[test]
    fn ext_hint_real_flac() {
        let s = stream("flac", Quality::Lossless);
        assert_eq!(ext_hint(&s, "application/octet-stream", b"fLaC\x00\x00\x00\x22"), "flac");
    }

    #[test]
    fn read_head_on_missing_file_is_empty() {
        let p = std::env::temp_dir().join("aurora_no_such_file_xyz.part");
        let _ = std::fs::remove_file(&p);
        assert!(read_head(&p).is_empty());
    }

    #[test]
    fn write_lyric_overwrites_equal_length_different_content_and_uses_atomic_replace() {
        let dir = std::env::temp_dir().join(format!("aurora_lyric_write_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lrc = dir.join("test.lrc");

        let v1 = "[00:01.00]春眠不觉晓\n[00:02.00]处处闻啼鸟";
        let v2 = "[00:01.00]夜来风雨声\n[00:03.00]花落知多少";
        // 构造两组字节长度完全相同但文本不同的歌词（旧实现按 len() 比较会漏写第二组）
        assert_eq!(v1.len(), v2.len(), "测试前置：两组歌词字节长度必须相等");

        assert!(write_lyric(&lrc, v1));
        assert_eq!(std::fs::read_to_string(&lrc).unwrap(), v1);

        assert!(write_lyric(&lrc, v2));
        assert_eq!(std::fs::read_to_string(&lrc).unwrap(), v2, "等长但内容不同的歌词必须被覆盖写入");

        // CRLF/LF 差异视为内容相同：不覆盖且不留临时文件
        let mtime_before = std::fs::metadata(&lrc).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(write_lyric(&lrc, &v2.replace('\n', "\r\n")));
        let mtime_after = std::fs::metadata(&lrc).unwrap().modified().unwrap();
        assert_eq!(mtime_before, mtime_after, "换行符差异归一化后内容相同不应重写文件");

        // 目录里不应残留任何 .dltmp 临时文件
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("dltmp"))
            .collect();
        assert!(leftovers.is_empty(), "原子替换后不得残留 .dltmp 临时文件");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_with_retry_moves_part_to_final_name() {
        let dir = std::env::temp_dir().join(format!("aurora_rename_retry_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("a.part");
        let to = dir.join("a.mp3");
        std::fs::write(&from, b"ID3-audio").unwrap();
        assert!(rename_with_retry(&from, &to, &|| false, &|| false).is_ok());
        assert!(to.is_file() && !from.exists());
        // 源不存在时重试 5 次后返回 Err 而不是 panic
        assert!(rename_with_retry(&from, &to, &|| false, &|| false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn part_file_isolated_per_task_and_reset_on_url_change() {
        let dir = std::env::temp_dir().join(format!("aurora_part_iso_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let song = crate::download::types::RemoteSong {
            platform: "netease".into(),
            platform_name: "网易".into(),
            song_id: "1".into(),
            name: "同名歌".into(),
            artist: "同歌手".into(),
            album: String::new(),
            duration: 1000,
            streams: vec![stream("mp3", Quality::High)],
            lyric_text: String::new(),
            cover_url: String::new(),
            downloadable: true,
            note: String::new(),
            requested_quality: None,
            available_quality: None,
            source_ref: String::new(),
        };
        let mut t1 = DownloadTask::new(song.clone(), 3, Quality::High);
        let mut t2 = DownloadTask::new(song, 3, Quality::High);
        t1.id = "dl-aaa".into();
        t2.id = "dl-bbb".into();

        let p1 = part_path(&dir, &t1);
        let p2 = part_path(&dir, &t2);
        // 同一曲目稳定键相同（入队去重保证同曲目同时只有一个在途任务），
        // 使取消后重下 / 重启恢复能复用旧 .part 断点续传；不同曲目则按 song_id 隔离。
        assert_eq!(p1, p2, "同一曲目稳定键命名 .part 跨 task.id 保持一致供续传");
        let mut other_song = t2.song.clone();
        other_song.song_id = "different-song-id".into();
        let t3 = DownloadTask::new(other_song, 3, Quality::High);
        assert_ne!(p1, part_path(&dir, &t3), "不同曲目 .part 路径必须隔离");

        // clean_part_files 同时清掉新稳定键与旧 task.id 命名的残留 .part 和 .url
        clean_part(&p1);
        let _ = std::fs::write(&p1, b"partial-A");
        let legacy_part = dir.join(format!("{}.{}.part", tasks::file_stem(&t1.song), t1.id));
        let _ = std::fs::write(&legacy_part, b"legacy-partial");
        clean_part_files(&dir, &t1);
        assert!(!p1.exists(), "clean_part_files 应清掉 .part");
        assert!(!legacy_part.exists(), "clean_part_files 应一并清掉旧 task.id 命名的残留 .part");

        // 真实顺序：首次准备（写 URL 标记）→ 下载写出半截 → 恢复时再次准备
        prepare_part_for_url(&p1, "https://cdn1.example/a.flac");
        std::fs::write(&p1, b"partial-A").unwrap();
        prepare_part_for_url(&p1, "https://cdn1.example/a.flac");
        assert!(p1.is_file(), "同 URL 恢复应保留半截供断点续传");

        prepare_part_for_url(&p1, "https://cdn2.example/b.mp3");
        assert!(!p1.is_file(), "换 URL/换音质必须丢弃旧半截，禁止拼接");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
