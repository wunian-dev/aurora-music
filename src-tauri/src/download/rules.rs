//! 嗅探规则：可配置的接口模板 / 固定参数 / 字段映射。
//!
//! 为什么存在：三个音源的接口全是逆向的私有 API。URL 路径、`clientver=2000`
//! 这类抓包常量、`jymaster` 这种 level 名，都会随平台改版失效。以前每次变化
//! 都要改 Rust 源码 → 重新编译 → 重新分发，用户完全没法自救。
//!
//! 现在的分层：
//! - **内置默认**（`default_rules()`）等于改动前的硬编码值，编译进 exe，离线可用。
//! - **用户覆盖**（`%APPDATA%/<identifier>/sniffer-rules.json`）只需写要改的字段，
//!   deep merge 到默认上。
//! - 规则存进进程内 `RwLock`，改完立即生效（热重载），不用重启。
//!
//! 🔴 安全边界（不可协商）：
//! 1. **规则只描述"怎么问、怎么读"，请求永远由 Rust 发**。前端不碰网络 ——
//!    WebView 直连会被 CORS 拦、CDN 校验 Referer 会 403、而且前端本来就拿不到
//!    Cookie 原文（`credential.rs` 的设计）。
//! 2. **域名白名单硬编码在 Rust**，不允许规则覆盖。否则导入一份把白名单改成
//!    恶意域名的规则，就能把 Cookie 送出去。
//! 3. Cookie 只以 `{cookie}` 占位符出现，真实值由后端从凭据库注入。
//!
//! 能配置的：URL 模板、固定参数、Referer、UA、level 映射、码率阈值、超时/批大小。
//! 不能配置的：签名算法、条件分支、加密 —— 纯数据表达不了，留在 Rust 代码。

use std::sync::{OnceLock, RwLock};

use serde_json::{json, Value};

/// 允许的域名（**硬编码，规则不可改**）。
/// 只列三个音源确实会请求的 host；任何规则里的 URL host 必须在这里。
const ALLOWED_HOSTS: &[&str] = &[
    "music.163.com",
    "interface3.music.163.com",
    "api.music.163.com",
    "songsearch.kugou.com",
    "m.kugou.com",
    "lyrics.kugou.com",
    "www.kugou.com",
    "c.y.qq.com",
    "u.y.qq.com",
    "y.gtimg.cn",
    "y.qq.com",
    "dl.stream.qqmusic.qq.com",
];

static CURRENT: OnceLock<RwLock<Value>> = OnceLock::new();
static USER_PATH: OnceLock<std::path::PathBuf> = OnceLock::new();
/// 串行化「临时切规则 → 实测 → 恢复」这段临界区。
///
/// 不加这把锁的话，用户在测试期间点播放/搜索会读到**待验证的临时规则**，
/// 万一那份规则是坏的，正常的下载请求会跟着失败 —— 这违反「稳定优先」。
static PROBE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 编译进 exe 的默认规则。默认值 = 改造前的硬编码，保证行为不变。
pub fn default_rules() -> Value {
    json!({
        "version": 1,
        "network": {
            "timeoutSecs": 8,
            "probeBatch": 8,
            "probeTop": 0,
            "userAgent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36",
            "userAgentMobile": "Mozilla/5.0 (iPhone; CPU iPhone OS 14_0 like Mac OS X) AppleWebKit/605.1.15"
        },
        "platforms": {
            "netease": {
                "referer": "https://music.163.com/",
                "endpoints": {
                    "search": "https://music.163.com/api/search/get?s={query}&type=1&limit={limit}&offset=0",
                    "detail": "https://music.163.com/api/song/detail?ids=[{id}]",
                    "stream": "https://music.163.com/api/song/enhance/player/url/v1?ids=[{id}]&level={level}&encodeType=flac",
                    "streamBatch": "https://music.163.com/api/song/enhance/player/url/v1?ids={ids}&level={level}&encodeType=flac",
                    "streamEapi": "https://interface3.music.163.com/eapi/song/enhance/player/url/v1",
                    "outer": "https://music.163.com/song/media/outer/url?id={id}.mp3",
                    "lyric": "https://music.163.com/api/song/lyric?os=pc&id={id}&lv=-1&kv=-1&tv=-1",
                    "hotChart": "https://music.163.com/api/playlist/detail?id={id}"
                },
                "levelMap": {
                    "master": "jymaster",
                    "lossless": "lossless",
                    "high": "exhigh",
                    "standard": "standard",
                    "low": "standard"
                },
                "bitrateToQuality": [[901, "lossless"], [300, "high"], [120, "standard"], [0, "low"]]
            },
            "kugou": {
                "referer": "https://www.kugou.com/",
                "refererMobile": "https://m.kugou.com/",
                "userAgent": "Mozilla/5.0 (Linux; Android 12) AppleWebKit/537.36 Mobile Safari/537.36",
                "endpoints": {
                    "search": "https://songsearch.kugou.com/song_search_v2?keyword={query}&page=1&pagesize={limit}&platform=WebFilter&userid=0&clientver=2000&iscorrection=1&privilege_filter=0",
                    "stream": "https://m.kugou.com/app/i/getSongInfo.php?cmd=playInfo&hash={hash}",
                    "share": "https://m.kugou.com/share/song.html?chain={chain}",
                    // 榜单是 HTML 页，features 里带歌名/歌手，不需要额外签名。
                    "hotChart": "https://www.kugou.com/yy/rank/home/1-8888.html?from=rank",
                    "lyricSearch": "https://lyrics.kugou.com/search?ver=1&man=yes&client=pc&hash={hash}",
                    "lyricFetch": "https://lyrics.kugou.com/download?ver=1&client=pc&id={lid}&accesskey={key}&fmt=lrc"
                },
                "bitrateToQuality": [[900, "lossless"], [300, "high"], [0, "standard"]]
            },
            "qqmusic": {
                "referer": "https://y.qq.com/",
                "endpoints": {
                    "search": "https://c.y.qq.com/splcloud/fcgi-bin/smartbox_new.fcg?key={query}&format=json&g_tk=5381&loginUin=0&hostUin=0&inCharset=utf8&outCharset=utf-8&notice=0&platform=yqq.json&needNewCode=0",
                    "detail": "https://c.y.qq.com/v8/fcg-bin/fcg_play_single_song.fcg?songmid={mids}&platform=yqq&format=json",
                    "vkey": "https://u.y.qq.com/cgi-bin/musicu.fcg",
                    // topId=26 是 QQ 音乐热歌榜；data 由 Rust 侧拼好再 urlencode。
                    "hotChart": "https://u.y.qq.com/cgi-bin/musicu.fcg?data={data}",
                    "lyric": "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_yqq.fcg?songmid={mid}&platform=yqq&format=json&nobase64=0"
                },
                "constants": { "guid": "0", "g_tk": "5381", "platform": "20" },
                "templates": {
                    "streamBaseFallback": "https://dl.stream.qqmusic.qq.com/",
                    "coverByAlbumMid": "https://y.gtimg.cn/music/photo_new/T002R300x300M000{amid}.jpg"
                },
                "bitrateToQuality": [[900, "lossless"], [300, "high"], [0, "standard"]]
            }
        }
    })
}

/// 初始化：读用户覆盖并校验，失败则回退默认（不吞，写日志）。
/// 在 setup 里调用一次。
/// 初始化并加载规则。合并优先级：**用户手改 > 远端下发 > 内置默认**。
///
/// 🔴 用户手改优先是有意的：远端更新不该覆盖用户「当下正在用的」配置。
/// 如果用户为救急改过某个端点，而远端下一版恰好把它改回错的，
/// 用户会觉得「越修越坏」—— 这类问题极难排查，所以用户永远优先。
///
/// 两层覆盖分别 `deep_merge`：远端先合到默认上，用户再合到结果上。
pub fn init(data_dir: &std::path::Path) {
    let dir = data_dir.to_path_buf();
    let path = dir.join("sniffer-rules.json");
    let _ = USER_PATH.set(path.clone());

    // ---- 第一层：内置默认 + 远端下发
    let mut base = default_rules();
    let remote_text = crate::download::rulesync::cached_remote_text(&dir);
    let mut remote_ok = false;
    if let Some(text) = remote_text.as_ref() {
        match validate_and_merge(text) {
            Ok(v) => {
                base = v;
                remote_ok = true;
                crate::logger::log("嗅探规则：已加载远端规则");
            }
            Err(e) => {
                crate::logger::log(&format!("嗅探规则：远端规则无效，已忽略 —— {e}"));
            }
        }
    }
    // 没远端或远端无效时，base 就是 default_rules()

    // ---- 第二层：用户手改（覆盖在 base 之上）
    let effective = match std::fs::read_to_string(&path) {
        Ok(text) => match validate_and_merge(&text) {
            Ok(user_layer) => {
                crate::logger::log("嗅探规则：已叠加用户覆盖");
                // 用户层合到 base 上（而不是重新从默认开始），否则远端内容会被冲掉
                deep_merge_public(&base, &user_layer)
            }
            Err(e) => {
                crate::logger::log(&format!("嗅探规则：用户覆盖无效，已回退默认 —— {e}"));
                base
            }
        },
        Err(_) => {
            if !remote_ok {
                // 既无用户覆盖也无远端 → base 已经是默认值
            }
            base
        }
    };
    // 同 sources::init：若 current() 已被提前调用而初始化过 CURRENT，
    // `CURRENT.set` 会静默失败导致远端/用户规则丢失，必须拿写锁覆盖。
    *current().write().unwrap_or_else(|e| e.into_inner()) = effective;
}

/// `deep_merge` 的只读导出（给 `init` 合并两层用）。
///
/// 原来 `deep_merge` 是私有的，只在 `validate_and_merge` 内部用。
/// 这里导出是为了让「远端层 + 用户层」能正确叠加，避免用户手改
/// 把整块 `templates` 冲掉。
fn deep_merge_public(base: &Value, patch: &Value) -> Value {
    deep_merge(base, patch)
}

fn current() -> &'static RwLock<Value> {
    CURRENT.get_or_init(|| RwLock::new(default_rules()))
}

/// 当前生效规则（克隆一份，调用方持有期间不阻塞其他人）。
pub fn effective() -> Value {
    current().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 只读访问（闭包内直接借用，省一次克隆）。
pub fn with_rules<R>(f: impl FnOnce(&Value) -> R) -> R {
    let guard = current().read().unwrap_or_else(|e| e.into_inner());
    f(&guard)
}

/// 取某个平台的规则对象（不存在则返回空对象）。
///
/// 供调试 / 以后的「规则对比导出」用。现在没有调用点，
/// 但删掉会让人以为「读某个平台整块配置」没办法做。
#[allow(dead_code)]
pub fn platform(rules: &Value, key: &str) -> Value {
    rules
        .get("platforms")
        .and_then(|p| p.get(key))
        .cloned()
        .unwrap_or_else(|| Value::Null)
}

/// 取 endpoint 模板。规则里没写时回退到内置默认（保证向前兼容）。
pub fn endpoint(rules: &Value, platform_key: &str, name: &str) -> String {
    let custom = rules
        .get("platforms")
        .and_then(|p| p.get(platform_key))
        .and_then(|v| v.get("endpoints"))
        .and_then(|e| e.get(name))
        .and_then(|v| v.as_str());
    if let Some(s) = custom {
        return s.to_string();
    }
    default_rules()
        .get("platforms")
        .and_then(|p| p.get(platform_key))
        .and_then(|v| v.get("endpoints"))
        .and_then(|e| e.get(name))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// 取字符串字段，缺省回退内置默认。
pub fn string_field(rules: &Value, platform_key: &str, field: &str) -> String {
    rules
        .get("platforms")
        .and_then(|p| p.get(platform_key))
        .and_then(|v| v.get(field))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            default_rules()
                .get("platforms")
                .and_then(|p| p.get(platform_key))
                .and_then(|v| v.get(field))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        })
}

/// 取平台下的 `templates.<name>`，缺省回退内置默认。
///
/// 与 `endpoint()` 分开的原因：`endpoints` 是「去哪请求」，
/// `templates` 是「拼装返回结果里的地址」—— 语义不同，
/// 分开放用户一眼能看出哪类能改。
pub fn template(rules: &Value, platform_key: &str, name: &str) -> String {
    let from = |v: &Value| -> Option<String> {
        v.get("platforms")
            .and_then(|p| p.get(platform_key))
            .and_then(|p| p.get("templates"))
            .and_then(|t| t.get(name))
            .and_then(|x| x.as_str())
            .map(str::to_string)
    };
    from(rules)
        .or_else(|| from(&default_rules()))
        .unwrap_or_default()
}

/// 取 `network.<field>`（UA / 超时等全局设置），缺省回退内置默认。
pub fn network_field(rules: &Value, field: &str) -> String {
    let from = |v: &Value| -> Option<String> {
        v.get("network")
            .and_then(|n| n.get(field))
            .and_then(|x| x.as_str())
            .map(str::to_string)
    };
    from(rules)
        .or_else(|| from(&default_rules()))
        .unwrap_or_default()
}

/// level 映射：Quality::as_str() → 平台 level 参数。
pub fn level(rules: &Value, platform_key: &str, q: crate::download::types::Quality) -> String {
    let key = q.as_str();
    rules
        .get("platforms")
        .and_then(|p| p.get(platform_key))
        .and_then(|v| v.get("levelMap"))
        .and_then(|m| m.get(key))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| key.to_string())
}

/// 码率（kbps）→ 音质档。阈值从规则读，默认回退内置。
pub fn quality_from_bitrate(
    rules: &Value,
    platform_key: &str,
    kbps: u32,
    is_flac: bool,
) -> crate::download::types::Quality {
    use crate::download::types::Quality;
    if is_flac {
        return Quality::Lossless;
    }
    let tiers = rules
        .get("platforms")
        .and_then(|p| p.get(platform_key))
        .and_then(|v| v.get("bitrateToQuality"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_else(|| {
            default_rules()
                .get("platforms")
                .and_then(|p| p.get(platform_key))
                .and_then(|v| v.get("bitrateToQuality"))
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default()
        });
    for tier in &tiers {
        let min = tier.get(0).and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        if kbps >= min {
            if let Some(q) = tier
                .get(1)
                .and_then(|v| v.as_str())
                .and_then(Quality::parse)
            {
                return q;
            }
        }
    }
    Quality::Standard
}

/// 替换占位符。只允许已知的占位符名，避免格式串注入。
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

// ------------------------------------------------------------------ 校验

fn deep_merge(base: &Value, patch: &Value) -> Value {
    match (base, patch) {
        (Value::Object(a), Value::Object(b)) => {
            let mut out = a.clone();
            for (k, v) in b {
                out.insert(k.clone(), match out.get(k) {
                    Some(old) => deep_merge(old, v),
                    None => v.clone(),
                });
            }
            Value::Object(out)
        }
        _ => patch.clone(),
    }
}

/// 校验用户规则并合并到默认。返回不可变的有效规则。
pub fn validate_and_merge(text: &str) -> Result<Value, String> {
    let user: Value = serde_json::from_str(text).map_err(|e| format!("JSON 语法错误: {e}"))?;
    if !user.is_object() {
        return Err("规则根节点必须是对象".into());
    }
    let version = user.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
    if version != 1 {
        return Err(format!("不支持的规则版本 {version}（当前支持 1）"));
    }

    // 域名白名单：扫描所有字符串里的 URL，host 必须在硬编码白名单内。
    // 这一步必须在 merge 之前对**用户写的 URL**做，防止用户塞恶意域名。
    let mut urls = Vec::new();
    collect_urls(&user, &mut urls);
    for url in &urls {
        if let Some(host) = host_of(url) {
            if !ALLOWED_HOSTS.contains(&host.as_str()) {
                return Err(format!("域名不在白名单: {host}"));
            }
        }
    }

    // 禁止在规则里出现疑似真实 Cookie（只许 {cookie} 占位符）
    let flat = flatten_strings(&user);
    for s in &flat {
        if s.contains("MUSIC_U=")
            || s.contains("authst=")
            || s.contains("qm_keyst=")
            || (s.contains("token=") && s.len() > 40)
        {
            return Err("规则中不允许出现真实 Cookie 值，请使用 {cookie} 占位符".into());
        }
    }

    Ok(deep_merge(&default_rules(), &user))
}

fn collect_urls(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, val) in m {
                // 🔴 只有这些字段里的字符串才按 URL 校验：
                //   endpoints  —— 去哪请求
                //   templates  —— 拼装返回结果里的地址
                //   referer / refererMobile —— 会被写进请求头
                //
                // `templates` 必须算进来：它拼的是真实下载/封面地址，
                // 漏掉就等于给了一个「绕过白名单的地址注入口」。
                if k == "endpoints" || k == "templates" || k == "referer" || k == "refererMobile" {
                    for s in flatten_strings(val) {
                        if s.starts_with("http://") || s.starts_with("https://") {
                            out.push(s);
                        }
                    }
                } else {
                    collect_urls(val, out);
                }
            }
        }
        Value::Array(a) => {
            for item in a {
                collect_urls(item, out);
            }
        }
        _ => {}
    }
}

fn flatten_strings(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.push(s.clone()),
            Value::Object(m) => m.values().for_each(|x| walk(x, out)),
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    walk(v, &mut out);
    out
}

fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(&['/', '?', '#'][..]).next().unwrap_or("");
    if host.is_empty() {
        None
    } else {
        Some(host.to_lowercase())
    }
}

/// 保存用户规则：校验通过才写盘 + 热重载；失败时旧规则不动。
pub fn save_user_rules(text: &str) -> Result<(), String> {
    let effective = validate_and_merge(text)?;
    let path = USER_PATH
        .get()
        .cloned()
        .unwrap_or_else(|| std::path::PathBuf::from("sniffer-rules.json"));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 先写临时文件再 rename，避免写一半被读到
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("写规则文件失败: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("替换规则文件失败: {e}"))?;

    *current().write().unwrap_or_else(|e| e.into_inner()) = effective;
    crate::logger::log("嗅探规则：已热重载");
    Ok(())
}

/// 删除用户覆盖，回退内置默认。
pub fn reset_user_rules() {
    if let Some(path) = USER_PATH.get() {
        let _ = std::fs::remove_file(path);
    }
    *current().write().unwrap_or_else(|e| e.into_inner()) = default_rules();
    crate::logger::log("嗅探规则：已恢复默认");
}

/// 用户原始覆盖文本（设置页编辑用）。没有则空串。
pub fn user_rules_text() -> String {
    USER_PATH
        .get()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
}

// ------------------------------------------------------------------ 端点清单

/// 端点的分类。前端据此分组显示，并决定是否显示「测试」按钮。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointKind {
    /// 搜索（可用关键词实测）
    Search,
    /// 取音频地址（需要曲目 id/hash，不能直接测）
    Stream,
    /// 取详情（同上）
    Detail,
    /// 取歌词（同上）
    Lyric,
    /// 只读的映射/常量，不可测
    Mapping,
}

impl EndpointKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EndpointKind::Search => "search",
            EndpointKind::Stream => "stream",
            EndpointKind::Detail => "detail",
            EndpointKind::Lyric => "lyric",
            EndpointKind::Mapping => "mapping",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            EndpointKind::Search => "搜索",
            EndpointKind::Stream => "取音频地址",
            EndpointKind::Detail => "取详情",
            EndpointKind::Lyric => "取歌词",
            EndpointKind::Mapping => "映射 / 常量",
        }
    }

    /// 能不能用「关键词」直接实测
    pub fn testable(self) -> bool {
        matches!(self, EndpointKind::Search)
    }
}

/// 端点元信息（前端诊断视图用）。
#[derive(Debug, Clone)]
pub struct EndpointInfo {
    pub platform: &'static str,
    pub platform_label: &'static str,
    pub name: &'static str,
    pub kind: EndpointKind,
    /// 当前生效值（可能是默认，也可能是用户覆盖后的）
    pub value: String,
    /// 内置默认值（用于对比「是否被改过」）
    pub default_value: String,
    /// 是否被用户覆盖过
    pub overridden: bool,
}

/// 三平台的关键端点静态清单。
///
/// **这里只列「会被用户改坏」的端点** —— lyric 与 outer 之类挂了也不会让
/// 下载彻底不可用，列出来只是徒增噪音。少列一个就少一个误改入口。
const ENDPOINT_CATALOG: &[(&str, &str, &str, EndpointKind)] = &[
    // 网易云
    ("netease", "网易云音乐", "search", EndpointKind::Search),
    ("netease", "网易云音乐", "detail", EndpointKind::Detail),
    ("netease", "网易云音乐", "streamEapi", EndpointKind::Stream),
    ("netease", "网易云音乐", "stream", EndpointKind::Stream),
    ("netease", "网易云音乐", "streamBatch", EndpointKind::Stream),
    ("netease", "网易云音乐", "lyric", EndpointKind::Lyric),
    // 酷狗
    ("kugou", "酷狗音乐", "search", EndpointKind::Search),
    ("kugou", "酷狗音乐", "stream", EndpointKind::Stream),
    ("kugou", "酷狗音乐", "share", EndpointKind::Detail),
    ("kugou", "酷狗音乐", "lyricSearch", EndpointKind::Lyric),
    ("kugou", "酷狗音乐", "lyricFetch", EndpointKind::Lyric),
    // QQ 音乐
    ("qqmusic", "QQ 音乐", "search", EndpointKind::Search),
    ("qqmusic", "QQ 音乐", "detail", EndpointKind::Detail),
    ("qqmusic", "QQ 音乐", "vkey", EndpointKind::Stream),
    ("qqmusic", "QQ 音乐", "lyric", EndpointKind::Lyric),
    // 拼装返回结果地址的模板（不是请求，但改错会直接导致下载/封面失效）
    ("qqmusic", "QQ 音乐", "streamBaseFallback", EndpointKind::Mapping),
    ("qqmusic", "QQ 音乐", "coverByAlbumMid", EndpointKind::Mapping),
];

/// 取当前生效的全部关键端点（含是否被覆盖）。
///
/// `Mapping` 类型（模板）住在 `templates` 里而不是 `endpoints`，
/// 所以这里按类型分派取值 —— 否则会读到空串，前端显示成「（空）」。
pub fn endpoint_catalog(rules: &Value) -> Vec<EndpointInfo> {
    let defaults = default_rules();
    ENDPOINT_CATALOG
        .iter()
        .map(|(plat, label, name, kind)| {
            let read = |src: &Value| match kind {
                EndpointKind::Mapping => template(src, plat, name),
                _ => endpoint(src, plat, name),
            };
            let effective = read(rules);
            let default_value = read(&defaults);
            EndpointInfo {
                platform: plat,
                platform_label: label,
                name,
                kind: *kind,
                overridden: effective != default_value,
                value: effective,
                default_value,
            }
        })
        .collect()
}

/// 只读端点清单（等价于 `endpoint_catalog(&effective())`）
pub fn endpoint_catalog_current() -> Vec<EndpointInfo> {
    with_rules(endpoint_catalog)
}

// ------------------------------------------------------------------ 保存前实测

/// 实测结果：通过 / 不通过（带原因）
#[derive(Debug, Clone)]
pub struct ProbeReport {
    /// 哪些平台拿到了结果
    pub ok_platforms: Vec<String>,
    /// 每个平台的简况
    pub details: Vec<String>,
}

impl ProbeReport {
    pub fn summary(&self) -> String {
        format!(
            "可用平台 {} —— {}",
            if self.ok_platforms.is_empty() {
                "无".to_string()
            } else {
                self.ok_platforms.join("/")
            },
            self.details.join("；")
        )
    }
}

/// 用**待保存的规则文本**实测一次搜索，不写盘；测完把全局规则原样恢复。
///
/// ## 为什么要临时切换全局规则
///
/// 搜索链路（`search.rs`）读的是全局 `CURRENT`，没有「传一份规则进去」的
/// 入口。要测一份未保存的规则，只有两个选择：
///
/// 1. 给整条搜索链路加一个 `rules: &Value` 参数 —— 要改 19 处调用点，
///    而且容易漏一个就变成「读旧规则」，风险大于收益
/// 2. 临时切全局、测完恢复 —— 只改这一处，且用互斥锁挡住并发
///
/// 选 2。**关键是用 `PROBE_LOCK` 串行化**：测试期间其他线程如果正好在
/// 搜索，会读到这份临时规则。锁住之后，最坏情况是它们多等几百毫秒，
/// 而不是读到坏规则失败。
///
/// ## 恢复必须无条件执行
///
/// 用 `catch_unwind` 包住实测部分 —— 搜索链路里若有 panic，全局规则
/// 不能停在临时值上，否则整个下载模块就废了。恢复动作放在 panic 之后
/// 依然执行的位置。
pub fn probe_rules_text(text: &str, keyword: &str) -> Result<ProbeReport, String> {
    let candidate = validate_and_merge(text)?;

    let _guard = PROBE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous = {
        let g = current().read().unwrap_or_else(|e| e.into_inner());
        g.clone()
    };

    // 临时切到候选规则
    *current().write().unwrap_or_else(|e| e.into_inner()) = candidate;

    // 实测（panic 也要能恢复，故用 catch_unwind）
    let result = std::panic::catch_unwind(|| {
        crate::download::search::search_all(keyword, crate::download::types::Quality::Lossless, 3)
    });

    // 🔴 无条件恢复原规则
    *current().write().unwrap_or_else(|e| e.into_inner()) = previous;

    let resp = result.map_err(|_| "实测过程中发生内部错误（已恢复原规则）".to_string())?;

    let mut ok_platforms = Vec::new();
    let mut details = Vec::new();
    for s in &resp.sources {
        let state = match s.state {
            crate::download::types::SourceState::Ok => "正常",
            crate::download::types::SourceState::Empty => "无结果",
            crate::download::types::SourceState::Timeout => "超时",
            crate::download::types::SourceState::Error => "失败",
        };
        details.push(format!("{}={}({})", s.source_id, state, s.count));
        if matches!(s.state, crate::download::types::SourceState::Ok) && s.count > 0 {
            ok_platforms.push(s.source_id.clone());
        }
    }

    if ok_platforms.is_empty() {
        // 区分「全失败」和「通了但没结果」—— 后者规则大概率是对的
        let any_empty = resp
            .sources
            .iter()
            .any(|s| matches!(s.state, crate::download::types::SourceState::Empty));
        if any_empty {
            return Err(format!(
                "没有任何平台返回结果，但有平台「接口通了只是没搜到」。\
                 换个更常见的测试关键词再试（当前：{keyword}）。详情：{}",
                details.join("；")
            ));
        }
        return Err(format!(
            "所有平台都连不上，规则大概率写错了。详情：{}",
            details.join("；")
        ));
    }

    Ok(ProbeReport {
        ok_platforms,
        details,
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_has_all_platforms() {
        let d = default_rules();
        for p in ["netease", "kugou", "qqmusic"] {
            assert!(d["platforms"][p]["endpoints"].is_object(), "{p} 缺 endpoints");
        }
    }

    #[test]
    fn merge_only_overrides_given_fields() {
        let patch = r#"{"version":1,"platforms":{"kugou":{"endpoints":{"stream":"https://m.kugou.com/new?hash={hash}"}}}}"#;
        let merged = validate_and_merge(patch).unwrap();
        assert_eq!(
            merged["platforms"]["kugou"]["endpoints"]["stream"].as_str(),
            Some("https://m.kugou.com/new?hash={hash}")
        );
        // 未覆盖的字段还在
        assert!(merged["platforms"]["kugou"]["endpoints"]["search"].is_string());
        assert!(merged["platforms"]["netease"]["endpoints"]["stream"].is_string());
    }

    #[test]
    fn rejects_out_of_whitelist_host() {
        let patch = r#"{"version":1,"platforms":{"kugou":{"endpoints":{"stream":"https://evil.example.com/x?hash={hash}"}}}}"#;
        let err = validate_and_merge(patch).unwrap_err();
        assert!(err.contains("白名单"), "{err}");
    }

    /// 🔴 回归守护：**默认规则里的每个 host 都必须在白名单里**
    ///
    /// 踩过：新增 `streamEapi`（`interface3.music.163.com`）时忘了加白名单，
    /// 结果用户只要一保存规则就被拒 —— 而且报错是「域名不在白名单」，
    /// 看起来像是用户填错了，实际是内置默认自己越界。
    ///
    /// 这条测试把「加默认端点」和「加白名单」绑死，漏一个就红。
    #[test]
    fn every_default_endpoint_host_is_whitelisted() {
        let text = default_rules().to_string();
        let user: Value = serde_json::from_str(&text).unwrap();
        let mut urls = Vec::new();
        collect_urls(&user, &mut urls);
        assert!(!urls.is_empty(), "默认规则里应该有 URL");
        for url in &urls {
            let Some(host) = host_of(url) else { continue };
            assert!(
                ALLOWED_HOSTS.contains(&host.as_str()),
                "默认规则里的 host `{host}` 不在 ALLOWED_HOSTS —— \
                 这会使用户一保存规则就被拒。URL: {url}"
            );
        }
    }

    #[test]
    fn rejects_real_cookie_in_rules() {
        let patch = r#"{"version":1,"platforms":{"netease":{"referer":"https://music.163.com/?MUSIC_U=abcdef123456"}}}"#;
        let err = validate_and_merge(patch).unwrap_err();
        assert!(err.contains("Cookie"), "{err}");
    }

    // ---- 端点诊断（方案 C）

    #[test]
    fn catalog_covers_three_platforms() {
        let cat = endpoint_catalog(&default_rules());
        let platforms: std::collections::HashSet<&str> =
            cat.iter().map(|e| e.platform).collect();
        for p in ["netease", "kugou", "qqmusic"] {
            assert!(platforms.contains(p), "端点清单缺 {p}");
        }
        // 每个平台至少有一个可实测的 search 端点
        for p in ["netease", "kugou", "qqmusic"] {
            assert!(
                cat.iter()
                    .any(|e| e.platform == p && e.kind == EndpointKind::Search),
                "{p} 没有 search 端点"
            );
        }
    }

    #[test]
    fn catalog_marks_overrides() {
        let base = default_rules();
        let cat = endpoint_catalog(&base);
        assert!(
            cat.iter().all(|e| !e.overridden),
            "默认规则下不应有 overridden"
        );
        assert!(
            cat.iter().all(|e| !e.value.is_empty()),
            "每个端点的生效值不该为空"
        );

        // 改一个端点 → 应被标记
        let patched = validate_and_merge(
            r#"{"version":1,"platforms":{"kugou":{"endpoints":{"search":"https://songsearch.kugou.com/v3?keyword={query}"}}}}"#,
        )
        .unwrap();
        let cat2 = endpoint_catalog(&patched);
        let kugou_search = cat2
            .iter()
            .find(|e| e.platform == "kugou" && e.name == "search")
            .unwrap();
        assert!(kugou_search.overridden, "改过的端点应标记 overridden");
        assert!(kugou_search.value.contains("/v3"));
        assert_ne!(kugou_search.value, kugou_search.default_value);
    }

    #[test]
    fn only_search_endpoints_are_testable() {
        let cat = endpoint_catalog(&default_rules());
        for e in &cat {
            assert_eq!(
                e.kind.testable(),
                e.kind == EndpointKind::Search,
                "{} 的可测属性不对",
                e.name
            );
        }
    }

    /// 🔴 实测失败后必须把全局规则恢复原样
    ///
    /// 这条守护的是「测试坏规则不能污染正常运行」—— 一旦恢复失败，
    /// 整个下载模块都会带着坏规则跑，违反「稳定优先」。
    ///
    /// 这里用一份**域名不合法**的规则，`validate_and_merge` 会在
    /// 切换前就拒绝，所以顺便验证「拒绝时不切规则」。
    #[test]
    fn probe_rejects_invalid_without_touching_global() {
        let before = effective();
        let bad = r#"{"version":1,"platforms":{"kugou":{"endpoints":{"search":"https://evil.example.com/x"}}}}"#;
        let err = probe_rules_text(bad, "test").unwrap_err();
        assert!(err.contains("白名单"), "{err}");
        let after = effective();
        assert_eq!(
            before, after,
            "校验失败时不该改动全局规则"
        );
    }

    // ---- 硬编码配置化（4 处）

    /// QQ 的两个模板（vkey sip 兜底 / 封面 URL）必须在默认规则里且可覆盖
    #[test]
    fn qq_templates_present_and_overridable() {
        let d = default_rules();
        let sip = template(&d, "qqmusic", "streamBaseFallback");
        assert!(sip.starts_with("https://"), "sip 兜底模板缺失: {sip:?}");
        let cover = template(&d, "qqmusic", "coverByAlbumMid");
        assert!(cover.contains("{amid}"), "封面模板必须含 {{amid}}: {cover:?}");

        // 覆盖后应生效
        let patched = validate_and_merge(
            r#"{"version":1,"platforms":{"qqmusic":{"templates":{"coverByAlbumMid":"https://y.gtimg.cn/x/{amid}.webp"}}}}"#,
        )
        .unwrap();
        assert_eq!(
            template(&patched, "qqmusic", "coverByAlbumMid"),
            "https://y.gtimg.cn/x/{amid}.webp"
        );
        let filled = fill(&template(&patched, "qqmusic", "coverByAlbumMid"), &[("amid", "ABC")]);
        assert_eq!(filled, "https://y.gtimg.cn/x/ABC.webp");
    }

    /// 全局 UA 必须能从规则读，且缺省回退内置
    #[test]
    fn network_ua_from_rules() {
        let d = default_rules();
        let ua = network_field(&d, "userAgent");
        assert!(ua.contains("Mozilla"), "UA 缺失: {ua:?}");
        assert!(!network_field(&d, "userAgentMobile").is_empty());

        // 未知字段 → 空串（不是 panic）
        assert_eq!(network_field(&d, "noSuchField"), "");

        // 覆盖后生效
        let patched = validate_and_merge(
            r#"{"version":1,"network":{"userAgent":"TestAgent/1.0"}}"#,
        )
        .unwrap();
        assert_eq!(network_field(&patched, "userAgent"), "TestAgent/1.0");
    }

    /// 模板里的域名也必须过白名单（防止模板变成白名单后门）
    #[test]
    fn template_host_checked_against_whitelist() {
        let bad = r#"{"version":1,"platforms":{"qqmusic":{"templates":{"coverByAlbumMid":"https://evil.example.com/{amid}.jpg"}}}}"#;
        let err = validate_and_merge(bad).unwrap_err();
        assert!(err.contains("白名单"), "模板域名也必须校验: {err}");
    }

    #[test]
    fn fill_replaces_known_placeholders() {
        assert_eq!(
            fill("https://x.test/?q={query}&id={id}", &[("query", "晴天"), ("id", "42")]),
            "https://x.test/?q=晴天&id=42"
        );
    }

    #[test]
    fn quality_thresholds_from_rules() {
        let d = default_rules();
        assert_eq!(quality_from_bitrate(&d, "kugou", 926, false), crate::download::types::Quality::Lossless);
        assert_eq!(quality_from_bitrate(&d, "kugou", 320, false), crate::download::types::Quality::High);
        assert_eq!(quality_from_bitrate(&d, "kugou", 128, false), crate::download::types::Quality::Standard);
    }
}
