//! 下载管理器：并发 worker + 重试调度 + 事件回推。
//!
//! 结构参考 hotdownloader-core 的 tasks 层：一个常驻调度循环，按
//! `concurrency` 决定同时在跑的 worker 数，任务状态变化统一走
//! `emit` 通知前端（不是每个调用点自己 emit，保证不漏、不乱序）。
//!
//! 两个刻意的设计：
//! 1. **不用 async**。整个下载链是阻塞 IO（reqwest blocking + 文件写），
//!    放在 async 任务里会占死 runtime 的线程。这里用真线程池，
//!    Tauri 命令只负责入队，立刻返回。
//! 2. **限速靠「睡」**。没有复杂的令牌桶：每块写完后按已用时和配额算
//!    该睡多久。够用，且不会在暂停时卡住。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::download::http;
use crate::download::jobs::{self, Outcome, RunCtx};
use crate::download::tasks::{
    DownloadSettings, DownloadTask, QueueStats, TaskState, TaskTable,
};
use crate::download::types::{Quality, RemoteSong};

/// 推给前端的事件载荷
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadEvent {
    pub kind: &'static str,
    pub task: DownloadTask,
    pub stats: QueueStats,
}

/// 占位曲目：只在异常路径（查不到任务）用，避免 panic
fn placeholder_song() -> RemoteSong {
    RemoteSong {
        platform: "unknown".into(),
        platform_name: "未知".into(),
        song_id: String::new(),
        name: "未知".into(),
        artist: String::new(),
        album: String::new(),
        duration: 0,
        streams: Vec::new(),
        lyric_text: String::new(),
        cover_url: String::new(),
        downloadable: false,
        note: String::new(),
        requested_quality: None,
        available_quality: None,
        source_ref: String::new(),
    }
}

pub struct DownloadManager {
    pub tasks: Mutex<TaskTable>,
    settings: Mutex<DownloadSettings>,
    songs_dir: Mutex<PathBuf>,
    lyrics_dir: Mutex<PathBuf>,
    /// 任务入队 / 状态变化时唤醒调度器
    wake: Condvar,
    wake_lock: Mutex<()>,
    app: Mutex<Option<AppHandle>>,
    started: Mutex<bool>,
    /// 与 AppState 共用同一个凭据库实例（刷新链接时需要登录态）
    credentials: Option<Arc<crate::download::CredentialStore>>,
    /// 应用数据根目录（用来还原"默认保存位置"）
    default_root: Mutex<Option<PathBuf>>,
    /// 当前**真实存活**的 worker 线程任务 id 集合。
    /// 这是防「暂停未退出 + 恢复再拉一条线程写同一文件」的唯一权威计数。
    active_workers: Mutex<std::collections::HashSet<String>>,
}

impl DownloadManager {
    pub fn new(
        settings: DownloadSettings,
        songs_dir: PathBuf,
        lyrics_dir: PathBuf,
        credentials: Option<Arc<crate::download::CredentialStore>>,
    ) -> Arc<Self> {
        let root = songs_dir
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf());
        Arc::new(Self {
            tasks: Mutex::new(TaskTable::default()),
            settings: Mutex::new(settings.sanitized()),
            songs_dir: Mutex::new(songs_dir),
            lyrics_dir: Mutex::new(lyrics_dir),
            wake: Condvar::new(),
            wake_lock: Mutex::new(()),
            app: Mutex::new(None),
            started: Mutex::new(false),
            credentials,
            default_root: Mutex::new(root),
            active_workers: Mutex::new(std::collections::HashSet::new()),
        })
    }

    fn credential(&self) -> Option<&Arc<crate::download::CredentialStore>> {
        self.credentials.as_ref()
    }

    pub fn set_app(&self, app: AppHandle) {
        *self.app.lock().unwrap_or_else(|e| e.into_inner()) = Some(app);
    }

    pub fn settings(&self) -> DownloadSettings {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_settings(&self, s: DownloadSettings) {
        let clean = s.sanitized();
        // 保存目录跟着设置走：音频和歌词都落在同一处（.lrc 与 .mp3 并排，
        // 播放器/音乐库认这一套惯例）。空串表示用默认目录。
        if clean.save_dir.trim().is_empty() {
            if let Some(base) = self.default_root.lock().ok().and_then(|g| g.clone()) {
                self.set_dirs(base.join("cache").join("songs"), base.join("cache").join("lyrics"));
            }
        } else {
            let dir = PathBuf::from(clean.save_dir.trim());
            self.set_dirs(dir.clone(), dir);
        }
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = clean;
        self.notify();
    }

    pub fn set_dirs(&self, songs: PathBuf, lyrics: PathBuf) {
        *self.songs_dir.lock().unwrap_or_else(|e| e.into_inner()) = songs;
        *self.lyrics_dir.lock().unwrap_or_else(|e| e.into_inner()) = lyrics;
    }

    fn notify(&self) {
        drop(self.wake_lock.lock().unwrap_or_else(|e| e.into_inner()));
        self.wake.notify_all();
    }

    // ------------------------------------------------------------ 事件

    fn snapshot_state(&self) -> (Vec<DownloadTask>, QueueStats) {
        let table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let list = table.snapshot();
        let stats = QueueStats::of(&list);
        (list, stats)
    }

    fn emit_task(&self, kind: &'static str, task: DownloadTask) {
        let (_, stats) = self.snapshot_state();
        // 明细事件（进度用，节流在 worker 里做）
        if let Some(app) = self.app.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = app.emit(
                "download:task",
                DownloadEvent {
                    kind,
                    task: task.clone(),
                    stats: stats.clone(),
                },
            );
        }
    }

    /// 全量广播（队列结构变了：新增 / 删除 / 批量暂停）
    pub fn emit_all(&self, kind: &'static str) {
        let (list, stats) = self.snapshot_state();
        if let Some(app) = self.app.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = app.emit("download:queue", (&kind, &list, &stats));
            // 任务列表整体刷新时也推一次统计，顶栏徽标不用等下一次明细
            let _ = app.emit("download:stats", stats);
        }
    }

    // ------------------------------------------------------------ 入队

    pub fn enqueue(&self, song: RemoteSong) -> Result<String, String> {
        let settings = self.settings();
        if !song.downloadable || song.streams.is_empty() {
            return Err(if song.note.is_empty() {
                "该曲目没有可用的音频地址".to_string()
            } else {
                song.note.clone()
            });
        }
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        // 同一首歌（同平台同 id）在跑就别重复入队
        if let Some(dup) = table.snapshot().into_iter().find(|t| {
            t.song.platform == song.platform
                && t.song.song_id == song.song_id
                && !matches!(t.state, TaskState::Failed | TaskState::Cancelled)
        }) {
            return Ok(dup.id);
        }
        let task = DownloadTask::new(song, settings.max_attempts, settings.preferred_quality);
        let id = task.id.clone();
        table.insert(task.clone());
        drop(table);
        self.emit_all("added");
        self.emit_task("state", task);
        self.notify();
        Ok(id)
    }

    // ------------------------------------------------------------ 控制

    pub fn pause(&self, id: &str) -> bool {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = table.get(id) else { return false };
        if !matches!(
            t.state,
            TaskState::Queued
                | TaskState::Preprocess
                | TaskState::Downloading
                | TaskState::Postprocess
                | TaskState::Retrying
        ) {
            return false;
        }
        if let Some(ctl) = table.control(id) {
            ctl.pause.store(true, Ordering::SeqCst);
        }
        let ok = table.set_state(id, TaskState::Paused);
        if ok {
            table.update(id, |t| {
                t.message = "已暂停".into();
                t.speed = 0.0;
            });
        }
        drop(table);
        self.emit_task("state", self.task_of(id));
        self.emit_all("changed");
        self.notify();
        ok
    }

    pub fn resume(&self, id: &str) -> bool {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(table.get(id).map(|t| t.state), Some(TaskState::Paused)) {
            return false;
        }
        if let Some(ctl) = table.control(id) {
            ctl.pause.store(false, Ordering::SeqCst);
            ctl.cancel.store(false, Ordering::SeqCst);
        }
        let ok = table.set_state(id, TaskState::Queued);
        if ok {
            table.update(id, |t| {
                t.message = "已恢复，等待重新排队".into();
                t.error = None;
            });
        }
        drop(table);
        self.emit_task("state", self.task_of(id));
        self.emit_all("changed");
        self.notify();
        ok
    }

    pub fn cancel(&self, id: &str) -> bool {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = table.get(id) else { return false };
        if t.state.is_terminal() {
            return false;
        }
        if let Some(ctl) = table.control(id) {
            ctl.cancel.store(true, Ordering::SeqCst);
        }
        let ok = table.set_state(id, TaskState::Cancelled);
        if ok {
            table.update(id, |t| {
                t.message = "已取消".into();
                t.speed = 0.0;
            });
        }
        drop(table);
        self.emit_task("state", self.task_of(id));
        self.emit_all("changed");
        self.notify();
        ok
    }

    pub fn retry(&self, id: &str) -> bool {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let ok = table.set_state(id, TaskState::Queued);
        if ok {
            if let Some(ctl) = table.control(id) {
                ctl.cancel.store(false, Ordering::SeqCst);
                ctl.pause.store(false, Ordering::SeqCst);
            }
            table.update(id, |t| {
                t.attempt = 0;
                t.refresh_count = 0;
                t.error = None;
                t.progress = 0.0;
                t.downloaded = 0;
                t.message = "重新排队".into();
            });
        }
        drop(table);
        self.emit_task("state", self.task_of(id));
        self.emit_all("changed");
        if ok {
            self.notify();
        }
        ok
    }

    pub fn remove(&self, id: &str) -> bool {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ctl) = table.control(id) {
            ctl.cancel.store(true, Ordering::SeqCst);
        }
        let removed = table.remove(id).is_some();
        drop(table);
        if removed {
            self.emit_all("removed");
        }
        removed
    }

    /// 清空已结束的任务（保留在跑和排队的）
    pub fn clear_finished(&self) -> usize {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = table
            .snapshot()
            .into_iter()
            .filter(|t| {
                matches!(
                    t.state,
                    TaskState::Completed
                        | TaskState::Failed
                        | TaskState::Cancelled
                        | TaskState::Skipped
                )
            })
            .map(|t| t.id)
            .collect();
        for id in &ids {
            table.remove(id);
        }
        drop(table);
        if !ids.is_empty() {
            self.emit_all("cleared");
        }
        ids.len()
    }

    /// 全部暂停（未结束的）
    pub fn pause_all(&self) -> usize {
        let ids: Vec<String> = self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot()
            .into_iter()
            .filter(|t| matches!(t.state, TaskState::Queued | TaskState::Downloading | TaskState::Preprocess))
            .map(|t| t.id)
            .collect();
        let mut n = 0;
        for id in ids {
            if self.pause(&id) {
                n += 1;
            }
        }
        n
    }

    pub fn task_of(&self, id: &str) -> DownloadTask {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .unwrap_or_else(|| {
                // 理论上不会走到；给一个已取消的占位避免 panic
                let mut t = DownloadTask::new(placeholder_song(), 1, Quality::Standard);
                t.id = id.to_string();
                t.state = TaskState::Cancelled;
                t.message = "任务不存在".into();
                t
            })
    }

    pub fn list(&self) -> (Vec<DownloadTask>, QueueStats) {
        self.snapshot_state()
    }

    // ------------------------------------------------------------ 调度

    /// 启动常驻调度线程
    pub fn start(self: &Arc<Self>) {
        {
            let mut started = self.started.lock().unwrap_or_else(|e| e.into_inner());
            if *started {
                return;
            }
            *started = true;
        }
        let mgr = self.clone();
        std::thread::Builder::new()
            .name("aurora-dlmgr".into())
            .spawn(move || mgr.schedule_loop())
            .ok();
    }

    fn schedule_loop(self: Arc<Self>) {
        loop {
            let settings = self.settings();
            // 并发数以**真实存活的 worker 线程数**为准（暂停未退出的 worker 也占额度）
            let running = self
                .active_workers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len();
            let free = settings.concurrency.saturating_sub(running);

            if free > 0 {
                let next = {
                    let table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                    table.next_queued()
                };
                if let Some(id) = next {
                    if self.spawn_worker(id) {
                        continue; // 成功占了一个额度，立刻再判一次
                    }
                }
            }

            // 没事干就等唤醒，最多 800ms 空转一次（重试计时到期也靠这个）
            let guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
            let (_guard, _timeout) = self
                .wake
                .wait_timeout(guard, Duration::from_millis(800))
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// 返回 true 表示确实拉起了新 worker；同一 id 已有存活 worker 时绝不重复起线程。
    fn spawn_worker(self: &Arc<Self>, id: String) -> bool {
        {
            let mut active = self
                .active_workers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !active.insert(id.clone()) {
                return false;
            }
            let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(table.get(&id).map(|t| t.state), Some(TaskState::Queued))
                || !table.set_state(&id, TaskState::Preprocess)
            {
                active.remove(&id);
                return false;
            }
            table.update(&id, |t| t.message = "准备中…".into());
        }
        self.emit_task("state", self.task_of(&id));

        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("aurora-dl-{id}"))
            .spawn({
                let id2 = id.clone();
                move || {
                    me.run_task(&id2);
                    me.active_workers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id2);
                    // 唤醒调度器：若任务在 worker 退出途中被恢复成 Queued，现在可以安全重排了
                    me.notify();
                }
            });
        if let Err(e) = spawned {
            self.active_workers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            table.set_state(&id, TaskState::Failed);
            table.update(&id, |t| t.error = Some(format!("无法创建下载线程: {e}")));
            drop(table);
            crate::logger::log(&format!("[dl:{id}] 无法创建下载线程: {e}"));
            self.emit_task("failed", self.task_of(&id));
            return false;
        }
        true
    }

    /// 一个任务的完整生命周期：传输 →（失败则退避重试 / 刷新链接）→ 落库回调
    fn run_task(self: &Arc<Self>, id: &str) {
        let settings = self.settings();
        let chain = settings.effective_chain();
        let client = match http::client() {
            Ok(c) => c,
            Err(e) => {
                self.finish_failed(id, e.message());
                return;
            }
        };

        let mut task = self.task_of(id);
        let Some(ctl) = self.tasks.lock().unwrap_or_else(|e| e.into_inner()).control(id) else {
            return;
        };
        let mut streams = task.song.streams.clone();
        // 只保留降级链里允许的档位（用户可能中途降低了音质要求）
        let keep_all_single = streams.len() == 1;
        streams.retain(|s| keep_all_single || chain.contains(&s.quality));
        if streams.is_empty() {
            streams = task.song.streams.clone();
        }

        let songs_dir = self.songs_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let lyrics_dir = self.lyrics_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();

        // 进度推事件要做三重节流：时间、百分比、状态
        let last_emit = Mutex::new(Instant::now() - Duration::from_secs(1));
        let last_pct = Mutex::new(-1.0f64);

        loop {
            if ctl.cancel.load(Ordering::SeqCst) {
                self.settle(id, TaskState::Cancelled, "已取消");
                return;
            }
            if ctl.pause.load(Ordering::SeqCst) {
                self.settle(id, TaskState::Paused, "已暂停");
                return;
            }

            {
                let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                let cur = table.get(id).map(|t| t.state);
                // 状态被外部改成 Queued（暂停中被恢复重排）或其它状态时：
                // 本 worker 只负责退出，绝不把 Queued 改回 Downloading。
                if !matches!(cur, Some(TaskState::Preprocess | TaskState::Downloading)) {
                    return;
                }
                if cur == Some(TaskState::Preprocess) {
                    if !table.set_state(id, TaskState::Downloading) {
                        return;
                    }
                    table.update(id, |t| {
                        t.message = "传输中…".into();
                        t.error = None;
                    });
                }
            }
            self.emit_task("state", self.task_of(id));

            let mgr = self.clone();
            let limit_kbps = settings.speed_limit_kbps;
            // 每次尝试/续传独立计速：扣除断点续传已有偏移量，跨重试不累计旧时长
            let attempt_started = Instant::now();
            let first_done = std::sync::atomic::AtomicU64::new(u64::MAX);
            let on_progress = |done: u64, total: u64| {
                let base = {
                    let prev = first_done.load(Ordering::Relaxed);
                    if prev == u64::MAX {
                        first_done.store(done, Ordering::Relaxed);
                        done
                    } else {
                        prev.min(done)
                    }
                };
                let transferred = done.saturating_sub(base);
                let attempt_secs = attempt_started.elapsed().as_secs_f64();
                pace(transferred, attempt_started.elapsed(), limit_kbps);
                let mut last = last_emit.lock().unwrap_or_else(|e| e.into_inner());
                let pct = if total > 0 {
                    (done as f64 / total as f64) * 100.0
                } else {
                    0.0
                };
                let mut lp = last_pct.lock().unwrap_or_else(|e| e.into_inner());
                let big_step = (pct - *lp).abs() >= 1.0;
                let time_step = last.elapsed() >= Duration::from_millis(400);
                if !(big_step || time_step) {
                    return;
                }
                *last = Instant::now();
                *lp = pct;
                drop(lp);

                let speed = if attempt_secs > 0.2 {
                    transferred as f64 / attempt_secs
                } else {
                    0.0
                };
                let mut table = mgr.tasks.lock().unwrap_or_else(|e| e.into_inner());
                let is_dl = matches!(
                    table.get(id).map(|t| t.state),
                    Some(TaskState::Downloading)
                );
                if !is_dl {
                    return;
                }
                table.update(id, |t| {
                    t.downloaded = done;
                    if total > 0 {
                        t.total = total;
                    }
                    t.speed = speed;
                    t.progress = pct.clamp(0.0, 99.9);
                });
                let snap = table.get(id).cloned();
                drop(table);
                if let Some(snap) = snap {
                    mgr.emit_task("progress", snap);
                }
            };

            let log = |msg: &str| {
                crate::logger::log(&format!("[dl:{id}] {msg}"));
            };
            let ctx = RunCtx {
                songs_dir: &songs_dir,
                lyrics_dir: &lyrics_dir,
                settings: &settings,
                log: &log,
                on_progress: &on_progress,
            };

            let outcome = jobs::run(&mut task, &ctl, &ctx, &client, &mut streams);

            match outcome {
                Outcome::Done { audio_path, lrc_path } => {
                    // 完成前用户已取消/暂停 → 绝不标 100% Completed 也不发 done 事件
                    if ctl.cancel.load(Ordering::SeqCst) {
                        self.settle(id, TaskState::Cancelled, "已取消");
                        return;
                    }
                    if ctl.pause.load(Ordering::SeqCst) {
                        self.settle(id, TaskState::Paused, "已暂停");
                        return;
                    }
                    let lrc_s = lrc_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let completed = {
                        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                        if !table.set_state(id, TaskState::Postprocess) {
                            false
                        } else {
                            table.update(id, |t| {
                                t.audio_path = audio_path.to_string_lossy().to_string();
                                t.lrc_path = lrc_s.clone();
                            });
                            if table.set_state(id, TaskState::Completed) {
                                table.update(id, |t| {
                                    t.progress = 100.0;
                                    t.message = "已完成".into();
                                });
                                true
                            } else {
                                false
                            }
                        }
                    };
                    if !completed {
                        crate::logger::log(&format!(
                            "[dl:{id}] 完成落盘时状态已变更，跳过 Completed/done 事件"
                        ));
                        self.emit_task("state", self.task_of(id));
                        self.emit_all("changed");
                        return;
                    }
                    crate::logger::log(&format!(
                        "[dl:{id}] 完成 {} ({})",
                        audio_path.display(),
                        task.actual_quality.map(|q| q.label()).unwrap_or("-")
                    ));
                    self.emit_task("done", self.task_of(id));
                    self.emit_all("changed");
                    return;
                }
                Outcome::Interrupted(state) => {
                    // 暂停退出途中用户已点了恢复（状态已被 resume 置为 Queued 且清掉 pause）：
                    // 直接退出本 worker，把状态留给新 worker，绝不能改回 Paused。
                    if state == TaskState::Paused && !ctl.pause.load(Ordering::SeqCst) {
                        return;
                    }
                    self.settle(id, state, state.label());
                    return;
                }
                Outcome::Refresh { reason } => {
                    // 🔴 地址连续失败的上限（2026-12-16 用户拍板：最多刷新 5 次后终止）。
                    // 自定义音源脚本有时一直返回同一个已失效地址，刷新只会空转；
                    // 超过 5 次直接失败并说明原因，避免队列卡死。
                    const MAX_REFRESH: u32 = 5;
                    let refresh_n = {
                        let table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                        table.get(id).map(|t| t.refresh_count).unwrap_or(0)
                    };
                    if refresh_n >= MAX_REFRESH {
                        let msg = format!("地址连续失效（刷新 {} 次仍未拿到可用地址），已终止", refresh_n);
                        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                        table.update(id, |t| {
                            t.message = msg.clone();
                            t.error = Some(msg.clone());
                            t.speed = 0.0;
                        });
                        drop(table);
                        self.finish_failed(id, msg);
                        return;
                    }
                    let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                    table.update(id, |t| {
                        t.refresh_count += 1;
                        t.message = format!("{reason}，正在刷新地址…");
                    });
                    if !table.set_state(id, TaskState::Preprocess) {
                        // Preprocess 只能从 Queued 来，这里强行回 Queued 再进
                        let _ = table.set_state(id, TaskState::Queued);
                        table.update(id, |t| t.message = "重新排队".into());
                        drop(table);
                        self.emit_task("state", self.task_of(id));
                        self.notify();
                        return;
                    }
                    drop(table);
                    self.emit_task("state", self.task_of(id));

                    // 刷新地址时带上当前登录态：会员曲目的直链只有登录后能拿到
                    let creds = mgr_creds(self);
                    let fresh = jobs::refresh_streams(
                        &task.song.platform,
                        &task.song,
                        &chain,
                        &creds,
                    );
                    if fresh.is_empty() {
                        self.bump_or_fail(id, &mut task, "音频地址过期且刷新失败", true);
                        return;
                    }
                    streams = fresh;
                    crate::logger::log(&format!("[dl:{id}] 地址已刷新，继续"));
                    continue;
                }
                Outcome::Retry { error, .. } => {
                    let n = {
                        let table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                        table.get(id).map(|t| t.attempt).unwrap_or(0)
                    };
                    if n >= settings.max_attempts {
                        self.finish_failed(id, format!("连续 {} 次失败：{}", n, error.message()));
                        return;
                    }
                    // 指数退避：base * 2^(n-1)，上限 10s
                    let wait = (settings.retry_base_ms * 2u64.saturating_pow(n.saturating_sub(1)))
                        .min(10_000);
                    {
                        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                        if !table.set_state(id, TaskState::Retrying) {
                            return;
                        }
                        table.update(id, |t| {
                            t.message = format!("{} ms 后重试（第 {} 次）", wait, n);
                            t.error = Some(error.message());
                        });
                    }
                    self.emit_task("retry", self.task_of(id));

                    // 分段睡眠，期间可被取消/暂停打断
                    let until = Instant::now() + Duration::from_millis(wait);
                    while Instant::now() < until {
                        if ctl.cancel.load(Ordering::SeqCst) {
                            self.settle(id, TaskState::Cancelled, "已取消");
                            return;
                        }
                        if ctl.pause.load(Ordering::SeqCst) {
                            self.settle(id, TaskState::Paused, "已暂停");
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(120));
                    }
                    {
                        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                        if !table.set_state(id, TaskState::Downloading) {
                            return;
                        }
                    }
                    self.emit_task("state", self.task_of(id));
                    // 退避后重新回到循环（直接重试，不重新走排队）
                    continue;
                }
                Outcome::Failed(msg) => {
                    self.bump_or_fail(id, &mut task, &msg, false);
                    return;
                }
            }
        }
    }

    fn bump_or_fail(&self, id: &str, task: &mut DownloadTask, msg: &str, expiry: bool) {
        let max = self.settings().max_attempts;
        let attempt = self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|t| t.attempt)
            .unwrap_or(0);
        if !expiry && attempt < max {
            let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            if table.set_state(id, TaskState::Queued) {
                table.update(id, |t| {
                    t.message = "重新排队".into();
                    t.error = Some(msg.to_string());
                    t.progress = 0.0;
                    t.downloaded = 0;
                });
                drop(table);
                self.emit_task("state", self.task_of(id));
                self.notify();
                return;
            }
        }
        let _ = task;
        self.finish_failed(id, msg.to_string());
    }

    fn settle(&self, id: &str, state: TaskState, msg: &str) {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if !table.set_state(id, state) {
            drop(table);
            crate::logger::log(&format!(
                "[dl:{id}] settle 到 {:?} 被拒绝（状态已变化），不改写消息",
                state
            ));
            return;
        }
        table.update(id, |t| {
            t.speed = 0.0;
            t.message = msg.to_string();
        });
        drop(table);
        self.emit_task("state", self.task_of(id));
        self.emit_all("changed");
    }

    fn finish_failed(&self, id: &str, msg: String) {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if !table.set_state(id, TaskState::Failed) {
            drop(table);
            crate::logger::log(&format!("[dl:{id}] 标记失败被拒绝（状态已变化）：{msg}"));
            return;
        }
        table.update(id, |t| {
            t.error = Some(msg.clone());
            t.message = msg.clone();
            t.speed = 0.0;
        });
        drop(table);
        crate::logger::log(&format!("[dl:{id}] 失败: {msg}"));
        self.emit_task("failed", self.task_of(id));
        self.emit_all("changed");
    }
}

/// 拿一份当前凭据快照（下拉库只发生在这几个低频位置）
fn mgr_creds(mgr: &DownloadManager) -> Vec<crate::download::credential::PlatformCredential> {
    match mgr.credential() {
        Some(store) => ["netease", "kugou", "qqmusic"]
            .into_iter()
            .filter_map(|p| store.get(p))
            .collect(),
        None => Vec::new(),
    }
}

/// 全局限速：在每块写完后调用
pub fn pace(bytes_so_far: u64, elapsed: Duration, limit_kbps: u32) {
    if limit_kbps == 0 {
        return;
    }
    let allowed = (limit_kbps as f64 * 1024.0) * elapsed.as_secs_f64();
    if (bytes_so_far as f64) > allowed {
        let over = (bytes_so_far as f64 - allowed) / (limit_kbps as f64 * 1024.0);
        std::thread::sleep(Duration::from_secs_f64(over.min(0.5)));
    }
}

#[allow(unused_imports)]
pub use crate::download::tasks::DownloadSettings as Settings;

#[cfg(test)]
mod tests {
    use super::*;

    fn mgr() -> Arc<DownloadManager> {
        DownloadManager::new(
            DownloadSettings::default(),
            PathBuf::from("C:/AppData/cache/songs"),
            PathBuf::from("C:/AppData/cache/lyrics"),
            None,
        )
    }

    /// 换保存目录：音频和歌词都要跟着走（.lrc 与 .mp3 并排）
    #[test]
    fn save_dir_moves_both_outputs() {
        let m = mgr();
        let mut s = m.settings();
        s.save_dir = "D:/Music/Aurora".into();
        m.set_settings(s);
        assert_eq!(m.songs_dir.lock().unwrap().to_string_lossy(), "D:/Music/Aurora");
        assert_eq!(m.lyrics_dir.lock().unwrap().to_string_lossy(), "D:/Music/Aurora");
    }

    /// 空串 = 回到默认目录（不是"当前目录"）
    #[test]
    fn empty_save_dir_restores_default() {
        let m = mgr();
        let mut s = m.settings();
        s.save_dir = "D:/Music/Aurora".into();
        m.set_settings(s);

        let mut back = m.settings();
        back.save_dir = String::new();
        m.set_settings(back);

        let songs = m.songs_dir.lock().unwrap().clone();
        assert!(songs.ends_with("cache/songs") || songs.ends_with("cache\\songs"));
        assert!(!songs.to_string_lossy().contains("Aurora"));
    }

    fn dummy_remote() -> RemoteSong {
        RemoteSong {
            platform: "netease".into(),
            platform_name: "网易云音乐".into(),
            song_id: "t1".into(),
            name: "测试歌".into(),
            artist: "测试".into(),
            album: String::new(),
            duration: 1000,
            streams: vec![crate::download::types::AudioStream {
                url: "https://example.com/a.mp3".into(),
                quality: Quality::High,
                ext: "mp3".into(),
                referer: String::new(),
                ua: String::new(),
            }],
            lyric_text: String::new(),
            cover_url: String::new(),
            downloadable: true,
            note: String::new(),
            requested_quality: None,
            available_quality: None,
            source_ref: String::new(),
        }
    }

    #[test]
    fn cancelled_retry_queues_and_resets_refresh_count() {
        let m = mgr();
        let task = DownloadTask::new(dummy_remote(), 3, Quality::High);
        let id = task.id.clone();
        {
            let mut table = m.tasks.lock().unwrap();
            table.insert(task);
            table.set_state(&id, TaskState::Downloading);
            assert!(table.set_state(&id, TaskState::Cancelled));
            table.update(&id, |t| {
                t.refresh_count = 5;
                t.attempt = 3;
                t.progress = 42.0;
            });
        }
        assert!(m.retry(&id));
        let t = m.task_of(&id);
        assert_eq!(t.state, TaskState::Queued);
        assert_eq!(t.refresh_count, 0);
        assert_eq!(t.attempt, 0);
        assert_eq!(t.progress, 0.0);

        // 已取消任务不能被 pause
        let id2 = {
            let mut table = m.tasks.lock().unwrap();
            let mut t2 = DownloadTask::new(dummy_remote(), 3, Quality::High);
            t2.id = "dl-other".into();
            let k = t2.id.clone();
            table.insert(t2);
            table.set_state(&k, TaskState::Cancelled);
            k
        };
        assert!(!m.pause(&id2));
        assert!(!m.pause("no-such-task"));
    }

    #[test]
    fn spawn_worker_does_not_duplicate_active_worker() {
        let m = mgr();
        let task = DownloadTask::new(dummy_remote(), 3, Quality::High);
        let id = task.id.clone();
        m.tasks.lock().unwrap().insert(task);
        // 模拟该 id 已有存活 worker
        m.active_workers.lock().unwrap().insert(id.clone());
        assert!(!m.spawn_worker(id.clone()));
        assert_eq!(
            m.task_of(&id).state,
            TaskState::Queued,
            "已有存活 worker 时不得把状态改成 Preprocess"
        );
    }
}
