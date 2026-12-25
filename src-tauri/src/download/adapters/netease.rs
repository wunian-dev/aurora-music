//! 网易云音乐适配器。
//!
//! 平台事实（2026-12 实测）：
//! - `music.163.com/song/media/outer/url?id=ID.mp3` 302 到 CDN 直链；
//!   **会被限流的曲目 302 到 /404**，此时 Content-Type 是 text/html，必须按
//!   「拿不到音频」处理，不能把 404 页面当 mp3 存下来。
//! - `api/song/enhance/player/url` 能给出 `br / size / type`，据此判定实际音质。
//! - outer 接口只给 128k 一档，所以这里的降级链对网易云来说是
//!   「lossless/high 通过 API 争取，失败则落到 standard」。

use crate::download::adapters::{decode_unicode, digits, extract_url, platform_key_name};
use crate::download::http::{self, NetError};
use crate::download::rules;
use crate::download::types::{
    default_fallback_chain, AudioStream, PlatformCapability, Quality, RemoteSong,
};
use crate::download::adapters::{MusicSourceAdapter, ResolveInput, SearchOptions};
use crate::download::types::SearchResult;
use regex::Regex;
use serde_json::Value;

/// Referer 从规则读（默认 = 原硬编码值）。每次读 RwLock，改规则立即生效。
fn referer() -> String {
    rules::with_rules(|r| rules::string_field(r, "netease", "referer"))
}

/// 从 `player/url` 响应里取 `(url, size, type, br)`。
///
/// eapi 和明文 GET 返回的 JSON 形状完全一致（都是 `data[0]`），
/// 所以两条路径共用这一个解析器 —— 避免改一处忘另一处。
fn parse_player_item(v: &Value) -> Option<(String, u64, String, u32)> {
    let item = v.get("data")?.get(0)?;
    let u = item.get("url")?.as_str()?.to_string();
    if u.is_empty() {
        return None;
    }
    let br = item.get("br").and_then(|x| x.as_u64()).unwrap_or(0);
    let ty = item
        .get("type")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let size = item.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
    Some((u, size, ty, br as u32))
}

/// 从批量响应里取 `(id, br, type)`，跳过 url 为空的条目。
///
/// 只列有地址的 —— 「无地址」就是拿不到，不该占一个音质档位。
fn collect_batch_items(v: &Value) -> Vec<(u64, u32, String)> {
    v.get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(|x| x.as_u64())?;
                    let url = item.get("url").and_then(|x| x.as_str()).unwrap_or("");
                    if url.is_empty() {
                        return None;
                    }
                    let br = item.get("br").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let ty = item
                        .get("type")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    Some((id, br, ty))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub struct NeteaseAdapter {
    /// 登录 Cookie（`MUSIC_U=...`）。空 = 未登录。
    cookie: std::sync::Mutex<Option<String>>,
}

impl NeteaseAdapter {
    pub fn new() -> Self {
        Self {
            cookie: std::sync::Mutex::new(None),
        }
    }

    fn cookie(&self) -> Option<String> {
        self.cookie
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 带登录态的请求头（未登录只带 os=pc）
    fn auth_headers(&self) -> Vec<(&'static str, String)> {
        match self.cookie() {
            Some(c) => vec![("Cookie", c)],
            None => vec![("Cookie", "os=pc".to_string())],
        }
    }
}

impl Default for NeteaseAdapter {
    fn default() -> Self {
        Self::new()
    }
}

type BatchIdsResult = (Vec<(u64, u32, String)>, Vec<(u64, u32, String)>);

impl NeteaseAdapter {
    fn detail(&self, cl: &reqwest::blocking::Client, id: &str) -> Option<Value> {
        let url = rules::with_rules(|r| {
            rules::fill(&rules::endpoint(r, "netease", "detail"), &[("id", id)])
        });
        let v = http::fetch_json(cl, &url, &referer()).ok()?;
        v.get("songs").and_then(|s| s.get(0)).cloned()
    }

    /// 批量探测的内部实现：返回 `(eapi 结果, 明文结果)`。
    ///
    /// 两个都跑会让请求翻倍，所以**只有 eapi 返回空时才需要明文结果** ——
    /// 由调用方决定用哪个。这里两个都算出来是为了让调用点保持简洁
    /// （闭包里不能有 `?`），代价只是一次多余的空数组。
    fn probe_batch(
        &self,
        cl: &reqwest::blocking::Client,
        ids_csv: &str,
        level: &str,
    ) -> BatchIdsResult {
        let eapi = self.probe_batch_eapi(cl, ids_csv, level).unwrap_or_default();
        if !eapi.is_empty() {
            return (eapi, Vec::new());
        }
        let plain = self.probe_batch_plain(cl, ids_csv, level);
        (Vec::new(), plain)
    }

    fn probe_batch_eapi(
        &self,
        cl: &reqwest::blocking::Client,
        ids_csv: &str,
        level: &str,
    ) -> Option<Vec<(u64, u32, String)>> {
        use crate::download::eapi;
        let endpoint = rules::with_rules(|r| rules::endpoint(r, "netease", "streamEapi"));
        if endpoint.is_empty() {
            return None;
        }
        let encode_type = if level == "dolby" { "mp4" } else { "flac" };
        let payload = serde_json::json!({
            "ids": format!("[{ids_csv}]"),
            "level": level,
            "encodeType": encode_type,
            "header": "{\"os\":\"pc\",\"appver\":\"\",\"osver\":\"\",\"deviceId\":\"pyncm!\",\"requestId\":\"0\"}",
        });
        let params = eapi::encrypt_params(&endpoint, &payload).ok()?;
        let mut req = cl
            .post(&endpoint)
            .header("Referer", referer())
            .header("Content-Type", "application/x-www-form-urlencoded")
            .form(&[("params", params)]);
        for (k, v) in self.auth_headers() {
            req = req.header(k, v);
        }
        let v: Value = req.send().ok()?.json().ok()?;
        if v.get("code").and_then(|x| x.as_i64()).unwrap_or(-1) != 200 {
            return None;
        }
        Some(collect_batch_items(&v))
    }

    fn probe_batch_plain(
        &self,
        cl: &reqwest::blocking::Client,
        ids_csv: &str,
        level: &str,
    ) -> Vec<(u64, u32, String)> {
        let url = rules::with_rules(|r| {
            let tpl = rules::endpoint(r, "netease", "streamBatch");
            rules::fill(&tpl, &[("ids", ids_csv), ("level", level)])
        });
        let mut req = cl.get(&url).header("Referer", referer());
        for (k, v) in self.auth_headers() {
            req = req.header(k, v);
        }
        match req.send().ok().and_then(|r| r.json::<Value>().ok()) {
            Some(v) => collect_batch_items(&v),
            None => Vec::new(),
        }
    }

    /// 按音质档位问一次播放地址接口，拿到 url + 实际码率
    ///
    /// 🔴 **优先走 eapi（POST + 加密 params）**，失败才回退明文 GET。
    ///
    /// 为什么：明文的 `music.163.com/api/...` 路径会被渐进式封锁 ——
    /// 先限速、再返回 `-460`、最后直接空响应。而且封锁后错误信息看起来
    /// 像「该曲无版权」，极难排查。eapi 是客户端协议，稳定得多。
    ///
    /// 保留明文回退的原因：eapi 万一改了密钥/分隔符，不能让整个源彻底不可用；
    /// 双路径 + 一个能跑就行的策略，比单点依赖更耐操。
    fn player_url(
        &self,
        cl: &reqwest::blocking::Client,
        id: &str,
        q: Quality,
    ) -> Option<(String, u64, String, u32)> {
        // ---- 首选：eapi
        if let Some(hit) = self.player_url_eapi(cl, id, q) {
            return Some(hit);
        }
        // ---- 回退：明文 GET（改动前的路径，保持可用）
        self.player_url_plain(cl, id, q)
    }

    /// eapi 路径：POST 一个加密 `params` 字段。
    ///
    /// payload 形状与明文版一致（ids / level / encodeType / header），
    /// 只是多包一层加密。`header` 里的 `deviceId` 必须是常量
    /// （这里用 `pyncm!`，社区通行值），否则某些曲目会返回空 url。
    fn player_url_eapi(
        &self,
        cl: &reqwest::blocking::Client,
        id: &str,
        q: Quality,
    ) -> Option<(String, u64, String, u32)> {
        use crate::download::eapi;

        let (endpoint, level) = rules::with_rules(|r| {
            (
                rules::endpoint(r, "netease", "streamEapi"),
                rules::level(r, "netease", q),
            )
        });
        if endpoint.is_empty() {
            return None;
        }

        // encodeType：dolby 用 mp4，其余用 flac（与官方客户端一致）
        let encode_type = if level == "dolby" { "mp4" } else { "flac" };
        let payload = serde_json::json!({
            "ids": format!("[{id}]"),
            "level": level,
            "encodeType": encode_type,
            "header": "{\"os\":\"pc\",\"appver\":\"\",\"osver\":\"\",\"deviceId\":\"pyncm!\",\"requestId\":\"0\"}",
        });
        let params = eapi::encrypt_params(&endpoint, &payload).ok()?;

        let mut req = cl
            .post(&endpoint)
            .header("Referer", referer())
            .header("Content-Type", "application/x-www-form-urlencoded")
            .form(&[("params", params)]);
        for (k, v) in self.auth_headers() {
            req = req.header(k, v);
        }
        let v: Value = req.send().ok()?.json().ok()?;

        // eapi 走错时服务端会回 code != 200，此时不要当成「无版权」
        let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(-1);
        if code != 200 {
            return None;
        }
        parse_player_item(&v)
    }

    /// 明文 GET 路径（原实现，保留作回退）
    fn player_url_plain(
        &self,
        cl: &reqwest::blocking::Client,
        id: &str,
        q: Quality,
    ) -> Option<(String, u64, String, u32)> {
        let url = rules::with_rules(|r| {
            let level = rules::level(r, "netease", q);
            let tpl = rules::endpoint(r, "netease", "stream");
            rules::fill(&tpl, &[("id", id), ("level", &level)])
        });
        // 登录态的 Cookie 决定能不能拿到 VIP 曲目/高音质
        let mut req = cl.get(&url).header("Referer", referer());
        for (k, v) in self.auth_headers() {
            req = req.header(k, v);
        }
        let v: Value = req.send().ok()?.json().ok()?;
        parse_player_item(&v)
    }

    /// outer 接口兜底：302 到真实 CDN 就算成功
    fn outer_url(&self, cl: &reqwest::blocking::Client, id: &str) -> Option<String> {
        let outer = rules::with_rules(|r| {
            rules::fill(&rules::endpoint(r, "netease", "outer"), &[("id", id)])
        });
        let resp = cl.get(&outer).header("Referer", referer()).send().ok()?;
        let final_url = resp.url().to_string();
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        // 限流时 302 到 /404，返回 HTML
        if ct.contains("audio") || ct.contains("octet-stream") || final_url.contains(".mp3") {
            return Some(final_url);
        }
        None
    }

    fn quality_of(bitrate_kbps: u32, ext: &str) -> Quality {
        rules::with_rules(|r| {
            rules::quality_from_bitrate(r, "netease", bitrate_kbps, ext == "flac")
        })
    }

    fn build_streams(
        &self,
        cl: &reqwest::blocking::Client,
        id: &str,
        chain: &[Quality],
    ) -> Vec<AudioStream> {
        let mut out: Vec<AudioStream> = Vec::new();
        for &q in chain {
            if let Some((url, _size, ty, br)) = self.player_url(cl, id, q) {
                let br_kbps = if br > 1000 { br / 1000 } else { br };
                // 🔴 扩展名必须以接口返回的 `type` 为准，不能用请求档位猜。
                // 实测：请求 lossless 但曲库没有无损时，接口会返回 **320k mp3**
                // （br=320000 type=mp3）；若按"请求了无损就当 flac"命名，
                // 文件会变成 `xxx.flac` 里装着 mp3 —— lofty/解码器都读不对，
                // 续传判断也会跟着错。
                let ext = if ty.eq_ignore_ascii_case("flac") {
                    "flac"
                } else if ty.eq_ignore_ascii_case("mp3") || ty.is_empty() {
                    "mp3"
                } else {
                    ty.as_str()
                };
                let stream = AudioStream {
                    url,
                    quality: Self::quality_of(br_kbps, ext),
                    ext: ext.to_string(),
                    referer: referer(),
                ua: String::new(),
                };
                if !out.iter().any(|s| s.url == stream.url) {
                    out.push(stream);
                }
                if br_kbps >= 250 {
                    // 已经拿到 320k 及以上：没必要再为更低档多打一次接口
                    break;
                }
            }
        }
        // API 全挂时退回 outer（128k）
        if out.is_empty() {
            if let Some(url) = self.outer_url(cl, id) {
                out.push(AudioStream {
                    url,
                    quality: Quality::Standard,
                    ext: "mp3".into(),
                    referer: referer(),
                ua: String::new(),
                });
            }
        }
        out
    }

    fn lyric(&self, cl: &reqwest::blocking::Client, id: &str) -> String {
        let url = rules::with_rules(|r| {
            rules::fill(&rules::endpoint(r, "netease", "lyric"), &[("id", id)])
        });
        match http::fetch_json(cl, &url, &referer()) {
            Ok(v) => v
                .get("lrc")
                .and_then(|l| l.get("lyric"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            Err(_) => String::new(),
        }
    }

    /// 关键词搜索（`/api/search/get`）。
    fn search_meta(&self, cl: &reqwest::blocking::Client, query: &str, limit: usize) -> Result<Vec<Value>, NetError> {
        let url = rules::with_rules(|r| {
            let tpl = rules::endpoint(r, "netease", "search");
            rules::fill(&tpl, &[("query", &http::urlencode(query))])
        });
        let url = url.replace("{limit}", &limit.to_string());
        let v = http::fetch_json(cl, &url, &referer())?;
        Ok(v.get("result")
            .and_then(|r| r.get("songs"))
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default())
    }

    /// **批量**探测音质：一次请求传多个 id，接口支持。
    ///
    /// 返回 `id -> 可用音质（从好到差）`。
    /// 只问 `probe_top` 条，避免搜一次打几十次接口被限流。
    fn probe_qualities(
        &self,
        cl: &reqwest::blocking::Client,
        ids: &[u64],
        chain: &[Quality],
    ) -> std::collections::HashMap<u64, Vec<Quality>> {
        use std::collections::HashMap;
        let mut out: HashMap<u64, Vec<Quality>> = HashMap::new();
        if ids.is_empty() {
            return out;
        }
        let list = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");

        // 与 `player_url` 同策略：eapi 优先、明文回退。
        // 批量探测和单曲取地址走同一条协议，避免「搜索结果说有无损、
        // 点下载却拿不到」这种前后不一致。
        let probe = |level: &str| -> Vec<(u64, u32, String)> {
            let (eapi_hit, plain_hit) = self.probe_batch(cl, &list, level);
            if !eapi_hit.is_empty() {
                eapi_hit
            } else {
                plain_hit
            }
        };

        // 第一档：按用户偏好的最高档问一次，拿到的按码率反推真实档位
        let top_level = level_of(chain[0]);
        for (id, br, ty) in probe(&top_level) {
            let kbps = if br > 1000 { br / 1000 } else { br };
            out.insert(id, vec![Self::quality_of(kbps, &ty)]);
        }

        // 第二档：对还没探到的（无版权 / 该档受限）逐档往下降，直到拿到
        for q in chain.iter().skip(1).copied() {
            let missing: Vec<u64> = ids.iter().copied().filter(|i| !out.contains_key(i)).collect();
            if missing.is_empty() {
                break;
            }
            let lv = level_of(q);
            for (id, br, ty) in probe(&lv) {
                if out.contains_key(&id) {
                    continue;
                }
                let kbps = if br > 1000 { br / 1000 } else { br };
                out.insert(id, vec![Self::quality_of(kbps, &ty)]);
            }
        }
        out
    }
}

/// 音质档 → 网易云 level 参数（从规则读，默认 = 原硬编码）
fn level_of(q: Quality) -> String {
    rules::with_rules(|r| rules::level(r, "netease", q))
}

impl MusicSourceAdapter for NeteaseAdapter {
    fn key(&self) -> &'static str {
        "netease"
    }

    fn set_credential(&self, cred: Option<&crate::download::credential::PlatformCredential>) {
        let cookie = cred.and_then(|c| c.cookie_header());
        if cookie.is_some() {
            crate::logger::log("[netease] 已注入登录凭据");
        }
        *self.cookie.lock().unwrap_or_else(|e| e.into_inner()) = cookie;
    }

    fn capability(&self) -> PlatformCapability {
        PlatformCapability {
            key: self.key().into(),
            name: platform_key_name(self.key()),
            audio: true,
            lyrics: true,
            needs_login: false,
            note: if self.cookie().is_some() {
                "已登录 · 可获取会员曲目".into()
            } else {
                "未登录 · 会员曲目不可用".into()
            },
        }
    }

    fn matches(&self, text: &str) -> bool {
        if let Some(u) = extract_url(text) {
            return u.contains("music.163.com") || u.contains("163cn.tv") || u.contains("y.music.163");
        }
        // 裸数字 ID
        digits(text).map(|d| d.len() >= 5).unwrap_or(false)
    }

    fn resolve(
        &self,
        cl: &reqwest::blocking::Client,
        input: ResolveInput<'_>,
        chain: &[Quality],
    ) -> Result<RemoteSong, NetError> {
        if let ResolveInput::Refresh { song, .. } = input {
            let streams = self.build_streams(cl, &song.song_id, chain);
            if streams.is_empty() {
                return Err(NetError::Expired("网易云刷新音频地址失败（可能受版权限制）".into()));
            }
            let mut out = song.clone();
            out.available_quality = streams.first().map(|s| s.quality);
            out.streams = streams;
            return Ok(out);
        }
        let text = match input {
            ResolveInput::Raw(t) => t,
            _ => unreachable!(),
        };
        let id = match extract_url(text) {
            Some(u) => {
                if u.contains("163cn.tv") {
                    let final_url = http::follow(cl, &u, &referer());
                    Regex::new(r"[?&]id=(\d+)")
                        .ok()
                        .and_then(|re| re.captures(&final_url))
                        .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
                        .ok_or_else(|| NetError::Expired("网易云短链解析失败，请改用完整链接".into()))?
                } else {
                    Regex::new(r"music\.163\.com.*?[?&]id=(\d+)")
                        .ok()
                        .and_then(|re| re.captures(&u))
                        .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
                        .ok_or_else(|| NetError::Expired("链接里没有歌曲 ID".into()))?
                }
            }
            None => digits(text)
                .filter(|d| d.len() >= 5)
                .ok_or_else(|| NetError::Expired("没有识别到网易云歌曲 ID".into()))?
                .to_string(),
        };

        let mut remote = RemoteSong {
            platform: self.key().into(),
            platform_name: platform_key_name(self.key()),
            song_id: id.clone(),
            name: String::new(),
            artist: String::new(),
            album: String::new(),
            duration: 0,
            streams: Vec::new(),
            lyric_text: String::new(),
            cover_url: String::new(),
            downloadable: false,
            note: String::new(),
            requested_quality: chain.first().copied(),
            available_quality: None,
            source_ref: String::new(),
        };

        if let Some(song) = self.detail(cl, &id) {
            remote.name = song
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            remote.artist = song
                .get("artists")
                .and_then(|a| a.get(0))
                .and_then(|a| a.get("name"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(album) = song.get("album") {
                remote.album = album
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                remote.cover_url = album
                    .get("picUrl")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
            }
            remote.duration = song.get("duration").and_then(|x| x.as_u64()).unwrap_or(0);
        }
        if remote.name.is_empty() {
            remote.name = format!("网易云_{id}");
        }

        remote.streams = self.build_streams(cl, &id, chain);
        if remote.streams.is_empty() {
            remote.note = "该曲目受版权限制，暂时拿不到音频地址".into();
        } else {
            remote.downloadable = true;
            remote.available_quality = remote.streams.first().map(|s| s.quality);
        }

        let lrc = self.lyric(cl, &id);
        if !lrc.trim().is_empty() && !lrc.contains("纯音乐") {
            remote.lyric_text = decode_unicode(&lrc);
        }
        Ok(remote)
    }

    fn refresh_streams(
        &self,
        cl: &reqwest::blocking::Client,
        song: &RemoteSong,
        chain: &[Quality],
    ) -> Result<Vec<AudioStream>, NetError> {
        let effective = if chain.is_empty() { default_fallback_chain() } else { chain.to_vec() };
        let streams = self.build_streams(cl, &song.song_id, &effective);
        if streams.is_empty() {
            return Err(NetError::Expired("网易云刷新音频地址失败".into()));
        }
        Ok(streams)
    }

    fn search(
        &self,
        cl: &reqwest::blocking::Client,
        query: &str,
        opts: &SearchOptions,
    ) -> Result<Vec<SearchResult>, NetError> {
        let songs = self.search_meta(cl, query, opts.limit)?;
        if songs.is_empty() {
            return Ok(Vec::new());
        }

        // 先组出结果，再对前 N 条做**批量**音质探测（一次请求全拿到）
        let mut results: Vec<SearchResult> = Vec::new();
        let mut probe_ids: Vec<u64> = Vec::new();
        for s in songs.iter() {
            let Some(id) = s.get("id").and_then(|x| x.as_u64()) else {
                continue;
            };
            let mut r = SearchResult::new(self.key(), &platform_key_name(self.key()), &id.to_string());
            r.title = s.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            r.artist = s
                .get("artists")
                .and_then(|a| a.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| a.get("name").and_then(|x| x.as_str()))
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default();
            r.album = s
                .get("album")
                .and_then(|a| a.get("name"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            r.cover_url = s
                .get("album")
                .and_then(|a| a.get("picUrl"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            r.duration_secs = s.get("duration").and_then(|x| x.as_u64()).unwrap_or(0) as u32 / 1000;
            r.requested_quality = opts.preferred;
            if r.title.is_empty() {
                continue;
            }
            // probe_top = 0 表示全量实测；否则只探前 N 条
            if opts.probe_top == 0 || results.len() < opts.probe_top {
                probe_ids.push(id);
            }
            results.push(r);
        }

        // 批量探测（一次 1~3 个请求，而不是 N 条 × 3 档）
        //
        // ⚠️ 只探前 `probe_top` 条（默认 5），后面的条目**没有音质信息**：
        // 如实留空 + `qualities_probed = false`，前端显示「点击后探测」，
        // 绝不编造 —— 否则用户选了会看到「无损」最后下到 128k。
        let probed = self.probe_qualities(cl, &probe_ids, &opts.chain);
        for r in results.iter_mut() {
            if let Ok(id) = r.track_id.parse::<u64>() {
                if let Some(qs) = probed.get(&id) {
                    let mut list = qs.clone();
                    list.sort_by_key(|q| q.rank());
                    list.dedup();
                    r.available_qualities = list;
                    r.qualities_probed = true;
                }
            }
            r.apply_chain(&opts.chain);
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_forms() {
        let a = NeteaseAdapter::new();
        assert!(a.matches("https://music.163.com/song?id=186016"));
        assert!(a.matches("https://163cn.tv/abc"));
        assert!(a.matches("186016"));
        assert!(!a.matches("https://y.qq.com/songDetail/abc"));
    }

    #[test]
    fn quality_from_bitrate() {
        assert_eq!(NeteaseAdapter::quality_of(999, "flac"), Quality::Lossless);
        assert_eq!(NeteaseAdapter::quality_of(320, "mp3"), Quality::High);
        assert_eq!(NeteaseAdapter::quality_of(128, "mp3"), Quality::Standard);
    }
}
