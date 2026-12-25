//! 网络下载核心模块。
//!
//! 领域拆分（对标 hotdownloader-core 的组织方式，但按本项目重写）：
//!
//! | 文件 | 职责 |
//! |---|---|
//! | `types`    | 共享数据模型（音质、候选流、封面、元数据） |
//! | `http`     | 传输层：UA/Referer、Range 续传、错误分类 |
//! | `adapters` | 音源适配层：`MusicSourceAdapter` 及各平台实现 |
//! | `tasks`    | 任务模型 + 状态机 + 队列表 + 配置 |
//! | `jobs`     | 单个任务的执行流程（含音质降级、后处理） |
//! | `manager`  | 并发 worker、重试调度、事件回推 |
//! | `tagging`  | lofty 标签 / 封面读写 |
//! | `probe`    | 传输前探测：5 级扩展名推断 + 错误页识别 |
//! | `quality`  | 落盘后判定：真假无损（码率 / STREAMINFO） |
//!
//! **与播放管线完全解耦**：这里不 import `crate::audio`，也不碰 cpal / 解码线程。
//! 播放器要的元数据由 `tagging` 独立提供。

pub mod adapters;
pub mod credential;
pub mod eapi;
pub mod enrich;
pub mod http;
pub mod jobs;
pub mod manager;
pub mod probe;
pub mod quality;
pub mod rules;
pub mod rulesync;
pub mod search;
pub mod tagging;
pub mod tasks;
pub mod types;
pub mod updatecache;
pub mod updatecheck;

pub use manager::DownloadManager;
pub use credential::{
    CredentialStatus, CredentialStore, PlatformCredential,
};
pub use tasks::{DownloadSettings, DownloadTask, QueueStats};
pub use types::{
    CoverArt, PlatformCapability, Quality, RemoteSong, SearchResponse, TrackMeta,
};

use crate::download::adapters::{MusicSourceAdapter, ResolveInput};


/// 解析一条分享链接（或直接给曲目刷新地址）。
///
/// `preferred` 是用户偏好音质；内部会把它整理成降级链再交给 adapter。
/// 带登录凭据的解析。登录后 `available_quality` 能拿到更高的档位。
pub fn resolve_with(
    text: &str,
    preferred: Quality,
    creds: &[crate::download::credential::PlatformCredential],
) -> Result<RemoteSong, String> {
    let client = http::client().map_err(|e| e.message())?;
    let chain = types::normalize_chain(&[preferred]);
    let Some(adapter) = adapters::detect_with(text, creds) else {
        return Err(
            "暂不支持这个平台，目前支持：网易云音乐、酷狗音乐、QQ 音乐".into(),
        );
    };
    adapter
        .resolve(&client, ResolveInput::Raw(text), &chain)
        .map_err(|e| e.message())
}

/// 平台能力列表（前端设置页渲染用）
pub fn capabilities() -> Vec<PlatformCapability> {
    adapters::capabilities()
}

/// 按音质刷新某首已解析曲目的地址（链接过期时用）
#[allow(dead_code)]
pub fn refresh(platform: &str, song: &RemoteSong, preferred: Quality) -> Result<Vec<types::AudioStream>, String> {
    let chain = types::normalize_chain(&[preferred]);
    let streams = jobs::refresh_streams(platform, song, &chain, &[]);
    if streams.is_empty() {
        Err("刷新音频地址失败".into())
    } else {
        Ok(streams)
    }
}

/// 按 `source_id + track_id` 取完整曲目（搜索 → 下载的衔接点）。
///
/// 走 adapter 的 `resolve_track`，**不新开下载入口** —— 拿到的
/// `RemoteSong` 直接交给 `download_enqueue`。
/// 前端可带的曲目元信息（搜索结果里已有），供「没有内置取链」的平台（酷我/咪咕）走脚本时使用。
#[derive(Debug, Clone, Default)]
pub struct TrackHint {
    pub name: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_secs: Option<u64>,
    pub cover_url: Option<String>,
}

/// 带提示的版本：`hint` 里的名字优先（结果来自搜索，准确且不用再请求一次详情）。
pub fn resolve_track_with_hint(
    source_id: &str,
    track_id: &str,
    preferred: Quality,
    creds: &[crate::download::credential::PlatformCredential],
    hint: &TrackHint,
) -> Result<RemoteSong, String> {
    let chain = types::normalize_chain(&[preferred]);

    // 🔴 自定义音源优先（2026-12-16）：启用了音源脚本时，先让脚本取链。
    //    拿到可用地址就返回（不依赖内置源）；脚本失败/未声明该平台 → 降级内置 adapter。
    //    没启用 / 运行时未就绪 → 完全不碰，行为与之前一致。
    let mut script_err: Option<String> = None;
    if crate::sources::active_id().is_some() {
        // hint 里名字/歌手/专辑都给了（来自搜索结果）就不必再请求一次内置详情
        let hint_complete = hint.name.as_deref().map(|s| !s.is_empty()).unwrap_or(false);
        let mut meta = if hint_complete {
            (String::new(), String::new(), String::new(), 0, String::new())
        } else {
            sources_meta(source_id, track_id, creds)
        };
        // 搜索带来的元信息优先（酷我/咪咕没有内置详情接口，sources_meta 会拿空）
        if let Some(n) = hint.name.clone() {
            if !n.is_empty() {
                meta.0 = n;
            }
        }
        if let Some(a) = hint.artist.clone() {
            if !a.is_empty() {
                meta.1 = a;
            }
        }
        if let Some(a) = hint.album.clone() {
            if !a.is_empty() {
                meta.2 = a;
            }
        }
        if let Some(secs) = hint.duration_secs {
            if secs > 0 {
                meta.3 = secs.saturating_mul(1000);
            }
        }
        if let Some(c) = hint.cover_url.clone() {
            if !c.is_empty() {
                meta.4 = c;
            }
        }
        match crate::sources::try_resolve(
            source_id,
            track_id,
            &meta.0,
            &meta.1,
            &meta.2,
            preferred,
        ) {
            Some(Ok(streams)) if !streams.is_empty() => {
                return Ok(types::RemoteSong {
                    platform: source_id.to_string(),
                    platform_name: adapters::platform_key_name(source_id),
                    song_id: track_id.to_string(),
                    name: meta.0,
                    artist: meta.1,
                    album: meta.2,
                    duration: meta.3,
                    streams,
                    lyric_text: String::new(),
                    cover_url: meta.4,
                    downloadable: true,
                    note: String::new(),
                    requested_quality: Some(preferred),
                    available_quality: None,
                    source_ref: String::new(),
                });
            }
            Some(Err(e)) => {
                crate::logger::log(&format!("[sources] 脚本取链失败，降级内置源: {e}"));
                script_err = Some(e);
            }
            _ => {}
        }
    }

    let client = http::client().map_err(|e| e.message())?;
    let Some(adapter) = adapters::find_with(source_id, creds) else {
        return Err(format!("未知音源: {source_id}"));
    };
    adapter.resolve_track(&client, track_id, &chain).map_err(|e| {
        // 自定义音源启用时，脚本失败的原因才是用户真正关心的；
        // 没有内置取链的平台（酷我/咪咕）把脚本错误挂上，避免只显示「未内置取链」。
        let base = e.message();
        match script_err {
            Some(se) if crate::sources::active_id().is_some() => {
                format!("{base}（自定义音源脚本也失败：{se}）")
            }
            _ => base,
        }
    })
}

/// 取内置 adapter 的曲目元信息（name/artist/album/duration/cover），给脚本的 musicInfo 用。
/// 失败时退回最简形态（id 当名字）；不因元信息失败阻断脚本取链。
fn sources_meta(
    source_id: &str,
    track_id: &str,
    creds: &[crate::download::credential::PlatformCredential],
) -> (String, String, String, u64, String) {
    if let (Ok(client), Some(adapter)) = (http::client(), adapters::find_with(source_id, creds)) {
        let chain = types::normalize_chain(&[Quality::Standard]);
        if let Ok(song) = adapter.resolve_track(&client, track_id, &chain) {
            return (song.name, song.artist, song.album, song.duration, song.cover_url);
        }
    }
    (String::new(), String::new(), String::new(), 0, String::new())
}

/// 供测试 / 命令层做分发
#[allow(dead_code)]
pub fn adapter_for(text: &str) -> Option<Box<dyn MusicSourceAdapter>> {
    adapters::detect_with(text, &[])
}

pub use tagging::{fetch_remote_cover, read_cover, read_track_meta};
