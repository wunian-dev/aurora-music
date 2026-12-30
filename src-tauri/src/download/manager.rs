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
use tauri::{AppHandle, Emitter, Manager};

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
    /// 队列持久化文件路径（`downloads.json`）。`None` = 不启用持久化（默认，供单元测试隔离磁盘）。
    persist_path: Mutex<Option<PathBuf>>,
    /// 进度变化产生的待落盘脏标记（由调度循环每 3s 节流写盘；关键状态变更直接 persist_now 立即写）
    persist_dirty: std::sync::atomic::AtomicBool,
    /// 串行化 `persist_now` 写盘，防多 worker 同时原子替换同一文件
    persist_io: Mutex<()>,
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
            persist_path: Mutex::new(None),
            persist_dirty: std::sync::atomic::AtomicBool::new(false),
            persist_io: Mutex::new(()),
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

    // ------------------------------------------------------------ 队列持久化（第三批）

    /// 启用队列持久化并从 `downloads.json` 恢复上次会话任务（在 `set_app` 前调用，只做内存恢复与规范化）。
    /// 文件不存在 → 干净启动；文件损坏 → 改名留证 `.corrupt` 后按空队列启动，绝不 panic、不覆盖原损坏文件。
    pub fn enable_persistence(&self, path: PathBuf) {
        *self.persist_path.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.clone());
        if !path.is_file() {
            return;
        }
        let raw = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                crate::logger::log(&format!("[dl] 读取 downloads.json 失败（按空队列启动）: {e}"));
                return;
            }
        };
        match serde_json::from_slice::<Vec<DownloadTask>>(&raw) {
            Ok(mut list) => {
                let restored_count = list.len();
                let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                for t in &mut list {
                    normalize_restored_task(t);
                    table.insert(t.clone());
                }
                drop(table);
                self.persist_now();
                if restored_count > 0 {
                    crate::logger::log(&format!("[dl] 已从 downloads.json 恢复 {restored_count} 条下载任务记录"));
                }
            }
            Err(e) => {
                let corrupt = path.with_extension("json.corrupt");
                let _ = std::fs::rename(&path, &corrupt);
                crate::logger::log(&format!("[dl] downloads.json 损坏（已备份为 {}），按空队列启动: {e}", corrupt.display()));
            }
        }
    }

    fn mark_dirty(&self) {
        self.persist_dirty.store(true, Ordering::Relaxed);
    }

    /// 立即把当前队列快照原子写入 `downloads.json`（未启用持久化时为空操作，单测不写磁盘）。
    pub fn persist_now(&self) {
        let _io = self.persist_io.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.persist_path.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(path) = path else { return };
        // 控制持久化体积：优先保留所有在途任务，终态历史最多带最近若干条（内存队列不受截断影响）
        let mut list = self.snapshot_state().0;
        if list.len() > 300 {
            let mut non_terminal: Vec<DownloadTask> = list.iter().filter(|t| !t.state.is_terminal()).cloned().collect();
            let mut terminal: Vec<DownloadTask> = list.iter().filter(|t| t.state.is_terminal()).cloned().collect();
            non_terminal.sort_by_key(|t| t.created_at);
            terminal.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
            non_terminal.truncate(300);
            let room = 300usize.saturating_sub(non_terminal.len());
            terminal.truncate(room);
            let mut merged = non_terminal;
            merged.extend(terminal);
            merged.sort_by_key(|t| t.created_at);
            list = merged;
        }
        match serde_json::to_vec(&list) {
            Ok(bytes) => {
                if let Err(e) = crate::state::write_atomic(&path, &bytes) {
                    crate::logger::log(&format!("[dl] 写入 downloads.json 失败: {e}"));
                } else {
                    self.persist_dirty.store(false, Ordering::Relaxed);
                }
            }
            Err(e) => crate::logger::log(&format!("[dl] 序列化下载队列失败: {e}")),
        }
    }

    /// 启动时清理孤儿 `.part` / 歌词临时文件（只删不在当前队列保护集合内、且已超 24h 未修改的文件）。
    fn cleanup_orphan_parts(&self) {
        let dir = self.songs_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        let protected: std::collections::HashSet<String> = {
            let table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            table
                .snapshot()
                .iter()
                .map(|t| path_key_lower(&crate::download::jobs::part_path(&dir, t)))
                .collect()
        };
        let now = std::time::SystemTime::now();
        let mut cleaned = 0usize;
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let fname = p.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
            let is_part = fname.ends_with(".part");
            let is_lrc_tmp = fname.ends_with(".dltmp");
            if !is_part && !is_lrc_tmp {
                continue;
            }
            if is_part && protected.contains(&path_key_lower(&p)) {
                continue; // 当前队列任务仍在使用（含暂停续传）的 .part 绝不删
            }
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|mt| now.duration_since(mt).ok())
                .map(|d| d >= Duration::from_secs(24 * 3600))
                .unwrap_or(false);
            if !stale {
                continue;
            }
            if std::fs::remove_file(&p).is_ok() {
                cleaned += 1;
                if is_part {
                    let mut url_marker = p.as_os_str().to_os_string();
                    url_marker.push(".url");
                    let _ = std::fs::remove_file(PathBuf::from(url_marker));
                }
            }
        }
        if cleaned > 0 {
            crate::logger::log(&format!("[dl] 启动清理超过 24h 无任务归属的孤儿 .part/临时文件 {cleaned} 个"));
        }
    }

    fn clean_part_for_task(&self, task: &DownloadTask) {
        if matches!(task.state, TaskState::Completed | TaskState::Skipped) {
            return;
        }
        let dir = self.songs_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
        crate::download::jobs::clean_part_files(&dir, task);
    }

    // ------------------------------------------------------------ 后端自治入库（第三批）

    /// 记录入库结果到任务并持久化；`emit_event=true` 时推一条 `ingest` 事件供前端即时刷新该行（不触发下载完成 toast）。
    pub fn note_ingest_result(&self, task_id: &str, ok: bool, err: Option<String>, emit_event: bool) {
        {
            let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            table.update(task_id, |t| {
                t.ingested = ok;
                t.ingest_error = if ok { None } else { err };
            });
        }
        self.persist_now();
        if emit_event {
            self.emit_task("ingest", self.task_of(task_id));
        }
    }

    /// 后端直接执行下载入库事务（不依赖前端窗口监听 `done` 事件）。
    /// 内部有 `ingested` 标记与 `download_ingest_blocking` 路径去重双保险，重复调用安全幂等。
    pub fn run_backend_ingest(&self, id: &str) {
        {
            let table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            let Some(t) = table.get(id) else { return };
            if t.ingested || t.state != TaskState::Completed {
                return;
            }
            if t.audio_path.is_empty() || !std::path::Path::new(&t.audio_path).is_file() {
                drop(table);
                self.note_ingest_result(id, false, Some("本地成品音频文件已不在原位置".into()), false);
                return;
            }
        }
        let app = self.app.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(app) = app else { return }; // 纯内存单测无 AppHandle → 跳过真实入库调用
        let Some(st) = app.try_state::<crate::state::AppState>() else { return };
        match crate::commands::download_ingest_blocking(&st, id, false) {
            Ok(_) => {
                crate::logger::log(&format!("[dl:{id}] 后端自动入库成功"));
                self.note_ingest_result(id, true, None, false);
                let _ = app.emit("library-changed", ());
            }
            Err(e) => {
                crate::logger::log(&format!("[dl:{id}] 后端自动入库失败: {e}"));
                self.note_ingest_result(id, false, Some(e), false);
            }
        }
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
        if !song.downloadable || song.streams.is_empty() {
            return Err(if song.note.is_empty() {
                "该曲目没有可用的音频地址".to_string()
            } else {
                song.note.clone()
            });
        }
        let (id, is_new, task) = self.insert_task_internal(song, None)?;
        if is_new {
            self.persist_now();
            self.emit_all("added");
            self.emit_task("state", task);
            self.notify();
        }
        Ok(id)
    }

    /// 懒解析入队：只凭曲目身份与元信息提示毫秒级入队（不联网、不预取限时 URL），直链留给 Worker 轮到时现场解析。
    pub fn enqueue_lazy(&self, req: crate::download::tasks::LazyEnqueueRequest) -> Result<String, String> {
        let song = build_lazy_placeholder(&req)?;
        let req_preferred = req.preferred;
        let (id, is_new, task) = self.insert_task_internal_with_pref(
            song,
            Some(req),
            req_preferred,
        )?;
        if is_new {
            self.persist_now();
            self.emit_all("added");
            self.emit_task("state", task);
            self.notify();
        }
        Ok(id)
    }

    /// 批量懒解析入队：整批一次性入库、只广播一次队列事件，几十首也能毫秒级全部出现在队列里。
    pub fn enqueue_lazy_batch(
        &self,
        reqs: Vec<crate::download::tasks::LazyEnqueueRequest>,
    ) -> Result<Vec<String>, String> {
        if reqs.len() > 500 {
            return Err("单次批量入队最多 500 首".into());
        }
        let mut ids: Vec<String> = Vec::with_capacity(reqs.len());
        let mut any_new = false;
        for req in reqs {
            match build_lazy_placeholder(&req) {
                Ok(song) => {
                    let (id, is_new, _task) =
                        self.insert_task_internal_with_pref(song, Some(req.clone()), req.preferred)?;
                    ids.push(id);
                    any_new |= is_new;
                }
                Err(e) => return Err(e),
            }
        }
        if any_new {
            self.persist_now();
            self.emit_all("added");
            self.notify();
        }
        Ok(ids)
    }

    fn insert_task_internal(
        &self,
        song: RemoteSong,
        lazy_ref: Option<crate::download::tasks::LazyEnqueueRequest>,
    ) -> Result<(String, bool, DownloadTask), String> {
        let pref = lazy_ref.as_ref().and_then(|r| r.preferred);
        self.insert_task_internal_with_pref(song, lazy_ref, pref)
    }

    fn insert_task_internal_with_pref(
        &self,
        song: RemoteSong,
        lazy_ref: Option<crate::download::tasks::LazyEnqueueRequest>,
        preferred_override: Option<Quality>,
    ) -> Result<(String, bool, DownloadTask), String> {
        let settings = self.settings();
        let preferred = preferred_override.unwrap_or(settings.preferred_quality);
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        // 同一首歌（同平台同 id）只在「仍在途（未终态）」时防重复入队；
        // 已 Completed / Skipped 的任务不拦截 —— 允许重新下载补封面/补歌词/重新入库。
        if let Some(dup) = table.snapshot().into_iter().find(|t| {
            t.song.platform == song.platform
                && t.song.song_id == song.song_id
                && !t.state.is_terminal()
        }) {
            return Ok((dup.id.clone(), false, dup.clone()));
        }
        let replace_lower_quality = lazy_ref.as_ref().map(|r| r.replace_lower_quality).unwrap_or(false);
        let mut task = DownloadTask::new(song, settings.max_attempts, preferred);
        task.lazy_ref = lazy_ref;
        task.replace_lower_quality = replace_lower_quality;
        task.message = if task.lazy_ref.is_some() { "已加入队列，待取链".into() } else { "等待开始".into() };
        let id = task.id.clone();
        table.insert(task.clone());
        Ok((id, true, task))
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
        if ok {
            self.persist_now();
        }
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
        if ok {
            self.persist_now();
        }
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
        // 清理 .part：无存活 worker 的（排队/暂停态取消）由这里直接清；有存活 worker 的由 worker 退出传输时自行 clean_part
        let has_live_worker = self
            .active_workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id);
        if ok && !has_live_worker {
            if let Some(task_snap) = self.tasks.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned() {
                self.clean_part_for_task(&task_snap);
            }
        }
        if ok {
            self.persist_now();
        }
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
            self.persist_now();
            self.notify();
        }
        ok
    }

    pub fn remove(&self, id: &str) -> bool {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ctl) = table.control(id) {
            ctl.cancel.store(true, Ordering::SeqCst);
        }
        let removed_task = table.remove(id);
        drop(table);
        let removed = removed_task.is_some();
        if let Some(t) = &removed_task {
            // 有存活 worker 时留给 worker 退出自清理；否则直接清理残留半截 .part（不动已完成成品）
            let has_live_worker = self
                .active_workers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(id);
            if !has_live_worker {
                self.clean_part_for_task(t);
            }
        }
        if removed {
            self.persist_now();
            self.emit_all("removed");
        }
        removed
    }

    /// 清空已结束的任务（保留在跑和排队的）
    pub fn clear_finished(&self) -> usize {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let removed_tasks: Vec<DownloadTask> = table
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
            .collect();
        for t in &removed_tasks {
            table.remove(&t.id);
        }
        drop(table);
        for t in &removed_tasks {
            self.clean_part_for_task(t);
        }
        if !removed_tasks.is_empty() {
            self.persist_now();
            self.emit_all("cleared");
        }
        removed_tasks.len()
    }

    /// 全部暂停（未结束的）：批量改完状态只广播一次，避免 N 个任务触发 3N 个 IPC 事件风暴
    pub fn pause_all(&self) -> usize {
        let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = table
            .snapshot()
            .into_iter()
            .filter(|t| {
                matches!(
                    t.state,
                    TaskState::Queued
                        | TaskState::Downloading
                        | TaskState::Preprocess
                        | TaskState::Postprocess
                        | TaskState::Retrying
                )
            })
            .map(|t| t.id)
            .collect();
        let mut n = 0;
        for id in &ids {
            if let Some(ctl) = table.control(id) {
                ctl.pause.store(true, Ordering::SeqCst);
            }
            if table.set_state(id, TaskState::Paused) {
                table.update(id, |t| {
                    t.message = "已暂停".into();
                    t.speed = 0.0;
                });
                n += 1;
            }
        }
        drop(table);
        if n > 0 {
            self.persist_now();
            self.emit_all("changed");
            self.notify();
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

    /// 查询任务是否带「重下高音质替换旧低码率文件」标记（持久化在任务对象上，跨重载不丢）。
    pub fn task_replace_lower_quality(&self, task_id: &str) -> bool {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(task_id)
            .map(|t| t.replace_lower_quality)
            .unwrap_or(false)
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

        // 启动后台恢复事务：① 清理历史孤儿 .part / .dltmp（超 24h 且无任务归属）；
        // ② 上次已下载完成但因关闭/重载等原因尚未入库的任务自动补入库（后端自治，不等前端事件）。
        let bg = self.clone();
        std::thread::Builder::new()
            .name("aurora-dl-startup".into())
            .spawn(move || {
                bg.cleanup_orphan_parts();
                let pending: Vec<String> = bg
                    .tasks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .snapshot()
                    .into_iter()
                    .filter(|t| t.state == TaskState::Completed && !t.ingested)
                    .map(|t| t.id)
                    .collect();
                if !pending.is_empty() {
                    crate::logger::log(&format!("[dl] 启动检查到 {} 个已下载但未入库的任务，自动补入库…", pending.len()));
                    for id in pending {
                        bg.run_backend_ingest(&id);
                    }
                    bg.persist_now();
                    bg.emit_all("changed");
                }
            })
            .ok();
    }

    fn schedule_loop(self: Arc<Self>) {
        let mut last_persist = Instant::now();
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

            // 进度节流落盘：每 3s 检查一次脏标记，只写一次 downloads.json（绝不在 400ms 进度回调里直接写盘）
            if last_persist.elapsed() >= Duration::from_secs(3) {
                last_persist = Instant::now();
                if self.persist_dirty.load(Ordering::Relaxed) {
                    self.persist_now();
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
        // 音频流传输使用共享连接池（读空闲 20s 超时，跨任务复用 Keep-Alive，不新建独立 runtime 线程）
        let client = match http::download_client() {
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
                mgr.mark_dirty();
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

            // ---------- 懒解析：轮到这首歌真正要传时，才现场取最新鲜的直链 ----------
            // 若解析失败需要重试，task.lazy_ref 保持 Some 且 schedule_retry 回到 Downloading，
            // 下一轮循环会再次进入本分支重试取链；成功后清空 lazy_ref 并填上 task.song.streams。
            if let Some(lazy) = task.lazy_ref.clone() {
                {
                    let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                    table.update(id, |t| {
                        t.message = "正在解析音源直链…".into();
                        t.error = None;
                    });
                }
                self.emit_task("state", self.task_of(id));

                let pref = lazy.preferred.unwrap_or(settings.preferred_quality);
                // 首次尝试允许读 45s 短缓存提速；重试时绕过缓存强制现场取新地址
                let allow_cache = task.attempt <= 1;
                let creds = mgr_creds(self);
                match crate::download::resolve_for_download(&lazy, pref, &creds, allow_cache) {
                    Ok(song) if !song.downloadable || song.streams.is_empty() => {
                        let reason = if song.note.trim().is_empty() {
                            format!("「{}」解析后没有可用的音频直链（可能需登录会员、付费或已下架）", song.name)
                        } else {
                            song.note.clone()
                        };
                        crate::logger::log(&format!("[dl:{id}] 懒解析无可下载直链: {reason}"));
                        self.finish_failed(id, reason);
                        return;
                    }
                    Ok(song) => {
                        if ctl.cancel.load(Ordering::SeqCst) {
                            self.settle(id, TaskState::Cancelled, "已取消");
                            return;
                        }
                        if ctl.pause.load(Ordering::SeqCst) {
                            self.settle(id, TaskState::Paused, "已暂停");
                            return;
                        }
                        // 写回队列表，前端列表立刻看到准确的歌名/歌手/封面/时长/歌词信息
                        {
                            let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                            table.update(id, |t| {
                                t.song = song.clone();
                                t.lazy_ref = None;
                                t.message = "直链已获取，准备传输…".into();
                            });
                        }
                        task.song = song;
                        task.lazy_ref = None;
                        self.persist_now();
                        let keep_all_single = task.song.streams.len() == 1;
                        streams = task.song.streams.clone();
                        streams.retain(|s| keep_all_single || chain.contains(&s.quality));
                        if streams.is_empty() {
                            streams = task.song.streams.clone();
                        }
                        crate::logger::log(&format!(
                            "[dl:{id}] 懒解析取链成功: {} - {}（直链新鲜，立即开始传输）",
                            task.song.artist, task.song.name
                        ));
                    }
                    Err(e) => {
                        crate::logger::log(&format!("[dl:{id}] 懒解析取链失败: {e}"));
                        // 明确无版权/付费/参数无效/确定性配置错误（未内置取链、未启用或未声明脚本、未登录等）
                        // 属不可恢复错误直接终止，绝不让用户白等 3 次退避重试。
                        let permanent = [
                            "不支持", "标识无效", "已下架", "付费", "无版权", "需会员", "会员/付费",
                            "未内置取链", "未启用", "未声明", "未提供", "未登录",
                        ]
                            .iter()
                            .any(|kw| e.contains(kw));
                        if permanent {
                            self.finish_failed(id, format!("解析音频地址失败：{e}"));
                            return;
                        }
                        if self.schedule_retry(
                            id,
                            &ctl,
                            settings.max_attempts,
                            settings.retry_base_ms,
                            &format!("解析音频地址失败：{e}"),
                        ) {
                            continue;
                        }
                        return;
                    }
                }
            }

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
                        apply_done_to_table(&mut table, id, &audio_path, &lrc_s, &task)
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
                    // 🔴 第三批：后端自治入库 —— 先把曲库事务做完，再发 done 事件！
                    //    这样前端收到 done 时 task.ingested / task.ingestError 已是最终真实结果：
                    //    前端只负责刷新列表与弹一次提示，不再自行 invoke downloadIngest（杜绝重复 toast 与重载漏入库）。
                    self.run_backend_ingest(id);
                    self.persist_now();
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
                        // 刷新接口偶发失败也走受控退避重试（受 max_attempts 保护，不额外消耗 refresh 额度）
                        if self.schedule_retry(id, &ctl, settings.max_attempts, settings.retry_base_ms, "音频地址过期且刷新失败") {
                            continue;
                        }
                        return;
                    }
                    streams = fresh;
                    crate::logger::log(&format!("[dl:{id}] 地址已刷新，继续"));
                    continue;
                }
                Outcome::Retry { error, .. } => {
                    if self.schedule_retry(id, &ctl, settings.max_attempts, settings.retry_base_ms, &error.message()) {
                        continue;
                    }
                    return;
                }
                Outcome::Failed(msg) => {
                    // 业务/内容层面明确不可重试的失败（假文件、提示音、本地权限冲突等）直接终态结束。
                    // 旧实现调 bump_or_fail 试图 Downloading -> Queued 被状态机拒绝（恒非法迁移），属死代码。
                    self.finish_failed(id, msg);
                    return;
                }
            }
        }
    }

    /// 受控退避重试：走状态机合法路径 `Downloading -> Retrying -> Downloading`。
    /// `set_state(Downloading)` 会自动累加 `attempt`（首次进入 Downloading 时为 1），
    /// 因此 `attempt` 即当前已进行的尝试次数（含首次），`attempt >= max_attempts` 即达到上限。
    /// 返回 `true` 表示已完成退避并回到 Downloading，调用方应继续循环重试；`false` 表示已终止或被打断。
    fn schedule_retry(
        &self,
        id: &str,
        ctl: &Arc<crate::download::tasks::TaskControl>,
        max_attempts: u32,
        retry_base_ms: u64,
        reason: &str,
    ) -> bool {
        let n = self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|t| t.attempt)
            .unwrap_or(0);
        if n >= max_attempts {
            self.finish_failed(id, format!("连续 {n} 次尝试失败：{reason}"));
            return false;
        }
        // 指数退避：base * 2^(n-1)，上限 10s
        let wait = (retry_base_ms * 2u64.saturating_pow(n.saturating_sub(1))).min(10_000);
        {
            let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            if !table.set_state(id, TaskState::Retrying) {
                self.finish_failed(id, format!("尝试重试失败：{reason}"));
                return false;
            }
            table.update(id, |t| {
                t.message = format!("等待 {} 秒后重试（第 {} 次，共最多 {} 次尝试）", wait / 1000, n, max_attempts);
                t.error = Some(reason.to_string());
            });
        }
        self.persist_now();
        self.emit_task("retry", self.task_of(id));

        // 分段睡眠，期间可被取消/暂停打断
        let until = Instant::now() + Duration::from_millis(wait);
        while Instant::now() < until {
            if ctl.cancel.load(Ordering::SeqCst) {
                self.settle(id, TaskState::Cancelled, "已取消");
                return false;
            }
            if ctl.pause.load(Ordering::SeqCst) {
                self.settle(id, TaskState::Paused, "已暂停");
                return false;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        {
            let mut table = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            if !table.set_state(id, TaskState::Downloading) {
                self.finish_failed(id, "重试时任务状态已变更".into());
                return false;
            }
        }
        self.emit_task("state", self.task_of(id));
        true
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
        let snap = table.get(id).cloned();
        drop(table);
        if state == TaskState::Cancelled {
            // 已取消的任务清理残留 .part 释放磁盘空间；Failed 保留 .part 供手动重试续传
            if let Some(t) = &snap {
                self.clean_part_for_task(t);
            }
        }
        self.persist_now();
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
        self.persist_now();
        self.emit_task("failed", self.task_of(id));
        self.emit_all("changed");
    }
}

fn path_key_lower(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// 重启恢复时对一条持久化任务做状态规范化（纯函数，便于单测）：
/// - 上次运行中正在下载/排队/重试/后处理/预处理的任务 → 转回 `Queued` 自动继续下载（重置重试计数，用户手动暂停除外）；
/// - 用户手动 `Paused` 的任务 → 保持 `Paused`（尊重用户意图）；
/// - 终态（`Completed` / `Failed` / `Cancelled` / `Skipped`）→ 原样保留（Completed 未 ingested 的交给启动补入库）。
pub(crate) fn normalize_restored_task(t: &mut DownloadTask) {
    match t.state {
        TaskState::Preprocess
        | TaskState::Downloading
        | TaskState::Postprocess
        | TaskState::Retrying
        | TaskState::Queued => {
            t.state = TaskState::Queued;
            t.attempt = 0;
            t.refresh_count = 0;
            t.speed = 0.0;
            t.error = None;
            t.message = if t.lazy_ref.is_some() { "已恢复，待解析直链下载".into() } else { "已恢复，等待继续下载".into() };
        }
        TaskState::Paused => {
            t.speed = 0.0;
            t.message = "已暂停".into();
        }
        _ => {
            t.speed = 0.0;
        }
    }
}

/// 为懒解析任务构造占位 `RemoteSong`：列表立即能显示歌名/歌手/专辑/封面/时长，streams 留空待 Worker 现场解析。
fn build_lazy_placeholder(req: &crate::download::tasks::LazyEnqueueRequest) -> Result<RemoteSong, String> {
    let sid = req.source_id.trim();
    let tid = req.track_id.trim();
    if sid.is_empty() || tid.is_empty() {
        return Err("入队参数缺失：音源或曲目 ID 为空".into());
    }
    Ok(RemoteSong {
        platform: sid.to_string(),
        platform_name: crate::download::adapters::platform_key_name(sid),
        song_id: tid.to_string(),
        name: if req.title.trim().is_empty() { format!("曲目 {tid}") } else { req.title.trim().to_string() },
        artist: req.artist.trim().to_string(),
        album: req.album.trim().to_string(),
        duration: req.duration_secs.saturating_mul(1000),
        streams: Vec::new(),
        lyric_text: String::new(),
        cover_url: req.cover_url.trim().to_string(),
        downloadable: true,
        note: String::new(),
        requested_quality: req.preferred,
        available_quality: None,
        source_ref: String::new(),
    })
}

/// 任务完成时把 `jobs::run` 算出的完整结果写回 `TaskTable` 并迁移到 `Completed`。
/// 单独抽出是为了能用纯内存单测直接守护「音质 / 封面 / 续传 / 大小 / 降级轨迹不丢失」。
pub(crate) fn apply_done_to_table(
    table: &mut TaskTable,
    id: &str,
    audio_path: &std::path::Path,
    lrc_path: &str,
    local: &DownloadTask,
) -> bool {
    if !table.set_state(id, TaskState::Postprocess) {
        return false;
    }
    let actual_q = local.actual_quality;
    let cover_embedded = local.cover_embedded;
    let resumed_flag = local.resumed;
    let size_bytes = local.size;
    let trail = local.quality_trail.clone();
    let audio_s = audio_path.to_string_lossy().to_string();
    let lrc_s = lrc_path.to_string();
        table.update(id, |t| {
            t.audio_path = audio_s;
            t.lrc_path = lrc_s;
            t.ingested = false; // 新一轮完成重新走自治入库（成功后由 note_ingest_result 置回 true）
            t.ingest_error = None;
            t.actual_quality = actual_q;
        t.cover_embedded = cover_embedded;
        t.resumed = resumed_flag;
        if size_bytes > 0 {
            t.size = size_bytes;
        }
        t.quality_trail = trail;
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
    fn done_writeback_preserves_quality_cover_resume_size_and_trail() {
        let m = mgr();
        let task = DownloadTask::new(dummy_remote(), 3, Quality::Lossless);
        let id = task.id.clone();
        {
            let mut table = m.tasks.lock().unwrap();
            table.insert(task);
            assert!(table.set_state(&id, TaskState::Preprocess));
            assert!(table.set_state(&id, TaskState::Downloading));
            // jobs::run 在 worker 本地副本上写结果
            let mut local = table.get(&id).unwrap().clone();
            local.actual_quality = Some(Quality::High);
            local.cover_embedded = true;
            local.resumed = true;
            local.size = 8_456_123;
            local.quality_trail = vec![
                crate::download::tasks::QualityAttempt {
                    requested: Quality::Lossless,
                    result: "实为有损容器 mp3".into(),
                    ok: false,
                },
                crate::download::tasks::QualityAttempt {
                    requested: Quality::High,
                    result: "下载成功".into(),
                    ok: true,
                },
            ];
            assert!(apply_done_to_table(&mut table, &id, std::path::Path::new("C:/Music/a.mp3"), "C:/Music/a.lrc", &local));

            let saved = table.get(&id).unwrap();
            assert_eq!(saved.state, TaskState::Completed);
            assert_eq!(saved.actual_quality, Some(Quality::High));
            assert!(saved.cover_embedded, "封面内嵌结果必须写回队列表");
            assert!(saved.resumed, "续传标记必须写回队列表");
            assert_eq!(saved.size, 8_456_123);
            assert_eq!(saved.lrc_path, "C:/Music/a.lrc");
            assert_eq!(saved.quality_trail.len(), 2, "降级轨迹必须写回队列表");
        }
        let _ = id;
    }

    #[test]
    fn completed_task_allows_reenqueue_but_inflight_is_deduped() {
        let m = mgr();
        let song = dummy_remote();
        let first_id = m.enqueue(song.clone()).expect("首次入队成功");
        // 在途（Queued）时重复入队 → 返回同一 id，不新增任务
        let dup_id = m.enqueue(song.clone()).expect("在途重复入队返回旧 id");
        assert_eq!(dup_id, first_id);
        assert_eq!(m.list().0.len(), 1);

        // 推到 Completed 终态后再次入队 → 必须允许新建任务（补封面/补歌词/重新入库）
        {
            let mut table = m.tasks.lock().unwrap();
            assert!(table.set_state(&first_id, TaskState::Preprocess));
            assert!(table.set_state(&first_id, TaskState::Downloading));
            assert!(table.set_state(&first_id, TaskState::Postprocess));
            assert!(table.set_state(&first_id, TaskState::Completed));
        }
        let second_id = m.enqueue(song.clone()).expect("已完成任务不应拦截再次下载");
        assert_ne!(second_id, first_id, "Completed 后再次入队应生成新任务 id");
        assert_eq!(m.list().0.len(), 2);

        // 把第二个任务推到 Paused（非终态）→ 仍应去重
        {
            let mut table = m.tasks.lock().unwrap();
            assert!(table.set_state(&second_id, TaskState::Paused));
        }
        let third = m.enqueue(song).expect("Paused 属于在途任务应去重");
        assert_eq!(third, second_id);
        assert_eq!(m.list().0.len(), 2);
    }

    #[test]
    fn schedule_retry_uses_legal_transitions_and_stops_at_max_attempts() {
        let m = mgr();
        let task = DownloadTask::new(dummy_remote(), 3, Quality::High);
        let id = task.id.clone();
        let ctl = {
            let mut table = m.tasks.lock().unwrap();
            let ctl = table.insert(task);
            assert!(table.set_state(&id, TaskState::Preprocess));
            assert!(table.set_state(&id, TaskState::Downloading));
            ctl
        };
        // 第 1 次尝试（attempt=1）失败 → 退避重试回 Downloading，attempt 变 2
        assert!(m.schedule_retry(&id, &ctl, 3, 5, "网络抖动"));
        assert_eq!(m.task_of(&id).state, TaskState::Downloading);
        assert_eq!(m.task_of(&id).attempt, 2);
        // 第 2 次尝试（attempt=2）失败 → 退避重试，attempt 变 3
        assert!(m.schedule_retry(&id, &ctl, 3, 5, "网络抖动"));
        assert_eq!(m.task_of(&id).attempt, 3);
        // 第 3 次尝试（attempt=3 >= max_attempts=3）失败 → 终止并标 Failed
        assert!(!m.schedule_retry(&id, &ctl, 3, 5, "仍然超时"));
        let fin = m.task_of(&id);
        assert_eq!(fin.state, TaskState::Failed);
        assert!(fin.error.unwrap_or_default().contains("连续 3 次尝试失败"));
    }

    #[test]
    fn pause_all_pauses_all_active_states_including_postprocess_retrying() {
        let m = mgr();
        let mut ids = Vec::new();
        for i in 0..4 {
            let mut s = dummy_remote();
            s.song_id = format!("song-{i}");
            let t = DownloadTask::new(s, 3, Quality::High);
            ids.push(t.id.clone());
            m.tasks.lock().unwrap().insert(t);
        }
        {
            let mut table = m.tasks.lock().unwrap();
            assert!(table.set_state(&ids[1], TaskState::Preprocess));
            assert!(table.set_state(&ids[1], TaskState::Downloading));
            assert!(table.set_state(&ids[2], TaskState::Preprocess));
            assert!(table.set_state(&ids[2], TaskState::Downloading));
            assert!(table.set_state(&ids[2], TaskState::Retrying));
            assert!(table.set_state(&ids[3], TaskState::Preprocess));
            assert!(table.set_state(&ids[3], TaskState::Downloading));
            assert!(table.set_state(&ids[3], TaskState::Postprocess));
            assert!(table.set_state(&ids[3], TaskState::Completed));
        }
        assert_eq!(m.pause_all(), 3, "Queued/Downloading/Retrying 三个在途任务应全部暂停");
        assert_eq!(m.task_of(&ids[0]).state, TaskState::Paused);
        assert_eq!(m.task_of(&ids[1]).state, TaskState::Paused);
        assert_eq!(m.task_of(&ids[2]).state, TaskState::Paused);
        assert_eq!(m.task_of(&ids[3]).state, TaskState::Completed);
    }

    #[test]
    fn lazy_enqueue_inserts_immediately_without_network_and_persists_flags() {
        let m = mgr();
        let req = crate::download::tasks::LazyEnqueueRequest {
            source_id: "kuwo".into(),
            track_id: "kw-12345".into(),
            title: "懒解析测试歌".into(),
            artist: "测试歌手".into(),
            album: "测试专辑".into(),
            duration_secs: 200,
            cover_url: "https://img.example/c.jpg".into(),
            preferred: None,
            replace_lower_quality: true,
        };
        // 不启动 DownloadManager 后台线程，证明入队本身零网络、毫秒完成
        let t0 = Instant::now();
        let id = m.enqueue_lazy(req.clone()).expect("懒解析入队成功");
        assert!(t0.elapsed() < Duration::from_millis(200), "懒解析入队不得联网阻塞");
        let t = m.task_of(&id);
        assert_eq!(t.state, TaskState::Queued);
        assert_eq!(t.song.platform, "kuwo");
        assert_eq!(t.song.song_id, "kw-12345");
        assert_eq!(t.song.name, "懒解析测试歌");
        assert_eq!(t.song.duration, 200_000);
        assert!(t.lazy_ref.is_some(), "未取链前应携带懒解析引用");
        assert!(t.replace_lower_quality, "重下高音质标记应持久化在任务上");
        assert!(m.task_replace_lower_quality(&id));

        // 在途重复懒解析入队 → 返回同一 id 不重复建任务
        let dup = m.enqueue_lazy(req.clone()).expect("在途去重");
        assert_eq!(dup, id);
        assert_eq!(m.list().0.len(), 1);

        // 空 track_id 应直接拒绝
        let mut bad = req;
        bad.track_id = "  ".into();
        assert!(m.enqueue_lazy(bad).is_err());
    }

    #[test]
    fn lazy_batch_enqueue_dedupes_inflight_and_returns_one_id_per_input() {
        let m = mgr();
        let reqs: Vec<crate::download::tasks::LazyEnqueueRequest> = (0..20)
            .map(|i| crate::download::tasks::LazyEnqueueRequest {
                source_id: "netease".into(),
                track_id: format!("{}", 1000 + (i % 18)), // 第 19、20 首与前两首重复
                title: format!("批量歌 {i}"),
                artist: "歌手".into(),
                album: String::new(),
                duration_secs: 180,
                cover_url: String::new(),
                preferred: None,
                replace_lower_quality: false,
            })
            .collect();
        let ids = m.enqueue_lazy_batch(reqs).expect("批量入队成功");
        assert_eq!(ids.len(), 20, "每个输入都对应返回一个任务 id");
        assert_eq!(ids[18], ids[0], "批量内重复曲目复用同一在途任务");
        assert_eq!(ids[19], ids[1]);
        assert_eq!(m.list().0.len(), 18, "实际只插入 18 个不重复任务");
        assert!(m.list().0.iter().all(|t| t.lazy_ref.is_some()));
    }

    #[test]
    fn lazy_task_replace_flag_survives_clearing_lazy_ref() {
        // 模拟懒解析取链成功后 lazy_ref 被清空：replace_lower_quality 标记必须独立保留到入库
        let m = mgr();
        let id = m
            .enqueue_lazy(crate::download::tasks::LazyEnqueueRequest {
                source_id: "kugou".into(),
                track_id: "HASH1".into(),
                title: "歌".into(),
                artist: "手".into(),
                album: String::new(),
                duration_secs: 0,
                cover_url: String::new(),
                preferred: None,
                replace_lower_quality: true,
            })
            .unwrap();
        {
            let mut table = m.tasks.lock().unwrap();
            table.update(&id, |t| {
                t.lazy_ref = None;
                t.song.streams = vec![crate::download::types::AudioStream {
                    url: "https://cdn.example/a.mp3".into(),
                    quality: Quality::High,
                    ext: "mp3".into(),
                    referer: String::new(),
                    ua: String::new(),
                }];
            });
        }
        assert!(m.task_replace_lower_quality(&id), "取链成功后替换标记仍需保留到入库");
    }

    fn mgr_with_persist(dir: &PathBuf) -> Arc<DownloadManager> {
        let m = DownloadManager::new(
            DownloadSettings::default(),
            dir.join("songs"),
            dir.join("lyrics"),
            None,
        );
        m.enable_persistence(dir.join("downloads.json"));
        m
    }

    #[test]
    fn queue_persistence_roundtrip_restores_states_and_respects_user_pause() {
        let dir = std::env::temp_dir().join(format!("aurora_dl_persist_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let json_path = dir.join("downloads.json");
        assert!(!json_path.exists());

        let (id_a, id_b, id_c) = {
            let m1 = mgr_with_persist(&dir);
            let mk = |tid: &str| crate::download::tasks::LazyEnqueueRequest {
                source_id: "netease".into(),
                track_id: tid.into(),
                title: format!("歌{tid}"),
                artist: "歌手".into(),
                album: String::new(),
                duration_secs: 180,
                cover_url: String::new(),
                preferred: None,
                replace_lower_quality: true,
            };
            let a = m1.enqueue_lazy(mk("A")).unwrap();
            let b = m1.enqueue_lazy(mk("B")).unwrap();
            let c = m1.enqueue_lazy(mk("C")).unwrap();
            // B：模拟用户主动点暂停
            assert!(m1.pause(&b));
            // C：模拟下载中断电/崩溃时正在 Downloading（直接改状态落盘模拟未走优雅退出）
            {
                let mut table = m1.tasks.lock().unwrap();
                table.set_state(&c, TaskState::Preprocess);
                table.set_state(&c, TaskState::Downloading);
                table.update(&c, |t| t.progress = 37.5);
            }
            m1.persist_now();
            (a, b, c)
        };
        assert!(json_path.is_file(), "downloads.json 必须已落盘");

        // 新进程启动：enable_persistence 恢复
        let m2 = mgr_with_persist(&dir);
        assert_eq!(m2.list().0.len(), 3);
        let ta = m2.task_of(&id_a);
        let tb = m2.task_of(&id_b);
        let tc = m2.task_of(&id_c);
        assert_eq!(ta.state, TaskState::Queued, "原本排队的恢复后仍排队");
        assert!(ta.lazy_ref.is_some(), "懒解析引用必须持久化恢复");
        assert!(ta.replace_lower_quality, "重下高音质标记跨重启保留");
        assert!(!ta.ingested);
        assert_eq!(tb.state, TaskState::Paused, "用户主动暂停的任务重启后必须保持暂停，绝不擅自拉起");
        assert_eq!(tc.state, TaskState::Queued, "上次下载中被中断的任务重启后自动恢复排队续下");
        assert_eq!(tc.attempt, 0, "新会话重试额度归零");
        assert_eq!(tc.speed, 0.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persistence_corrupt_file_is_backed_up_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("aurora_dl_corrupt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let json_path = dir.join("downloads.json");
        std::fs::write(&json_path, b"{broken json [[[ not valid").unwrap();

        let m = mgr_with_persist(&dir);
        assert_eq!(m.list().0.len(), 0, "损坏文件不应恢复出脏任务");
        assert!(!json_path.exists(), "原损坏文件应已改名移走");
        let bak = dir.join("downloads.json.corrupt");
        assert_eq!(
            std::fs::read(&bak).unwrap(),
            b"{broken json [[[ not valid",
            "损坏原件必须原样保留备份，绝不被默认空数据覆盖"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_and_remove_clean_part_files_but_never_touch_finished_audio() {
        let dir = std::env::temp_dir().join(format!("aurora_dl_cleanpart_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let m = mgr_with_persist(&dir);
        std::fs::create_dir_all(dir.join("songs")).unwrap();
        let songs_dir = m.songs_dir.lock().unwrap().clone();

        // ① 排队态任务取消 → 无存活 worker，直接清理对应 .part
        let mut r1 = dummy_remote();
        r1.song_id = "p1".into();
        let t1 = DownloadTask::new(r1, 3, Quality::High);
        let id1 = t1.id.clone();
        let part1 = crate::download::jobs::part_path(&songs_dir, &t1);
        m.tasks.lock().unwrap().insert(t1);
        m.persist_now();
        std::fs::write(&part1, b"partial").unwrap();
        std::fs::write(part1.with_file_name(format!("{}.url", part1.file_name().unwrap().to_string_lossy())), b"url").unwrap();
        assert!(part1.is_file());
        assert!(m.cancel(&id1));
        assert!(!part1.exists(), "取消无存活 worker 的任务必须清理残留 .part");
        assert!(!part1.with_file_name(format!("{}.url", part1.file_name().unwrap().to_string_lossy())).exists(), ".part.url 标记应一并清理");

        // ② 已完成任务从列表移除 → 绝不删除成品音频文件
        let mut r2 = dummy_remote();
        r2.song_id = "p2".into();
        let mut t2 = DownloadTask::new(r2, 3, Quality::High);
        t2.state = TaskState::Completed;
        let finished_audio = songs_dir.join("已完成成品.flac");
        std::fs::write(&finished_audio, b"REAL_AUDIO_DATA").unwrap();
        t2.audio_path = finished_audio.to_string_lossy().to_string();
        let id2 = t2.id.clone();
        m.tasks.lock().unwrap().insert(t2);
        assert!(m.remove(&id2));
        assert!(finished_audio.is_file(), "从下载列表移除已完成任务绝不能删用户成品音频");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_orphan_parts_protects_active_tasks_and_fresh_files() {
        let dir = std::env::temp_dir().join(format!("aurora_dl_orphan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("songs")).unwrap();
        let m = mgr_with_persist(&dir);
        let songs_dir = m.songs_dir.lock().unwrap().clone();

        // 队列里有一条暂停任务 T_keep，其 .part 即使超过 24h 也属于受保护续传文件
        let mut rk = dummy_remote();
        rk.song_id = "keep-me".into();
        let mut tk = DownloadTask::new(rk, 3, Quality::High);
        tk.state = TaskState::Paused;
        let keep_part = crate::download::jobs::part_path(&songs_dir, &tk);
        m.tasks.lock().unwrap().insert(tk);
        std::fs::write(&keep_part, b"keep-partial").unwrap();

        // 孤儿 A：无任务归属且 mtime 48h 前 → 应删（连同 .url）
        let orphan_old = songs_dir.join("孤儿旧文件.abcdef0123456789.part");
        std::fs::write(&orphan_old, b"old").unwrap();
        std::fs::write(songs_dir.join("孤儿旧文件.abcdef0123456789.part.url"), b"url").unwrap();
        // 孤儿 B：无任务归属但 mtime 刚刚 → 不删（防误删刚生成尚未关联的文件）
        let orphan_fresh = songs_dir.join("刚生成的.1234567890abcdef.part");
        std::fs::write(&orphan_fresh, b"fresh").unwrap();

        let two_days_ago = std::time::SystemTime::now() - Duration::from_secs(48 * 3600);
        for f in [&keep_part, &orphan_old] {
            std::fs::OpenOptions::new()
                .write(true)
                .open(f)
                .unwrap()
                .set_modified(two_days_ago)
                .unwrap();
        }

        m.cleanup_orphan_parts();
        assert!(keep_part.is_file(), "在途暂停任务对应的 .part 即使超过 24h 也受保护不删");
        assert!(!orphan_old.exists(), "超过 24h 无任务归属的孤儿 .part 应被清理");
        assert!(!songs_dir.join("孤儿旧文件.abcdef0123456789.part.url").exists(), ".part.url 一并清理");
        assert!(orphan_fresh.is_file(), "未超过 24h 的新 .part 不清理");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingest_result_persisted_prevents_redundant_startup_reingest() {
        let dir = std::env::temp_dir().join(format!("aurora_dl_ingflag_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let id = {
            let m1 = mgr_with_persist(&dir);
            let t = DownloadTask::new(dummy_remote(), 3, Quality::High);
            let id = t.id.clone();
            m1.tasks.lock().unwrap().insert(t);
            m1.note_ingest_result(&id, true, None, false);
            assert!(m1.task_of(&id).ingested);
            id
        };
        // 重启恢复后 ingested 仍为 true → 启动补入库过滤器 `Completed && !ingested` 不会重复扫它
        let m2 = mgr_with_persist(&dir);
        assert!(m2.task_of(&id).ingested, "已入库标记持久化防止重启重复入库");
        assert!(m2.task_of(&id).ingest_error.is_none());

        m2.note_ingest_result(&id, false, Some("磁盘被占用".into()), false);
        assert!(!m2.task_of(&id).ingested);
        assert_eq!(m2.task_of(&id).ingest_error.as_deref(), Some("磁盘被占用"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_restored_task_covers_all_states() {
        let base = DownloadTask::new(dummy_remote(), 3, Quality::High);
        for st in [
            TaskState::Queued,
            TaskState::Preprocess,
            TaskState::Downloading,
            TaskState::Postprocess,
            TaskState::Retrying,
            TaskState::Paused,
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Skipped,
        ] {
            let mut t = base.clone();
            t.state = st;
            t.attempt = 2;
            t.refresh_count = 4;
            normalize_restored_task(&mut t);
            match st {
                TaskState::Paused => assert_eq!(t.state, TaskState::Paused),
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Skipped => {
                    assert_eq!(t.state, st, "终态 {:?} 必须原样保留", st)
                }
                _ => {
                    assert_eq!(t.state, TaskState::Queued);
                    assert_eq!(t.attempt, 0);
                    assert_eq!(t.refresh_count, 0);
                }
            }
        }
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
