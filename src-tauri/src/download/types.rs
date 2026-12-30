//! 下载模块的共享数据模型。
//!
//! 设计原则：**这里只放数据，不放流程**。流程分别住在
//! `tasks`（状态机）、`http`（传输）、`jobs`（单任务执行）、`adapters`（音源）。
//! 这样前端契约就只依赖这一个文件，改内部实现不会波及 IPC。

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- 音质

/// 音质档位。`rank` 越小音质越好，fallback chain 就是按 `rank` 递减尝试。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    /// 超清母带 / Hi-Res（> 48kHz 或 24bit）
    Master,
    /// 无损（FLAC）
    Lossless,
    /// 高品质（320k）
    High,
    /// 标准（128k）
    Standard,
    /// 低码率兜底（64k 等）
    Low,
}

impl Quality {
    pub fn rank(self) -> u8 {
        match self {
            Quality::Master => 0,
            Quality::Lossless => 1,
            Quality::High => 2,
            Quality::Standard => 3,
            Quality::Low => 4,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Master => "master",
            Quality::Lossless => "lossless",
            Quality::High => "high",
            Quality::Standard => "standard",
            Quality::Low => "low",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Quality::Master => "超清母带",
            Quality::Lossless => "无损",
            Quality::High => "高品质 320k",
            Quality::Standard => "标准 128k",
            Quality::Low => "低码率",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "master" | "hires" => Some(Quality::Master),
            "lossless" | "flac" => Some(Quality::Lossless),
            "high" | "320" => Some(Quality::High),
            "standard" | "128" => Some(Quality::Standard),
            "low" | "64" => Some(Quality::Low),
            _ => None,
        }
    }

    pub fn is_lossless(self) -> bool {
        matches!(self, Quality::Master | Quality::Lossless)
    }
}

/// 默认降级链：只有「用户明确要无损」时才值得多花几次握手。
/// 每档都试一遍等于把一次点播拆成 5 次请求，所以默认链只留 3 档。
pub fn default_fallback_chain() -> Vec<Quality> {
    vec![Quality::Lossless, Quality::High, Quality::Standard]
}

/// 把用户配置的链整理成「严格递减、去重」的形式。
/// 配置里写乱顺序（例如 standard, lossless）不会被静默接受，
/// 而是按 `rank` 重排——音质降级只能往下走，往上试等于重头再来。
pub fn normalize_chain(chain: &[Quality]) -> Vec<Quality> {
    let mut out = chain.to_vec();
    out.sort_by_key(|q| q.rank());
    out.dedup();
    if out.is_empty() {
        default_fallback_chain()
    } else {
        out
    }
}

// ---------------------------------------------------------------- 音源

/// 平台能力声明。前端据此决定是否把链接交给这个 adapter，
/// 而不是在前端写死「QQ 只能导歌词」这种分支。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformCapability {
    pub key: String,
    pub name: String,
    /// 能拿到音频直链
    pub audio: bool,
    /// 能拿到歌词
    pub lyrics: bool,
    /// 需要登录 Cookie（UI 上要提示）
    pub needs_login: bool,
    pub note: String,
}

/// 一个可下载的候选流。adapter 只负责「给出地址」，不负责传。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStream {
    pub url: String,
    /// 这个地址名义上的音质（实际可能被服务端降级，下载完要校验）
    pub quality: Quality,
    /// 扩展名提示（ts / mp3 / flac / m4a），落盘时用来定后缀
    pub ext: String,
    #[serde(default)]
    pub referer: String,
    /// 自定义音源脚本返回的地址可能要求特定 UA（默认空 = 用全局 UA_PC）
    #[serde(default)]
    pub ua: String,
}

/// 解析后的远程曲目：adapter 的产物，也是任务创建时前端传来的载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSong {
    pub platform: String,
    pub platform_name: String,
    pub song_id: String,
    pub name: String,
    pub artist: String,
    pub album: String,
    /// 毫秒，0 = 未知
    pub duration: u64,
    /// 按音质降级链排好序的候选流（可能为空 = 拿不到音频）
    #[serde(default)]
    pub streams: Vec<AudioStream>,
    #[serde(default)]
    pub lyric_text: String,
    #[serde(default)]
    pub cover_url: String,
    pub downloadable: bool,
    #[serde(default)]
    pub note: String,
    /// 解析时请求的音质
    #[serde(default)]
    pub requested_quality: Option<Quality>,
    /// 本次解析实际可以拿到的最高音质
    #[serde(default)]
    pub available_quality: Option<Quality>,
    /// 凭据/时效信息：链接过期后据此刷新，不必重解析整个链接
    #[serde(default)]
    pub source_ref: String,
}

// ---------------------------------------------------------------- 音轨元数据

/// 内嵌封面。**前端只认 data: URL**，二进制不出后端。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverArt {
    /// 如 `image/jpeg`
    pub mime: String,
    /// 不含 `data:` 前缀的裸 base64
    pub data_base64: String,
}

/// `get_track_meta` 的返回值。字段全部可选，缺就是 `None`，
/// 前端用 AvatarFallback 兜底，不允许留白。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackMeta {
    /// 由容器探测出的格式名，如 `Mp3` / `Flac`
    pub format: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub year: Option<u32>,
    pub track_no: Option<u32>,
    /// 毫秒
    pub duration_ms: Option<u64>,
    /// kbps
    pub bitrate: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bits_per_sample: Option<u8>,
    pub channels: Option<u8>,
    pub cover: Option<CoverArt>,
}


// ---------------------------------------------------------------- 搜索

/// 一条搜索结果（跨平台统一结构，前端不需要知道各平台原始 JSON）。
///
/// 搜索**只列候选，不下载**：要下载时把 `source_id + track_id` 交回
/// `resolve_track` → `download_enqueue`，复用已有的下载任务入口。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    /// 平台标识，与 `MusicSourceAdapter::key()` 一致
    pub source_id: String,
    pub source_name: String,
    /// 平台内 ID（网易 → 数字 id，酷狗 → hash，QQ → songmid）
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// 秒，0 = 未知
    pub duration_secs: u32,
    #[serde(default)]
    pub cover_url: String,
    /// **实际探测**到的可用音质（从好到差），空 = 拿不到音频（只能导歌词）
    pub available_qualities: Vec<Quality>,
    /// 音质信息是探测得出还是按接口线索推断（前端据此标注「推断」）
    pub qualities_probed: bool,
    /// 用户请求的音质
    pub requested_quality: Quality,
    /// 按降级链实际会拿到的音质（无可用音质时为 None）
    pub effective_quality: Option<Quality>,
    /// 是否发生了降级（requested != effective）
    pub downgraded: bool,
    /// 不可下载或需要注意时的具体原因（后端按实测结果给出，如未登录/VIP权益受限/脚本未声明该平台；
    /// 前端优先展示它，不再笼统把 QQ 标成「需登录」、把酷我/咪咕标成「未启用脚本」）。空串 = 无补充说明。
    #[serde(default)]
    pub note: String,
}

impl SearchResult {
    pub fn new(source_id: &str, source_name: &str, track_id: &str) -> Self {
        Self {
            source_id: source_id.to_string(),
            source_name: source_name.to_string(),
            track_id: track_id.to_string(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_secs: 0,
            cover_url: String::new(),
            available_qualities: Vec::new(),
            qualities_probed: false,
            requested_quality: Quality::Lossless,
            effective_quality: None,
            downgraded: false,
            note: String::new(),
        }
    }

    /// 按降级链算「实际会拿到的音质」，并标记是否降级。
    ///
    /// 语义要说清楚（前端文案直接拿这个判断）：
    /// - `available_qualities` 为空 → 拿不到音频，`effective_quality = None`
    /// - 链里第一个出现在可用列表的档位 = `effective_quality`
    /// - `downgraded` = 请求档位不在可用列表里（即必须接受更差的档）
    pub fn apply_chain(&mut self, chain: &[Quality]) {
        self.effective_quality = chain
            .iter()
            .copied()
            .find(|q| self.available_qualities.contains(q));
        self.downgraded = self.effective_quality.is_some() && !self.has_requested();
    }

    /// 是否命中用户请求的音质
    pub fn has_requested(&self) -> bool {
        self.available_qualities.contains(&self.requested_quality)
    }
}

/// 单个音源本次搜索的状态。**失败也走这里，不抛异常。**
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceState {
    Ok,
    /// 没有结果（接口正常但空）
    Empty,
    /// 超时被中断
    Timeout,
    /// 接口错误 / 解析失败
    Error,
}

impl SourceState {
    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            SourceState::Ok => "ok",
            SourceState::Empty => "empty",
            SourceState::Timeout => "timeout",
            SourceState::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatus {
    pub source_id: String,
    pub source_name: String,
    pub state: SourceState,
    pub message: String,
    pub count: usize,
    pub elapsed_ms: u64,
}

/// 聚合搜索的整体返回。`sources` 永远包含**每一个**已注册源，
/// 失败的也在里面 —— 前端据此显示「某源不可用」而不是整片空白。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub query: String,
    pub results: Vec<SearchResult>,
    pub sources: Vec<SourceStatus>,
    pub elapsed_ms: u64,
}

impl SearchResponse {
    /// 是否有源失败/超时（前端据此显示「部分音源不可用」）
    #[allow(dead_code)]
    pub fn partial(&self) -> bool {
        self.sources
            .iter()
            .any(|s| matches!(s.state, SourceState::Timeout | SourceState::Error))
    }
}
