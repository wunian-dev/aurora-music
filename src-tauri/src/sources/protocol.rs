//! 自定义音源协议校验（洛雪 lx-music「自定义源」协议的服务端口径）。
//!
//! 与洛雪 `renderer/preload.js` 的校验逐条对齐：
//! - `musicUrl` 返回：string、≤2048、匹配 `/^https?:/`
//! - `pic` 返回：同 musicUrl
//! - `lyric` 返回：`lyric` 必为 string 且 ≤51200；`tlyric/rlyric` < 5120；`lxlyric` < 8192
//! - 宿主超时 20s（`Cancel request`）
//!
//! 这里不执行脚本，只做「宿主侧校验」——沙箱交给 WebView 的 iframe 跑。

use serde_json::{json, Value};

/// 宿主等待一次 `request` 的超时（与洛雪 20000ms 一致）
pub const REQUEST_TIMEOUT_MS: u64 = 20_000;

/// 校验 `musicUrl` / `pic` 的返回值
pub fn validate_url(resp: &Value) -> Result<String, String> {
    let url = resp.as_str().ok_or_else(|| "返回结果不是 URL 字符串".to_string())?;
    if url.is_empty() || url.len() > 2048 || url.chars().any(|c| c.is_control()) {
        return Err("URL 为空、超长或含控制字符".into());
    }
    let u = reqwest::Url::parse(url).map_err(|e| format!("URL 解析失败: {e}"))?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return Err("URL 只允许 http/https".into());
    }
    if u.host_str().unwrap_or("").is_empty() || !u.username().is_empty() {
        return Err("URL 缺少合法主机或含凭据".into());
    }
    Ok(url.to_string())
}
/// 校验 `lyric` 的返回值，按洛雪规则修剪
pub fn validate_lyric(resp: &Value) -> Result<Value, String> {
    let obj = resp.as_object().ok_or_else(|| "failed".to_string())?;
    let lyric = obj
        .get("lyric")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "failed".to_string())?;
    if lyric.chars().count() > 51200 {
        return Err("failed".into());
    }
    let small = |key: &str, max: usize| -> Value {
        obj.get(key)
            .and_then(|v| v.as_str())
            .filter(|s| s.chars().count() < max)
            .map(|s| json!(s))
            .unwrap_or(Value::Null)
    };
    Ok(json!({
        "lyric": lyric,
        "tlyric": small("tlyric", 5120),
        "rlyric": small("rlyric", 5120),
        "lxlyric": small("lxlyric", 8192),
    }))
}

/// 校验宿主 → 脚本的请求参数（只允许白名单内 source / action / quality）。
pub fn validate_request(source: &str, action: &str, info: &Value) -> Result<(), String> {
    if !crate::sources::ALL_SOURCES.contains(&source) {
        return Err(format!("未知音源: {source}"));
    }
    let allowed_actions: &[&str] = if source == "local" {
        &["musicUrl", "lyric", "pic"]
    } else {
        &["musicUrl"]
    };
    if !allowed_actions.contains(&action) {
        return Err(format!("该音源不支持的动作: {action}"));
    }
    if action == "musicUrl" && source != "local" {
        let ty = info.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(ty, "128k" | "320k" | "flac" | "flac24bit") {
            return Err(format!("非法音质: {ty}"));
        }
    }
    if !info.get("musicInfo").map(|v| v.is_object()).unwrap_or(false) {
        return Err("缺少 musicInfo".into());
    }
    Ok(())
}

/// 把内部 `Quality` 映射到洛雪协议的音质串（降级链用）
pub fn quality_to_lx(q: crate::download::Quality) -> &'static str {
    use crate::download::Quality;
    match q {
        Quality::Master | Quality::Lossless => "flac",
        Quality::High => "320k",
        Quality::Standard | Quality::Low => "128k",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_rules() {
        assert_eq!(validate_url(&json!("https://a/b")).unwrap(), "https://a/b");
        assert!(validate_url(&json!("ftp://a")).is_err());
        assert!(validate_url(&json!(123)).is_err());
        assert!(validate_url(&json!(format!("https://{}", "a".repeat(2048)))).is_err());
    }

    #[test]
    fn lyric_rules() {
        let ok = validate_lyric(&json!({ "lyric": "[00:00]a", "tlyric": "x", "rlyric": 1 }));
        let v = ok.unwrap();
        assert_eq!(v["lyric"], "[00:00]a");
        assert_eq!(v["tlyric"], "x");
        assert!(v["rlyric"].is_null());
        assert!(v["lxlyric"].is_null());
        assert!(validate_lyric(&json!({ "lyric": 1 })).is_err());
        assert!(validate_lyric(&json!({ "tlyric": "x" })).is_err());
    }

    #[test]
    fn request_rules() {
        let info = json!({ "type": "320k", "musicInfo": { "songmid": "1" } });
        assert!(validate_request("kw", "musicUrl", &info).is_ok());
        assert!(validate_request("kw", "lyric", &info).is_err());
        assert!(validate_request("local", "pic", &json!({"musicInfo": {}})).is_ok());
        assert!(validate_request("xx", "musicUrl", &info).is_err());
        assert!(validate_request("kw", "musicUrl", &json!({"type": "hires", "musicInfo": {}})).is_err());
    }
}
