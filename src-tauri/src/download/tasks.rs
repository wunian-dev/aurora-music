//! 下载任务状态机 + 队列。
//!
//! 状态图（只允许这些迁移，非法迁移会被 `set_state` 拒绝并记日志）：
//!
//! ```text
//!        ┌──────────── retry(自动) ────────────┐
//!        v                                     │
//!    Queued ──> Preprocess ──> Downloading ──> Postprocess ──> Completed
//!        │           │              │  │              │
//!        │           │              │  └──> Retrying ┘
//!        │           │              └──> Queued(链接刷新后重新排队)
//!        └───────────┴──────────────┴──> Paused / Cancelled / Failed
//! ```
//!
//! 「队列」只是一个排队列表 + 状态归属；真正的并发由 `DownloadManager`
//! 里的 worker 数控制。这样暂停/取消不需要通知线程，worker 下一拍看到
//! 状态不是 Queued 就跳过。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::download::types::{Quality, RemoteSong};

/// 任务阶段。前端 Progress / Switch / Select 都直接读这个枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskState {
    /// 排队等 worker
    Queued,
    /// 解析音源 / 刷新链接 / 准备目录
    Preprocess,
    /// 传输中
    Downloading,
    /// 写标签、内嵌封面、落歌词
    Postprocess,
    /// 失败待自动重试（退避等待中）
    Retrying,
    Paused,
    Cancelled,
    Failed,
    Completed,
    /// 已存在同路径文件，直接完成（不覆盖）
    Skipped,
}

impl TaskState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Skipped
        )
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            TaskState::Preprocess
                | TaskState::Downloading
                | TaskState::Postprocess
                | TaskState::Retrying
        )
    }

    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Queued => "queued",
            TaskState::Preprocess => "preprocess",
            TaskState::Downloading => "downloading",
            TaskState::Postprocess => "postprocess",
            TaskState::Retrying => "retrying",
            TaskState::Paused => "paused",
            TaskState::Cancelled => "cancelled",
            TaskState::Failed => "failed",
            TaskState::Completed => "completed",
            TaskState::Skipped => "skipped",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TaskState::Queued => "排队中",
            TaskState::Preprocess => "解析中",
            TaskState::Downloading => "下载中",
            TaskState::Postprocess => "写入标签",
            TaskState::Retrying => "等待重试",
            TaskState::Paused => "已暂停",
            TaskState::Cancelled => "已取消",
            TaskState::Failed => "失败",
            TaskState::Completed => "已完成",
            TaskState::Skipped => "已存在",
        }
    }

    /// 合法迁移：`from -> to`
    pub fn can_transition(from: TaskState, to: TaskState) -> bool {
        use TaskState::*;
        match (from, to) {
            // 任何非终态都可以被取消/暂停
            (a, Cancelled) => !a.is_terminal(),
            (a, Paused) => matches!(a, Queued | Preprocess | Downloading | Postprocess | Retrying),
            // 恢复：Paused -> Queued；手动重试：Failed / Cancelled -> Queued
            (Paused, Queued) => true,
            (Failed, Queued) => true,
            (Cancelled, Queued) => true,
            (Queued, Preprocess) => true,
            (Preprocess, Downloading) => true,
            (Preprocess, Completed) => true, // 已有缓存 / 跳过
            (Preprocess, Failed) => true,
            (Downloading, Postprocess) => true,
            (Downloading, Retrying) => true,
            (Downloading, Failed) => true,
            // 链接过期 → 回到 Preprocess 刷新地址
            (Downloading, Preprocess) => true,
            (Retrying, Downloading) => true,
            (Retrying, Failed) => true,
            (Retrying, Queued) => true,
            (Postprocess, Completed) => true,
            (Postprocess, Skipped) => true,
            (Postprocess, Failed) => true,
            _ => false,
        }
    }
}

/// 一次音质尝试的记录，用来解释"为什么最后是 320k"
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityAttempt {
    pub requested: Quality,
    pub result: String,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadTask {
    pub id: String,
    pub song: RemoteSong,
    pub state: TaskState,
    /// 0..100
    pub progress: f64,
    /// 已下载 / 总字节
    pub downloaded: u64,
    pub total: u64,
    /// 字节/秒（滑动平均）
    pub speed: f64,
    /// 第几次重试 / 上限
    pub attempt: u32,
    pub max_attempts: u32,
    /// 请求的音质（用户设置）
    pub requested_quality: Quality,
    /// **最终实际拿到的音质** —— 降级链的答案
    pub actual_quality: Option<Quality>,
    pub quality_trail: Vec<QualityAttempt>,
    pub message: String,
    pub error: Option<String>,
    /// 文件落地后的路径（完成才有）
    pub audio_path: String,
    pub lrc_path: String,
    pub cover_embedded: bool,
    /// 本次是否续传
    pub resumed: bool,
    /// 地址刷新次数（脚本返回的地址连续失效时，超过上限就终止，避免无限空转）
    #[serde(default)]
    pub refresh_count: u32,
    pub created_at: i64,
    pub updated_at: i64,
    /// 文件大小
    pub size: u64,
    /// 懒解析曲目引用（非空 = 入队时未取直链，轮到它时 Worker 先现场解析再下载；解析成功后清空）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lazy_ref: Option<LazyEnqueueRequest>,
    /// 「重下高音质」意图标记（与 lazy_ref 解耦持久保存：懒解析取链成功后 lazy_ref 清空，本字段仍保留到入库完成）
    #[serde(default)]
    pub replace_lower_quality: bool,
    /// 是否已成功写入音乐库（后端自治入库维护；持久化用于重启补入库与防重复入库）
    #[serde(default)]
    pub ingested: bool,
    /// 最近一次自动入库失败原因（None = 未失败或已入库成功）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingest_error: Option<String>,
}

impl DownloadTask {
    pub fn new(song: RemoteSong, max_attempts: u32, requested: Quality) -> Self {
        let now = now_ms();
        Self {
            id: format!("dl-{}", now as u64 ^ next_seq()),
            song,
            state: TaskState::Queued,
            progress: 0.0,
            downloaded: 0,
            total: 0,
            speed: 0.0,
            attempt: 0,
            max_attempts,
            requested_quality: requested,
            actual_quality: None,
            quality_trail: Vec::new(),
            message: "等待开始".into(),
            error: None,
            audio_path: String::new(),
            lrc_path: String::new(),
            cover_embedded: false,
            resumed: false,
            refresh_count: 0,
            created_at: now,
            updated_at: now,
            size: 0,
            lazy_ref: None,
            replace_lower_quality: false,
            ingested: false,
            ingest_error: None,
        }
    }
}

static SEQ: AtomicU64 = AtomicU64::new(1);
fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed) * 0x9E37_79B9
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 懒解析入队载荷：入队时只携带曲目身份与元信息提示，不联网、不预取限时直链；
/// Worker 真正轮到这首歌时才现场 `resolve_track` 取最新直链，避免排队过期与批量入队串行等待。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LazyEnqueueRequest {
    pub source_id: String,
    pub track_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub duration_secs: u64,
    #[serde(default)]
    pub cover_url: String,
    #[serde(default)]
    pub preferred: Option<Quality>,
    /// 是否为「体检 → 重下高音质」任务：完成后入库时用新文件替换低码率旧文件（持久化在任务上，不依赖前端内存）
    #[serde(default)]
    pub replace_lower_quality: bool,
}

/// 每个任务的运行时控制块（不进 serde，前端看不见）
#[derive(Debug)]
pub struct TaskControl {
    /// 用户取消
    pub cancel: AtomicBool,
    /// 用户暂停
    pub pause: AtomicBool,
}

impl Default for TaskControl {
    fn default() -> Self {
        Self {
            cancel: AtomicBool::new(false),
            pause: AtomicBool::new(false),
        }
    }
}

/// 下载器配置。全部可由设置界面改动，改完立即生效（不用重启）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSettings {
    /// 并发任务数
    pub concurrency: usize,
    /// 单任务最大尝试次数（含首次）
    pub max_attempts: u32,
    /// 首选音质
    pub preferred_quality: Quality,
    /// 降级链
    pub fallback_chain: Vec<Quality>,
    /// 是否把封面内嵌进音频文件
    pub embed_cover: bool,
    /// 是否写歌词文件
    pub save_lyrics: bool,
    /// 重试基础退避（毫秒），实际等待 = base * 2^(attempt-1)
    pub retry_base_ms: u64,
    /// 同时下载的字节上限（0 = 不限）
    pub speed_limit_kbps: u32,
    /// 下载保存目录（音频与歌词都落这里）。空串 = 用默认
    /// `<AppData>/cache/songs`。
    ///
    /// 用户换目录只影响**之后**的任务，已经下好的文件不会搬 ——
    /// 搬文件会打断正在播放的文件句柄，也会让库里旧记录指向失效路径。
    #[serde(default)]
    pub save_dir: String,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            concurrency: 3,
            max_attempts: 3,
            preferred_quality: Quality::Lossless,
            fallback_chain: crate::download::types::default_fallback_chain(),
            embed_cover: true,
            save_lyrics: true,
            retry_base_ms: 1200,
            speed_limit_kbps: 0,
            save_dir: String::new(),
        }
    }
}

impl DownloadSettings {
    pub fn sanitized(mut self) -> Self {
        self.concurrency = self.concurrency.clamp(1, 8);
        self.max_attempts = self.max_attempts.clamp(1, 8);
        self.fallback_chain = crate::download::types::normalize_chain(&self.fallback_chain);
        // 首选音质必须出现在链里，否则"请求无损却先试 128k"这种配置没法解释
        if !self.fallback_chain.contains(&self.preferred_quality) {
            self.fallback_chain.insert(0, self.preferred_quality);
            self.fallback_chain = crate::download::types::normalize_chain(&self.fallback_chain);
        }
        self.retry_base_ms = self.retry_base_ms.clamp(200, 30_000);
        self
    }

    /// 从首选音质起算的「有效降级链」：只尝试 rank >= preferred 的档位
    pub fn effective_chain(&self) -> Vec<Quality> {
        let start = self.preferred_quality.rank();
        let mut chain: Vec<Quality> = self
            .fallback_chain
            .iter()
            .copied()
            .filter(|q| q.rank() >= start)
            .collect();
        if chain.is_empty() {
            chain.push(self.preferred_quality);
        }
        crate::download::types::normalize_chain(&chain)
    }
}

// ---------------------------------------------------------------- 队列

/// 任务表。所有读写都经过这里，事件广播也由它统一发。
#[derive(Default)]
pub struct TaskTable {
    tasks: HashMap<String, DownloadTask>,
    /// 插入顺序（前端列表用它排序，避免 HashMap 乱序）
    order: Vec<String>,
    pub controls: HashMap<String, Arc<TaskControl>>,
}

impl TaskTable {
    pub fn insert(&mut self, task: DownloadTask) -> Arc<TaskControl> {
        let id = task.id.clone();
        let ctl = Arc::new(TaskControl::default());
        self.controls.insert(id.clone(), ctl.clone());
        if !self.order.contains(&id) {
            self.order.push(id.clone());
        }
        self.tasks.insert(id, task);
        ctl
    }

    pub fn get(&self, id: &str) -> Option<&DownloadTask> {
        self.tasks.get(id)
    }

    pub fn control(&self, id: &str) -> Option<Arc<TaskControl>> {
        self.controls.get(id).cloned()
    }

    pub fn remove(&mut self, id: &str) -> Option<DownloadTask> {
        self.controls.remove(id);
        self.order.retain(|x| x != id);
        self.tasks.remove(id)
    }

    /// 取下一个可执行任务：Queued 且未被取消（按插入顺序）
    pub fn next_queued(&self) -> Option<String> {
        self.order
            .iter()
            .find(|id| matches!(self.tasks.get(*id).map(|t| t.state), Some(TaskState::Queued)))
            .cloned()
    }

    /// 尝试迁移状态；非法迁移返回 false
    pub fn set_state(&mut self, id: &str, to: TaskState) -> bool {
        let Some(t) = self.tasks.get_mut(id) else {
            return false;
        };
        if t.state == to {
            // 幂等设置同状态不重复累加 attempt，也不打「非法迁移」噪音日志
            return true;
        }
        if !TaskState::can_transition(t.state, to) {
            crate::logger::log(&format!(
                "[dl] 非法状态迁移 {} : {:?} -> {:?}",
                id, t.state, to
            ));
            return false;
        }
        t.state = to;
        t.updated_at = now_ms();
        if to == TaskState::Downloading {
            t.attempt += 1;
        }
        if to.is_terminal() {
            t.speed = 0.0;
        }
        true
    }

    /// 修改任务并 touch 更新时间
    pub fn update(&mut self, id: &str, f: impl FnOnce(&mut DownloadTask)) {
        if let Some(t) = self.tasks.get_mut(id) {
            f(t);
            t.updated_at = now_ms();
        }
    }

    pub fn snapshot(&self) -> Vec<DownloadTask> {
        self.order
            .iter()
            .filter_map(|id| self.tasks.get(id).cloned())
            .collect()
    }

}

// ---------------------------------------------------------------- 统计

/// 给前端顶栏用的汇总
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueStats {
    pub total: usize,
    pub active: usize,
    pub queued: usize,
    pub completed: usize,
    pub failed: usize,
    pub paused: usize,
    pub bytes_done: u64,
}

impl QueueStats {
    pub fn of(tasks: &[DownloadTask]) -> Self {
        let mut s = QueueStats { total: tasks.len(), ..Default::default() };
        for t in tasks {
            match t.state {
                TaskState::Queued => s.queued += 1,
                TaskState::Paused => s.paused += 1,
                TaskState::Failed => s.failed += 1,
                TaskState::Completed | TaskState::Skipped => s.completed += 1,
                st if st.is_active() => s.active += 1,
                _ => {}
            }
            if t.state == TaskState::Completed {
                s.bytes_done += t.size;
            }
        }
        s
    }
}

/// 文件名净化（Windows 保留字符 + 控制字符）
pub fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            out.push('_');
        } else if ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == ' ').to_string();
    // Windows 设备名
    let upper = trimmed.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|r| upper == *r || upper.starts_with(&format!("{r}.")));
    if reserved {
        format!("_{trimmed}")
    } else if trimmed.is_empty() {
        "未命名".into()
    } else {
        trimmed
    }
}

/// 统一命名：`歌名 - 歌手 [平台_id]`
pub fn file_stem(song: &RemoteSong) -> String {
    let title = sanitize_filename(&song.name);
    let artist = sanitize_filename(&song.artist);
    let base = match (title.is_empty(), artist.is_empty()) {
        (false, false) => format!("{title} - {artist}"),
        (false, true) => title,
        _ => format!("{}_{}", song.platform, song.song_id),
    };
    // 文件名尾巴用来做「重复导入不重复下载」的判定依据
    sanitize_filename(&base)
}

pub fn lrc_target(dir: &std::path::Path, song: &RemoteSong) -> PathBuf {
    dir.join(format!("{}.lrc", file_stem(song)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_song() -> RemoteSong {
        RemoteSong {
            platform: "netease".into(),
            platform_name: "网易云音乐".into(),
            song_id: "186016".into(),
            name: "晴天".into(),
            artist: "周杰伦".into(),
            album: "叶惠美".into(),
            duration: 269000,
            streams: vec![],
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
    fn legal_transitions_only() {
        use TaskState::*;
        assert!(TaskState::can_transition(Queued, Preprocess));
        assert!(TaskState::can_transition(Downloading, Retrying));
        assert!(TaskState::can_transition(Downloading, Preprocess));
        assert!(!TaskState::can_transition(Completed, Downloading));
        assert!(TaskState::can_transition(Cancelled, Queued));
        assert!(TaskState::can_transition(Paused, Queued));
        assert!(TaskState::can_transition(Failed, Queued));
        assert!(TaskState::can_transition(Downloading, Cancelled));
    }

    #[test]
    fn table_lifecycle() {
        let mut t = TaskTable::default();
        let task = DownloadTask::new(dummy_song(), 3, Quality::Lossless);
        let id = task.id.clone();
        let ctl = t.insert(task);
        assert_eq!(t.next_queued().as_deref(), Some(id.as_str()));
        assert!(t.set_state(&id, TaskState::Preprocess));
        assert!(t.set_state(&id, TaskState::Downloading));
        assert_eq!(t.get(&id).unwrap().attempt, 1);
        assert!(t.set_state(&id, TaskState::Postprocess));
        assert!(t.set_state(&id, TaskState::Completed));
        assert!(t.next_queued().is_none());
        assert!(!ctl.cancel.load(Ordering::SeqCst));
        let stats = QueueStats::of(&t.snapshot());
        assert_eq!(stats.completed, 1);
    }

    #[test]
    fn illegal_transition_keeps_state() {
        let mut t = TaskTable::default();
        let task = DownloadTask::new(dummy_song(), 3, Quality::High);
        let id = task.id.clone();
        t.insert(task);
        assert!(!t.set_state(&id, TaskState::Postprocess));
        assert_eq!(t.get(&id).unwrap().state, TaskState::Queued);
    }

    #[test]
    fn settings_effective_chain_starts_at_preferred() {
        let s = DownloadSettings {
            preferred_quality: Quality::High,
            ..Default::default()
        }
        .sanitized();
        let chain = s.effective_chain();
        assert_eq!(chain.first().copied(), Some(Quality::High));
        // 不能出现比首选更好的档位
        assert!(chain.iter().all(|q| q.rank() >= Quality::High.rank()));
    }

    #[test]
    fn settings_inserts_missing_preferred() {
        let s = DownloadSettings {
            preferred_quality: Quality::Master,
            fallback_chain: vec![Quality::Standard],
            ..Default::default()
        }
        .sanitized();
        assert!(s.fallback_chain.contains(&Quality::Master));
    }

    #[test]
    fn filename_sanitize() {
        assert_eq!(sanitize_filename("a/b:c*d?"), "a_b_c_d_");
        assert_eq!(sanitize_filename("  hello   world  "), "hello world");
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("   "), "未命名");
    }

    #[test]
    fn file_stem_shape() {
        let s = dummy_song();
        assert_eq!(file_stem(&s), "晴天 - 周杰伦");
    }
}
