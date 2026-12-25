//! 音源适配层。
//!
//! `MusicSourceAdapter` 是唯一需要新增平台时实现的接口：**只负责回答问题，
//! 不负责传输、不负责落盘**。具体平台的逆向细节（签名、Cookie、接口路径）
//! 全部封装在各自文件里，下载核心不需要知道任何平台名。
//!
//! 新增一个平台 = 新建一个实现 + 在 `registry()` 里注册一行。

pub mod kugou;
pub mod kuwo;
pub mod migu;
pub mod netease;
pub mod qqmusic;

use crate::download::http::NetError;
use crate::download::types::{
    AudioStream, PlatformCapability, Quality, RemoteSong, SearchResult,
};

/// 搜索的额外约束。单独成结构而不是堆参数，后续加字段不破坏签名。
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// 每个源最多返回多少条
    pub limit: usize,
    /// 用户音质偏好（用来算 `effective_quality` / `downgraded`）
    pub preferred: Quality,
    /// 音质降级链（第一条命中可用列表的即为实际音质）
    pub chain: Vec<Quality>,
    /// 探测音质的条数上限：设 0 = 完全探测（慢，易被限流）
    pub probe_top: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 20,
            preferred: Quality::Lossless,
            chain: crate::download::types::default_fallback_chain(),
            probe_top: 5,
        }
    }
}

/// 解析入参：原始文本（分享文案/链接/ID）或已解析结果
#[derive(Debug, Clone)]
pub enum ResolveInput<'a> {
    /// 用户粘贴的原始文本
    Raw(&'a str),
    /// 已知曲目，仅需按新音质/新时效刷新流地址
    Refresh {
        song: &'a RemoteSong,
        /// 本次刷新希望拿到的音质（adapter 可据此决定试哪档）
        #[allow(dead_code)]
        quality: Quality,
    },
}

/// 音源适配器
pub trait MusicSourceAdapter: Send + Sync {
    /// 平台唯一键（`netease` / `kugou` / `qqmusic`…）
    fn key(&self) -> &'static str;

    /// 能力声明，前端据此渲染平台列表
    fn capability(&self) -> PlatformCapability;

    /// 这条文本是否归我处理。短链域名、ID 形态都在这里判断。
    fn matches(&self, text: &str) -> bool;

    /// 解析出曲目信息 + 按降级链排好的候选流。
    ///
    /// `chain` 是用户配置的降级链；实现应当**按链的顺序尝试**，
    /// 拿到第一个可用的就停，并把后面几档一并带回去（作为重试时的备选）。
    fn resolve(&self, client: &reqwest::blocking::Client, input: ResolveInput<'_>, chain: &[Quality])
        -> Result<RemoteSong, NetError>;

    /// 只刷新流地址（下载中链接过期时调用，避免整条链接重解析）
    fn refresh_streams(
        &self,
        client: &reqwest::blocking::Client,
        song: &RemoteSong,
        chain: &[Quality],
    ) -> Result<Vec<AudioStream>, NetError> {
        // 默认实现：走完整解析，取回候选流
        let remote = self.resolve(
            client,
            ResolveInput::Refresh { song, quality: chain.first().copied().unwrap_or(Quality::High) },
            chain,
        )?;
        Ok(remote.streams)
    }

    /// 注入登录凭据（未登录传 None）。
    ///
    /// 默认空实现：不需要登录的平台忽略即可。需要登录的实现把凭据存进
    /// `Mutex` 里，请求时拼 `Cookie` 头。
    ///
    /// **不返回错误**：凭据失效应该表现为「拿不到 VIP 内容」，
    /// 而不是让整条下载链路失败。
    fn set_credential(&self, _cred: Option<&crate::download::credential::PlatformCredential>) {}

    /// 关键词搜索：**只列候选，不下载**。
    ///
    /// 返回值里的 `available_qualities` 必须是实际探测/接口给出的，
    /// 不能硬编码 —— 前端要靠它告诉用户「点了会降级到什么」。
    /// 默认实现返回空列表：未实现搜索的平台在聚合层里显示为「不支持搜索」，
    /// 而不是编译报错或整片失败。
    fn search(
        &self,
        _client: &reqwest::blocking::Client,
        _query: &str,
        _opts: &SearchOptions,
    ) -> Result<Vec<SearchResult>, NetError> {
        Ok(Vec::new())
    }

    /// 按 `track_id` 取完整曲目（搜索结果 → 下载入口的衔接点）。
    /// 默认实现走 `resolve`（各平台把自己的 ID 拼成"链接"形态）。
    fn resolve_track(
        &self,
        client: &reqwest::blocking::Client,
        track_id: &str,
        chain: &[Quality],
    ) -> Result<RemoteSong, NetError> {
        self.resolve(client, ResolveInput::Raw(track_id), chain)
    }
}

/// 全部已注册的音源。顺序即 UI 里的展示顺序。
/// 全部已注册的音源。
///
/// `creds` 是本次调用要注入的登录凭据；不传则全部按未登录处理。
/// 之所以用参数而不是全局单例：凭据是「随调用走的上下文」，
/// 让 adapter 保持无状态更好测，也避免并发调用互相污染。
pub fn registry_with(creds: &[crate::download::credential::PlatformCredential]) -> Vec<Box<dyn MusicSourceAdapter>> {
    let list: Vec<Box<dyn MusicSourceAdapter>> = vec![
        Box::new(netease::NeteaseAdapter::new()),
        Box::new(kugou::KugouAdapter::new()),
        Box::new(qqmusic::QqMusicAdapter::default()),
        // 2026-12-16：酷我 / 咪咕 只开放搜索入口，取链交给自定义音源脚本
        Box::new(kuwo::KuwoAdapter::new()),
        Box::new(migu::MiguAdapter::new()),
    ];
    for adapter in list.iter() {
        let key = adapter.key();
        let cred = creds.iter().find(|c| c.platform == key);
        adapter.set_credential(cred);
    }
    list
}

pub fn registry() -> Vec<Box<dyn MusicSourceAdapter>> {
    registry_with(&[])
}

pub fn find_with(
    key: &str,
    creds: &[crate::download::credential::PlatformCredential],
) -> Option<Box<dyn MusicSourceAdapter>> {
    registry_with(creds).into_iter().find(|a| a.key() == key)
}

pub fn detect_with(
    text: &str,
    creds: &[crate::download::credential::PlatformCredential],
) -> Option<Box<dyn MusicSourceAdapter>> {
    registry_with(creds).into_iter().find(|a| a.matches(text))
}

pub fn capabilities() -> Vec<PlatformCapability> {
    registry().iter().map(|a| a.capability()).collect()
}

// ---------------------------------------------------------------- 共用小工具

/// 从一段分享文案里抠出第一个 http(s) 链接
pub fn extract_url(text: &str) -> Option<String> {
    let re = regex::Regex::new(r#"https?://[^\s，。、；）)"'\"<>]+"#).ok()?;
    re.find(text).map(|m| {
        m.as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '?'])
            .to_string()
    })
}

/// 纯数字 ID
pub fn digits(s: &str) -> Option<&str> {
    let t = s.trim();
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        Some(t)
    } else {
        None
    }
}

/// `\uXXXX` 转义还原（分享页 HTML 里很常见）
pub fn decode_unicode(s: &str) -> String {
    if !s.contains("\\u") {
        return s.replace("\\/", "/");
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'u') {
            chars.next();
            let hex: String = chars.by_ref().take(4).collect();
            if let Ok(code) = u32::from_str_radix(&hex, 16) {
                if let Some(ch) = char::from_u32(code) {
                    out.push(ch);
                    continue;
                }
            }
            out.push_str("\\u");
            out.push_str(&hex);
        } else if c == '\\' && chars.peek() == Some(&'/') {
            chars.next();
            out.push('/');
        } else {
            out.push(c);
        }
    }
    out
}

pub fn platform_key_name(key: &str) -> String {
    match key {
        "netease" => "网易云音乐",
        "kugou" => "酷狗音乐",
        "qqmusic" => "QQ音乐",
        "kuwo" => "酷我音乐",
        "migu" => "咪咕音乐",
        "qishui" => "汽水音乐",
        other => other,
    }
    .to_string()
}

