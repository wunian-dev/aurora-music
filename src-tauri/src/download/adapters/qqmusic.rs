//! QQ 音乐适配器。
//!
//! QQ 音乐的音频直链要求登录态（`uin` + `qm_keyst`/`qqmusic_key`）才能稳定获取，公开接口只给元数据与歌词。
//! 策略：
//! - 有登录 Cookie → 走 `vkey.GetVkeyServer/CgiGetVkey` 按候选文件名一次批量探测多档（flac / 320k / 128k / m4a）；
//! - 拿不到 `purl` 时按服务端 `result` 码与 `pay_play` 如实区分原因：
//!   - 未登录 → 提示登录；
//!   - 已登录但 `result=104003` / `pay_play=1` → 会员/付费或版权权益限制（绝不谎报成「需登录」）；
//! - 搜索用批量 vkey 请求（不再逐首串行打接口），降低搜索耗时与限流风险。

use crate::download::adapters::{decode_unicode, platform_key_name};
use crate::download::rules;
use crate::download::adapters::{MusicSourceAdapter, ResolveInput, SearchOptions};
use crate::download::http::{self, NetError};
use crate::download::types::{
    AudioStream, PlatformCapability, Quality, RemoteSong, SearchResult,
};
use base64::Engine;
use regex::Regex;
use std::sync::OnceLock;

fn referer() -> String {
    rules::with_rules(|r| rules::string_field(r, "qqmusic", "referer"))
}

/// QQ `guid` 参数用纯数字串（官方网页习惯；进程内保持稳定，不使用 "0"）。
fn stable_guid() -> &'static str {
    static G: OnceLock<String> = OnceLock::new();
    G.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e3779b9);
        let mut h = nanos ^ 0x9E3779B97F4A7C15;
        h = (h ^ (h >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        h = (h ^ (h >> 27)).wrapping_mul(0x94D049BB133111EB);
        let n = (h ^ (h >> 31)) % 9_000_000_000 + 1_000_000_000;
        n.to_string()
    })
}

/// 规范化 QQ 号：去 `o` 前缀与前导零；全零或空则返回 "0"。
fn normalize_uin_digits(raw: &str) -> String {
    let t = raw.trim().trim_matches('"');
    let t = t.strip_prefix('o').or_else(|| t.strip_prefix('O')).unwrap_or(t);
    let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() { "0".into() } else { trimmed.to_string() }
}

pub struct QqMusicAdapter {
    /// 登录 Cookie。空 = 未登录，此时只能拿元数据与歌词。
    cookie: std::sync::Mutex<String>,
}

impl Default for QqMusicAdapter {
    fn default() -> Self {
        Self {
            cookie: std::sync::Mutex::new(String::new()),
        }
    }
}

/// 单档候选文件名规格：前缀、扩展名、对应内部 Quality、同一首歌内的优先次序（小者优先）。
const QUALITY_SPECS: [(&str, &str, Quality); 4] = [
    ("F000", ".flac", Quality::Lossless),
    ("M800", ".mp3", Quality::High),
    ("M500", ".mp3", Quality::Standard),
    ("C400", ".m4a", Quality::Standard),
];

#[derive(Clone, Debug)]
struct Candidate {
    songmid: String,
    filename: String,
    quality: Quality,
    ext: &'static str,
}

#[derive(Debug)]
struct TrackProbe {
    streams: Vec<AudioStream>,
    /// 各候选的 result 码（与 QUALITY_SPECS 顺序对齐；无结果时 -1）
    results: Vec<i64>,
    pay_play: i64,
}

impl QqMusicAdapter {
    fn cookie(&self) -> String {
        self.cookie
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn is_logged_in(&self) -> bool {
        !self.cookie().is_empty()
    }

    /// 从 Cookie 头解析 `uin`（或微信态 `wxuin` 兜底）与 `qm_keyst`/`qqmusic_key`。
    fn uin_and_key(&self) -> (String, String) {
        let ck = self.cookie();
        let mut uin: Option<String> = None;
        let mut wxuin: Option<String> = None;
        let mut k1: Option<String> = None;
        let mut k2: Option<String> = None;
        for part in ck.split(';') {
            let Some((k, v)) = part.trim().split_once('=') else { continue };
            let k = k.trim();
            let v = v.trim();
            if v.is_empty() { continue; }
            match k {
                "uin" => uin = Some(normalize_uin_digits(v)),
                "wxuin" => wxuin = Some(normalize_uin_digits(v)),
                "qm_keyst" => k1 = Some(v.to_string()),
                "qqmusic_key" => k2 = Some(v.to_string()),
                _ => {}
            }
        }
        let u = uin.or(wxuin).filter(|s| s != "0").unwrap_or_else(|| "0".to_string());
        let key = k1.or(k2).unwrap_or_default();
        (u, key)
    }

    fn songmid_of(text: &str) -> Option<String> {
        // 裸 songmid（搜索结果直接给的就是这个，形如 0027oMO61wWi55）
        let bare = text.trim();
        if !bare.is_empty()
            && bare.len() >= 10
            && bare.chars().all(|c| c.is_ascii_alphanumeric())
            && !bare.contains("http")
        {
            return Some(bare.to_string());
        }
        Regex::new(r"songDetail/([A-Za-z0-9]+)")
            .ok()
            .and_then(|re| re.captures(text))
            .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
            .or_else(|| {
                Regex::new(r"[?&]songmid=([A-Za-z0-9]+)")
                    .ok()
                    .and_then(|re| re.captures(text))
                    .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
            })
    }

    fn detail(&self, cl: &reqwest::blocking::Client, mid: &str) -> Option<serde_json::Value> {
        let url = rules::with_rules(|r| {
            // 规则模板占位符为 {mids}，部分自定义规则用 {mid}——两个键都填，杜绝字面量 {mids} 发出去
            rules::fill(&rules::endpoint(r, "qqmusic", "detail"), &[("mids", mid), ("mid", mid)])
        });
        let v = http::fetch_json(cl, &url, &referer()).ok()?;
        let d = v.get("data")?;
        if d.is_array() {
            d.get(0).cloned()
        } else {
            Some(d.clone())
        }
    }

    fn lyric(&self, cl: &reqwest::blocking::Client, mid: &str) -> String {
        let url = rules::with_rules(|r| {
            rules::fill(&rules::endpoint(r, "qqmusic", "lyric"), &[("mid", mid)])
        });
        let Ok(v) = http::fetch_json(cl, &url, &format!("https://y.qq.com/n/ryqq/songDetail/{mid}")) else {
            return String::new();
        };
        v.get("lyric")
            .and_then(|x| x.as_str())
            .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
            .map(|b| decode_unicode(&String::from_utf8_lossy(&b)))
            .unwrap_or_default()
    }

    /// 从详情对象提取 `media_mid`（QQ 拼 M500/F000 文件名优先用它）与 `pay_play`（是否会员试听专享）。
    fn media_and_pay(d: Option<&serde_json::Value>, songmid: &str) -> (String, i64) {
        let media_mid = d
            .and_then(|v| v.get("file"))
            .and_then(|f| f.get("media_mid"))
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(songmid)
            .to_string();
        let pay_play = d
            .and_then(|v| v.get("pay"))
            .and_then(|p| p.get("pay_play"))
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        (media_mid, pay_play)
    }

    fn candidates_for(songmid: &str, media_id: &str) -> Vec<Candidate> {
        QUALITY_SPECS
            .iter()
            .map(|(prefix, ext, q)| Candidate {
                songmid: songmid.to_string(),
                filename: format!("{prefix}{media_id}{ext}"),
                quality: *q,
                ext,
            })
            .collect()
    }

    fn cover_url_for_album_mid(amid: Option<&str>) -> String {
        amid
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|amid| {
                let tpl = rules::with_rules(|r| rules::template(r, "qqmusic", "coverByAlbumMid"));
                rules::fill(&tpl, &[("amid", amid)])
            })
            .unwrap_or_default()
    }

    /// 首选搜索：官方 `SearchCgiService`（需带登录 Cookie 才会返回满页结果，一次请求带齐歌名/歌手/专辑/时长/media_mid/pay）。
    fn search_via_musicu(
        &self,
        cl: &reqwest::blocking::Client,
        query: &str,
        limit: usize,
    ) -> Vec<SearchResult> {
        let endpoint = rules::with_rules(|r| rules::endpoint(r, "qqmusic", "vkey"));
        let (uin, key) = self.uin_and_key();
        let mut comm = serde_json::json!({ "ct": 24, "cv": 0, "format": "json", "uin": uin });
        if !key.is_empty() {
            comm["authst"] = serde_json::Value::String(key);
        }
        let body = serde_json::json!({
            "search": {
                "module": "music.search.SearchCgiService",
                "method": "DoSearchForQQMusicDesktop",
                "param": {
                    "query": query, "search_type": 0, "num_per_page": limit, "page_num": 1
                }
            },
            "comm": comm,
        });
        let Ok(resp) = cl
            .post(&endpoint)
            .header("Referer", referer())
            .header("Origin", "https://y.qq.com")
            .header("Cookie", self.cookie())
            .json(&body)
            .send()
        else { return Vec::new() };
        if !resp.status().is_success() { return Vec::new(); }
        let Ok(v) = resp.json::<serde_json::Value>() else { return Vec::new() };
        let block = v.get("search").or_else(|| v.get("music.search.SearchCgiService"));
        let empty = Vec::new();
        let list = block
            .and_then(|b| b.get("data"))
            .and_then(|d| d.get("body"))
            .and_then(|b| b.get("song"))
            .and_then(|s| s.get("list"))
            .and_then(|l| l.as_array())
            .unwrap_or(&empty);

        let mut out = Vec::new();
        for d in list.iter().take(limit) {
            let Some(mid) = d.get("mid").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) else { continue };
            let mut r = SearchResult::new(self.key(), &platform_key_name(self.key()), mid);
            r.title = d.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if r.title.is_empty() { continue; }
            r.artist = d
                .get("singer")
                .and_then(|s| s.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.get("name").and_then(|x| x.as_str()))
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default();
            r.album = d
                .get("album")
                .and_then(|a| a.get("name"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            r.duration_secs = d.get("interval").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            r.cover_url = Self::cover_url_for_album_mid(
                d.get("album").and_then(|a| a.get("mid")).and_then(|m| m.as_str()),
            );
            out.push(r);
        }
        out
    }

    /// 批量请求 vkey（tracks: `(songmid, media_id, pay_play)`），按传入顺序返回每首的实测结果。
    /// 传输失败或接口外层报错返回 None（调用方据此避免把「网络抖动」误判成「歌曲不可下」）。
    fn probe_tracks(
        &self,
        cl: &reqwest::blocking::Client,
        tracks: &[(String, String, i64)],
    ) -> Option<Vec<TrackProbe>> {
        if tracks.is_empty() {
            return Some(Vec::new());
        }
        let ck = self.cookie();
        let (uin, key) = self.uin_and_key();

        let mut all_cands: Vec<Vec<Candidate>> = tracks
            .iter()
            .map(|(mid, media_id, _)| Self::candidates_for(mid, media_id))
            .collect();
        let flat: Vec<Candidate> = all_cands.iter().flat_map(|v| v.iter().cloned()).collect();
        let n = flat.len();
        if n == 0 { return Some(tracks.iter().map(|t| TrackProbe { streams: Vec::new(), results: vec![-1; 4], pay_play: t.2 }).collect()); }

        let guid = stable_guid();
        let platform = rules::with_rules(|r| {
            let c = r.get("platforms").and_then(|p| p.get("qqmusic")).and_then(|v| v.get("constants"));
            c.and_then(|m| m.get("platform")).and_then(|v| v.as_str()).unwrap_or("20").to_string()
        });
        let vkey_url = rules::with_rules(|r| rules::endpoint(r, "qqmusic", "vkey"));

        let mut comm = serde_json::json!({
            "uin": uin, "format": "json", "ct": if key.is_empty() { 24 } else { 19 }, "cv": 0
        });
        if !key.is_empty() {
            comm["authst"] = serde_json::Value::String(key.clone());
        }
        let body = serde_json::json!({
            "req_0": {
                "module": "vkey.GetVkeyServer",
                "method": "CgiGetVkey",
                "param": {
                    "guid": guid,
                    "songmid": flat.iter().map(|c| c.songmid.clone()).collect::<Vec<_>>(),
                    "songtype": vec![0; n],
                    "uin": uin,
                    "loginflag": 1,
                    "platform": platform,
                    "filename": flat.iter().map(|c| c.filename.clone()).collect::<Vec<_>>(),
                }
            },
            "comm": comm,
        });

        let resp = cl
            .post(&vkey_url)
            .header("Referer", referer())
            .header("Origin", "https://y.qq.com")
            .header("Cookie", &ck)
            .json(&body)
            .send()
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let v: serde_json::Value = resp.json().ok()?;
        let req0 = v.get("req_0")?;
        if req0.get("code").and_then(|c| c.as_i64()).unwrap_or(-1) != 0 {
            return None;
        }
        let data = req0.get("data")?;
        let infos = data.get("midurlinfo").and_then(|m| m.as_array())?.clone();
        let sip_fallback = rules::with_rules(|r| rules::template(r, "qqmusic", "streamBaseFallback"));
        let mut sip = data
            .get("sip")
            .and_then(|s| s.as_array())
            .and_then(|arr| arr.iter().filter_map(|s| s.as_str()).find(|s| !s.is_empty()))
            .map(str::to_string)
            .unwrap_or(sip_fallback);
        if !sip.ends_with('/') { sip.push('/'); }

        let mut out = Vec::with_capacity(all_cands.len());
        for cands in all_cands.drain(..) {
            let mut streams: Vec<AudioStream> = Vec::new();
            let mut results: Vec<i64> = vec![-1; cands.len()];
            for (idx, c) in cands.iter().enumerate() {
                // 优先按 filename+songmid 精确匹配；无 filename 字段时退回同 songmid 的第 idx 个条目
                let found = infos.iter().find(|it| {
                    it.get("filename").and_then(|x| x.as_str()) == Some(c.filename.as_str())
                        && it.get("songmid").and_then(|x| x.as_str()).map(|s| s == c.songmid).unwrap_or(true)
                }).or_else(|| {
                    if infos.len() == n {
                        let global_idx = idx + (out.len() * QUALITY_SPECS.len());
                        infos.get(global_idx)
                    } else {
                        None
                    }
                });
                let Some(it) = found else { continue };
                results[idx] = it.get("result").and_then(|r| r.as_i64()).unwrap_or(-1);
                let purl = it.get("purl").and_then(|p| p.as_str()).unwrap_or("").trim();
                if purl.is_empty() {
                    continue;
                }
                let url = if purl.starts_with("http://") || purl.starts_with("https://") {
                    purl.to_string()
                } else {
                    format!("{sip}{purl}")
                };
                if !streams.iter().any(|s| s.url == url) {
                    streams.push(AudioStream {
                        url,
                        quality: c.quality,
                        ext: c.ext.to_string(),
                        referer: referer(),
                        ua: String::new(),
                    });
                }
            }
            // 排序保证同 Quality 下 mp3 (M500) 排在 m4a (C400) 前面，且整体按音质从高到低
            out.push(TrackProbe {
                streams,
                results,
                pay_play: tracks[out.len()].2,
            });
        }
        Some(out)
    }

    /// 拿不到音频时的具体原因说明（严格区分未登录 / 会员权益受限 / 其它不可用）。
    fn unavailable_note(&self, pay_play: i64, results: &[i64]) -> String {
        if !self.is_logged_in() {
            return "QQ 音乐未登录：请在 设置 → 音源账号 扫码登录后再下载".into();
        }
        if pay_play == 1 || results.iter().any(|r| *r == 104003) {
            return "QQ 音乐该曲需会员/付费权益（当前已登录 QQ 号无对应权限，不是未登录；可换其它平台同名结果）".into();
        }
        "QQ 音乐该曲未返回音频地址（版权限制、已下架或格式缺失）".into()
    }

    /// 按用户降级链 `chain` 排布候选流：链中档位按链顺序排前面，其余可用档追加在末尾兜底。
    fn order_streams_for_chain(streams: Vec<AudioStream>, chain: &[Quality]) -> Vec<AudioStream> {
        let mut out = Vec::new();
        for q in chain {
            for s in &streams {
                if s.quality == *q && !out.iter().any(|o: &AudioStream| o.url == s.url) {
                    out.push(s.clone());
                }
            }
        }
        for s in streams {
            if !out.iter().any(|o| o.url == s.url) {
                out.push(s);
            }
        }
        out
    }
}

impl MusicSourceAdapter for QqMusicAdapter {
    fn key(&self) -> &'static str {
        "qqmusic"
    }

    fn set_credential(&self, cred: Option<&crate::download::credential::PlatformCredential>) {
        let cookie = cred.and_then(|c| c.cookie_header()).unwrap_or_default();
        if !cookie.is_empty() {
            crate::logger::log("[qqmusic] 已注入登录凭据");
        }
        *self.cookie.lock().unwrap_or_else(|e| e.into_inner()) = cookie;
    }

    fn capability(&self) -> PlatformCapability {
        PlatformCapability {
            key: self.key().into(),
            name: platform_key_name(self.key()),
            audio: !self.cookie().is_empty(),
            lyrics: true,
            needs_login: true,
            note: if self.cookie().is_empty() {
                "仅歌词（音频需登录）".into()
            } else {
                "已登录 · 免费曲可取链（VIP/付费曲视账号权益）".into()
            },
        }
    }

    fn matches(&self, text: &str) -> bool {
        text.contains("qq.com") || text.contains("y.qq.com")
    }

    fn resolve(
        &self,
        cl: &reqwest::blocking::Client,
        input: ResolveInput<'_>,
        chain: &[Quality],
    ) -> Result<RemoteSong, NetError> {
        let mid = match &input {
            ResolveInput::Refresh { song, .. } => song.song_id.clone(),
            ResolveInput::Raw(t) => {
                if t.contains("fcgi-bin/u") || t.contains("__=") {
                    let final_url = http::follow(cl, t, &referer());
                    Self::songmid_of(&final_url)
                        .ok_or_else(|| NetError::Expired("QQ 音乐短链解析失败，请改用歌曲详情页".into()))?
                } else {
                    Self::songmid_of(t)
                        .ok_or_else(|| NetError::Expired("无法从 QQ 音乐链接中提取 songmid".into()))?
                }
            }
        };

        let mut remote = match input {
            ResolveInput::Refresh { song, .. } => song.clone(),
            _ => RemoteSong {
                platform: self.key().into(),
                platform_name: platform_key_name(self.key()),
                song_id: mid.clone(),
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
            },
        };

        let d_opt = self.detail(cl, &mid);
        if let Some(d) = d_opt.as_ref() {
            if remote.name.is_empty() {
                remote.name = d.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            }
            if remote.artist.is_empty() {
                remote.artist = d
                    .get("singer")
                    .and_then(|s| s.get(0))
                    .and_then(|s| s.get("name"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
            }
            if remote.album.is_empty() {
                remote.album = d
                    .get("album")
                    .and_then(|a| a.get("name"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
            }
            if remote.duration == 0 {
                remote.duration = d.get("interval").and_then(|x| x.as_u64()).unwrap_or(0) * 1000;
            }
            if remote.cover_url.is_empty() {
                remote.cover_url = d
                    .get("album")
                    .and_then(|a| a.get("mid"))
                    .and_then(|m| m.as_str())
                    .map(|amid| {
                        let tpl = rules::with_rules(|r| rules::template(r, "qqmusic", "coverByAlbumMid"));
                        rules::fill(&tpl, &[("amid", amid)])
                    })
                    .unwrap_or_default();
            }
        }
        if remote.name.is_empty() {
            remote.name = format!("QQ歌曲_{mid}");
        }

        let (media_id, pay_play) = Self::media_and_pay(d_opt.as_ref(), &mid);
        match self.probe_tracks(cl, &[(mid.clone(), media_id, pay_play)]) {
            Some(mut res) => {
                let probe = res.drain(..).next().unwrap_or(TrackProbe { streams: Vec::new(), results: vec![], pay_play });
                if !probe.streams.is_empty() {
                    let ordered = Self::order_streams_for_chain(probe.streams, chain);
                    remote.available_quality = ordered.first().map(|s| s.quality);
                    remote.streams = ordered;
                    remote.downloadable = true;
                    remote.note.clear();
                } else {
                    remote.downloadable = false;
                    remote.streams.clear();
                    remote.available_quality = None;
                    remote.note = self.unavailable_note(probe.pay_play, &probe.results);
                }
                crate::logger::log(&format!(
                    "[qqmusic] 取链 mid={mid} 已登录={} 出流档数={} 可下={} {}",
                    self.is_logged_in(),
                    remote.streams.len(),
                    remote.downloadable,
                    if remote.note.is_empty() { String::new() } else { format!("原因：{}", remote.note) }
                ));
            }
            None => {
                remote.downloadable = false;
                remote.streams.clear();
                remote.available_quality = None;
                remote.note = "QQ 音乐取链接口暂时无响应（网络异常或被限流），请稍后重试".into();
                crate::logger::log(&format!("[qqmusic] 取链 mid={mid} vkey 请求失败（网络/限流）"));
            }
        }

        if remote.lyric_text.is_empty() {
            remote.lyric_text = self.lyric(cl, &mid);
        }
        Ok(remote)
    }

    fn search(
        &self,
        cl: &reqwest::blocking::Client,
        query: &str,
        opts: &SearchOptions,
    ) -> Result<Vec<SearchResult>, NetError> {
        // 首选：官方 SearchCgiService（带登录 Cookie 返回满页完整字段）；
        // 回退：smartbox 拿 mid + fcg_play_single_song 批量补详情（占位符 {mids}）；
        // 最后统一：批量 CgiGetVkey 实测真实可用音质，并记录未出链的具体原因。
        let limit = opts.limit.clamp(1, 50);
        let mut prebuilt: Vec<SearchResult> = self.search_via_musicu(cl, query, limit);

        if prebuilt.is_empty() {
            let url = rules::with_rules(|r| {
                let tpl = rules::endpoint(r, "qqmusic", "search");
                rules::fill(&tpl, &[("query", &http::urlencode(query))])
            });
            let v = http::fetch_json(cl, &url, &referer())?;
            let hits = v
                .get("data")
                .and_then(|d| d.get("song"))
                .and_then(|s| s.get("itemlist"))
                .and_then(|l| l.as_array())
                .cloned()
                .unwrap_or_default();
            if hits.is_empty() {
                return Ok(Vec::new());
            }

            let mids: Vec<String> = hits
                .iter()
                .filter_map(|h| h.get("mid").and_then(|x| x.as_str()).map(|s| s.to_string()))
                .take(limit)
                .collect();
            if mids.is_empty() {
                return Ok(Vec::new());
            }

            let joined = mids.join(",");
            let detail_url = rules::with_rules(|r| {
                rules::fill(
                    &rules::endpoint(r, "qqmusic", "detail"),
                    &[("mids", &joined), ("mid", &joined)],
                )
            });
            let detail = http::fetch_json(cl, &detail_url, &referer()).ok();
            let empty = Vec::new();
            let arr = detail
                .as_ref()
                .and_then(|d| d.get("data"))
                .and_then(|d| d.as_array())
                .unwrap_or(&empty);

            for (i, mid) in mids.iter().enumerate() {
                let d = arr.iter().find(|x| {
                    x.get("mid").and_then(|v| v.as_str()) == Some(mid.as_str())
                });
                let fallback = hits.get(i);
                let mut r = SearchResult::new(self.key(), &platform_key_name(self.key()), mid);
                if let Some(d) = d {
                    r.title = d.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    r.artist = d
                        .get("singer")
                        .and_then(|s| s.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|s| s.get("name").and_then(|x| x.as_str()))
                                .collect::<Vec<_>>()
                                .join(" / ")
                        })
                        .unwrap_or_default();
                    r.album = d
                        .get("album")
                        .and_then(|a| a.get("name"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    r.duration_secs = d.get("interval").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    r.cover_url = Self::cover_url_for_album_mid(
                        d.get("album").and_then(|a| a.get("mid")).and_then(|m| m.as_str()),
                    );
                } else if let Some(h) = fallback {
                    r.title = h.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    r.artist = h.get("singer").and_then(|x| x.as_str()).unwrap_or("").to_string();
                }
                if r.title.is_empty() {
                    continue;
                }
                prebuilt.push(r);
            }
        }

        let mut rows: Vec<SearchResult> = Vec::new();
        let mut meta_for_row: Vec<(String, String, i64)> = Vec::new();
        for mut r in prebuilt {
            r.requested_quality = opts.preferred;
            // 若有 media_mid 已在 r 上缺失时无法知道——重取一次 detail 代价大；search_via_musicu 已在下方用预存表补齐
            meta_for_row.push((r.track_id.clone(), String::new(), 0));
            rows.push(r);
        }

        // 为 musicu 搜索结果补齐 media_id / pay_play（下面批量从详情表查一次，避免用 songmid 拼不到文件时漏判）
        if !meta_for_row.is_empty() {
            // 先查批量详情仅取 media_mid/pay_play（失败时 media_id 为空则回退 songmid）
            let mids_join = meta_for_row.iter().map(|m| m.0.as_str()).collect::<Vec<_>>().join(",");
            let detail_url = rules::with_rules(|r| {
                rules::fill(
                    &rules::endpoint(r, "qqmusic", "detail"),
                    &[("mids", &mids_join), ("mid", &mids_join)],
                )
            });
            let det_arr: Vec<serde_json::Value> = http::fetch_json(cl, &detail_url, &referer())
                .ok()
                .and_then(|d| d.get("data").and_then(|x| x.as_array()).cloned())
                .unwrap_or_default();
            for (i, m) in meta_for_row.iter_mut().enumerate() {
                let mid = m.0.clone();
                let d = det_arr.iter().find(|x| x.get("mid").and_then(|v| v.as_str()) == Some(mid.as_str()));
                let (media_id, pay_play) = Self::media_and_pay(d, &mid);
                m.1 = media_id;
                m.2 = pay_play;
                // 如果 musicu 已给了完整时长/封面，绝不覆盖；回退来源若缺时长/封面则用批量详情补齐
                if let Some(d) = d {
                    if rows[i].duration_secs == 0 {
                        rows[i].duration_secs = d.get("interval").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    }
                    if rows[i].cover_url.is_empty() {
                        rows[i].cover_url = Self::cover_url_for_album_mid(
                            d.get("album").and_then(|a| a.get("mid")).and_then(|x| x.as_str()),
                        );
                    }
                }
            }
        }

        // 批量实测音质（chunk 12 首一组，单组最多 48 个 filename，通常 12 条结果 1~2 次请求全部完成）
        let do_probe = opts.probe_top == 0;
        let mut probed_indices: Vec<usize> = Vec::new();
        for (i, _) in rows.iter().enumerate() {
            let should = do_probe || i < opts.probe_top;
            if should {
                probed_indices.push(i);
            }
        }

        // 默认先标未探测（前端显示「推断」），对成功实测的覆盖为实测结论
        for i in &probed_indices {
            rows[*i].qualities_probed = false;
        }

        for chunk in probed_indices.chunks(12) {
            let batch_meta: Vec<(String, String, i64)> = chunk.iter().map(|i| meta_for_row[*i].clone()).collect();
            match self.probe_tracks(cl, &batch_meta) {
                Some(probes) => {
                    for (pos, probe) in probes.into_iter().enumerate() {
                        let idx = chunk[pos];
                        let r = &mut rows[idx];
                        let mut quals: Vec<Quality> = Vec::new();
                        for s in &probe.streams {
                            if !quals.contains(&s.quality) {
                                quals.push(s.quality);
                            }
                        }
                        quals.sort_by_key(|q| q.rank());
                        r.available_qualities = quals;
                        r.qualities_probed = true;
                        if r.available_qualities.is_empty() {
                            r.note = self.unavailable_note(probe.pay_play, &probe.results);
                        } else {
                            r.note.clear();
                        }
                    }
                }
                None => {
                    // 批量接口超时/被限流 ≠ 歌曲不可下：给标准备选档但标「推断」，允许用户点击后现场重试取链
                    for &idx in chunk {
                        let r = &mut rows[idx];
                        r.qualities_probed = false;
                        if r.available_qualities.is_empty() {
                            r.available_qualities = vec![Quality::Standard];
                            r.note = "QQ 音质预检暂时未返回，已按标准音质候选展示，点击后以实时取链为准".into();
                        }
                    }
                }
            }
        }

        for r in rows.iter_mut() {
            r.apply_chain(&opts.chain);
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn songmid_forms() {
        assert_eq!(
            QqMusicAdapter::songmid_of("https://y.qq.com/n/ryqq/songDetail/003OUlho2R8sUx")
                .as_deref(),
            Some("003OUlho2R8sUx")
        );
        assert_eq!(
            QqMusicAdapter::songmid_of("https://y.qq.com/x?songmid=ABCdef").as_deref(),
            Some("ABCdef")
        );
        assert_eq!(
            QqMusicAdapter::songmid_of("0027oMO61wWi55").as_deref(),
            Some("0027oMO61wWi55")
        );
    }

    #[test]
    fn capability_follows_cookie() {
        let bare = QqMusicAdapter::default();
        assert!(!bare.capability().audio);
        let logged = QqMusicAdapter::default();
        *logged.cookie.lock().unwrap() = "uin=1; qm_keyst=x".into();
        assert!(logged.capability().audio);
    }

    #[test]
    fn uin_and_key_parses_prefixed_and_wechat_forms() {
        let a = QqMusicAdapter::default();
        *a.cookie.lock().unwrap() = "foo=bar; uin=o0619450299; qm_keyst=Q_Habc; qqmusic_key=other".into();
        assert_eq!(a.uin_and_key(), ("619450299".to_string(), "Q_Habc".to_string()));

        let wx = QqMusicAdapter::default();
        *wx.cookie.lock().unwrap() = "wxuin=1234567890123456789; qqmusic_key=K2".into();
        assert_eq!(wx.uin_and_key(), ("1234567890123456789".to_string(), "K2".to_string()));
    }

    #[test]
    fn unavailable_reason_never_blames_login_when_logged_in() {
        let logged = QqMusicAdapter::default();
        *logged.cookie.lock().unwrap() = "uin=123456; qm_keyst=Q_Habc".into();
        let vip_msg = logged.unavailable_note(1, &[104003]);
        assert!(vip_msg.contains("会员"), "got: {vip_msg}");
        assert!(!vip_msg.contains("QQ 音乐未登录"), "已登录绝不能提示未登录");

        let no_login = QqMusicAdapter::default();
        assert!(no_login.unavailable_note(0, &[104003]).contains("未登录"));

        let missing = logged.unavailable_note(0, &[101404]);
        assert!(missing.contains("未返回音频地址") && !missing.contains("未登录"));
    }

    #[test]
    fn order_streams_follows_chain_then_fallback() {
        let s = vec![
            AudioStream { url: "u-m4a".into(), quality: Quality::Standard, ext: "m4a".into(), referer: String::new(), ua: String::new() },
            AudioStream { url: "u-mp3".into(), quality: Quality::Standard, ext: "mp3".into(), referer: String::new(), ua: String::new() },
        ];
        // Standard 内部保持候选构造顺序（调用方先 push M500 再 push C400 时 mp3 在前）
        let s2 = vec![
            AudioStream { url: "u-flac".into(), quality: Quality::Lossless, ext: "flac".into(), referer: String::new(), ua: String::new() },
            s[0].clone(),
        ];
        let ordered = QqMusicAdapter::order_streams_for_chain(s2, &[Quality::Standard]);
        assert_eq!(ordered[0].quality, Quality::Standard);
        assert_eq!(ordered[1].quality, Quality::Lossless, "链外音质追加在末尾兜底");
    }

    #[test]
    fn stable_guid_is_numeric() {
        assert!(stable_guid().chars().all(|c| c.is_ascii_digit()) && stable_guid().len() >= 9);
    }
}
