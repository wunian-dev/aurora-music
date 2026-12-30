//! HTTP 传输层。
//!
//! 只做三件事，别往里塞业务：
//! 1. 统一 UA / Referer / 超时 / 重定向策略（各平台要求不同，靠参数注入）
//! 2. Range 断点续传：支持 206 就接着写，不支持就从头来
//! 3. 流式回调进度，并提供网络错误分类（决定要不要重试）

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::StatusCode;

/// 默认桌面 UA。
///
/// 🔴 保留 `pub const` 是为了**不破坏现有调用点**（有几十处直接引用
/// `UA_PC`）。真正的值以规则为准 —— 需要跟随规则时用 `ua_pc()`。
pub const UA_PC: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";
pub const UA_MOBILE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 14_0 like Mac OS X) AppleWebKit/605.1.15";

/// 从规则读桌面 UA（可随规则热更新）。
///
/// 每次调用都读一次 RwLock —— 只在「建连接」时用，不在每块数据上用，
/// 开销可忽略。返回 `String` 而不是 `&str` 是因为规则值在运行时可变。
pub fn ua_pc() -> String {
    let v = crate::download::rules::with_rules(|r| {
        crate::download::rules::network_field(r, "userAgent")
    });
    if v.is_empty() {
        UA_PC.to_string()
    } else {
        v
    }
}

/// 下载/抓取用的 UA：传了 stream.ua 就用它（自定义音源脚本可指定），否则走全局 UA_PC。
pub fn effective_ua(custom: &str) -> String {
    if custom.trim().is_empty() {
        // 与 client() 默认请求头一致走规则热更 UA（规则缺失时 ua_pc() 内部回退常量 UA_PC）
        ua_pc()
    } else {
        custom.to_string()
    }
}

/// 网络失败分类：只有「可能自己好」的才值得重试。
#[derive(Debug, Clone)]
pub enum NetError {
    /// 连接/超时/断流 —— 可重试
    Transient(String),
    /// 4xx（除 408/429）—— 重试也没用，通常是链接过期
    Expired(String),
    /// 5xx —— 服务端抖了，可重试
    Server(String),
    /// 本地磁盘问题 —— 重试无意义
    Local(String),
}

impl NetError {
    pub fn retryable(&self) -> bool {
        matches!(self, NetError::Transient(_) | NetError::Server(_))
    }

    pub fn message(&self) -> String {
        match self {
            NetError::Transient(s) | NetError::Expired(s) | NetError::Server(s) | NetError::Local(s) => {
                s.clone()
            }
        }
    }

    /// 链接过期（需要 adapter 刷新地址）而不是简单重试
    pub fn needs_refresh(&self) -> bool {
        matches!(self, NetError::Expired(_))
    }
}

/// 全局共享的 API / 解析用 Client 池（源码实证：reqwest blocking 每次 build 都会 spawn 一条独立
/// Tokio 事件循环线程与独立连接池，频繁新建既丢 Keep-Alive 又浪费线程；Client::clone 仅增 Arc 引用计数）。
static SHARED_API_CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
/// 音频流下载专用共享池：连接 10s 超时 + **单次 read 空闲 20s 超时**（无整段下载时长上限，
/// 慢网大无损持续有数据就能一直下完；半开/断流 20s 即解脱重试，暂停/取消响应也不再卡满 60s）。
static SHARED_DL_CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
/// 封面小文件专用共享池（8s 超时 / 5s 连接）。
static SHARED_COVER_CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();

/// API / 解析 / 刷新链接共享客户端（复用底层连接池与 runtime 线程，返回轻量 Arc clone）。
pub fn client() -> Result<Client, NetError> {
    if let Some(c) = SHARED_API_CLIENT.get() {
        return Ok(c.clone());
    }
    let c = build_client(60, 10, 16)?;
    Ok(SHARED_API_CLIENT.get_or_init(|| c.clone()).clone())
}

/// 音频流传输专用共享客户端（读空闲超时 20s，无整段总时长限制，跨任务复用 TCP Keep-Alive）。
pub fn download_client() -> Result<Client, NetError> {
    if let Some(c) = SHARED_DL_CLIENT.get() {
        return Ok(c.clone());
    }
    let c = build_client(20, 10, 8)?;
    Ok(SHARED_DL_CLIENT.get_or_init(|| c.clone()).clone())
}

/// 封面拉取共享客户端（8s 短超时）。
pub fn cover_client() -> Result<Client, NetError> {
    if let Some(c) = SHARED_COVER_CLIENT.get() {
        return Ok(c.clone());
    }
    let c = build_client(8, 5, 8)?;
    Ok(SHARED_COVER_CLIENT.get_or_init(|| c.clone()).clone())
}

fn build_client(read_timeout_secs: u64, connect_secs: u64, pool_per_host: usize) -> Result<Client, NetError> {
    Client::builder()
        .timeout(Duration::from_secs(read_timeout_secs.max(1)))
        .connect_timeout(Duration::from_secs(connect_secs.max(1)))
        .pool_max_idle_per_host(pool_per_host)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .user_agent(ua_pc())
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|e| NetError::Transient(format!("网络客户端初始化失败: {e}")))
}

/// 自定义超时的 HTTP 客户端（非共享池，留给有特殊超时配置的独立场景）。
#[allow(dead_code)]
pub fn client_with_timeout(timeout_secs: u64, connect_secs: u64) -> Result<Client, NetError> {
    build_client(timeout_secs, connect_secs, 8)
}

fn classify(status: StatusCode) -> Option<NetError> {
    if status.is_success() {
        return None;
    }
    let msg = format!("服务器返回 {status}");
    if status == StatusCode::REQUEST_TIMEOUT || status == StatusCode::TOO_MANY_REQUESTS {
        Some(NetError::Transient(msg))
    } else if status.is_server_error() {
        Some(NetError::Server(msg))
    } else {
        Some(NetError::Expired(msg))
    }
}

/// 一次传输的结果
pub struct TransferOutcome {
    pub bytes: u64,
    /// 服务端是否给了 Range（206），false 表示本次是从 0 重来的
    pub resumed: bool,
    pub content_type: String,
}

/// 解析 `Content-Range: bytes start-end/total`（total 可为 `*`）。
fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let s = v.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = s.split_once('/')?;
    let (start_str, _) = range_part.split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let total = total_part.trim().parse::<u64>().ok().filter(|t| *t > 0);
    Some((start, total))
}

pub fn download_to_file_with_ua(
    client: &Client,
    url: &str,
    referer: &str,
    ua: &str,
    tmp_path: &Path,
    mut on_progress: impl FnMut(u64, u64),
    mut cancelled: impl FnMut() -> bool,
) -> Result<TransferOutcome, NetError> {
    let orig_offset = std::fs::metadata(tmp_path).map(|m| m.len()).unwrap_or(0);
    let send_req = |range_from: Option<u64>| -> Result<Response, NetError> {
        let mut req = client.get(url).header("User-Agent", effective_ua(ua));
        if !referer.is_empty() {
            req = req.header("Referer", referer);
        }
        if let Some(off) = range_from.filter(|o| *o > 0) {
            req = req.header("Range", format!("bytes={off}-"));
        }
        req.send()
            .map_err(|e| NetError::Transient(format!("请求失败: {e}")))
    };

    let mut offset = orig_offset;
    let mut resp: Response = send_req(if offset > 0 { Some(offset) } else { None })?;

    // 416：本地偏移超出服务端文件长度 → 丢掉旧 .part 从头下
    if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 {
        drop(resp);
        offset = 0;
        resp = send_req(None)?;
    }

    if let Some(err) = classify(resp.status()) {
        return Err(err);
    }

    let mut resumed = resp.status() == StatusCode::PARTIAL_CONTENT && offset > 0;
    if resumed {
        // 🔴 校验 206 的起点必须正好等于本地偏移，且能读得出起点：
        //    否则直接把响应体 append 到旧 .part 后面就会拼出损坏文件。
        let start_ok = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range)
            .map(|(s, _)| s == offset)
            .unwrap_or(false);
        if !start_ok {
            resp = send_req(None)?;
            if let Some(err) = classify(resp.status()) {
                return Err(err);
            }
            resumed = false;
            offset = 0;
        }
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let range_total = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range)
        .and_then(|(_, t)| t);

    // 总大小：优先 Content-Range 的完整长度，其次 content_length 推算；chunked 未知时为 0
    let remaining = resp.content_length().unwrap_or(0);
    let total = range_total.unwrap_or_else(|| {
        if resumed {
            if remaining > 0 {
                offset + remaining
            } else {
                0
            }
        } else {
            remaining
        }
    });

    let start = if resumed { offset } else { 0 };
    let mut file = if resumed {
        let mut f = OpenOptions::new()
            .append(true)
            .open(tmp_path)
            .map_err(|e| NetError::Local(format!("打开临时文件失败: {e}")))?;
        f.seek(SeekFrom::End(0))
            .map_err(|e| NetError::Local(format!("定位临时文件失败: {e}")))?;
        f
    } else {
        // 不认 Range 就从零开始，别把两段拼一起
        File::create(tmp_path).map_err(|e| NetError::Local(format!("创建临时文件失败: {e}")))?
    };

    let mut written = start;
    let mut buf = vec![0u8; 64 * 1024];
    on_progress(written, total);

    loop {
        if cancelled() {
            let _ = file.flush();
            return Err(NetError::Transient("传输已中断（暂停/取消）".into()));
        }
        let n = match resp.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                file.write_all(&buf[..n])
                    .map_err(|e| NetError::Local(format!("写入失败: {e}")))?;
                n
            }
            Err(e) => {
                let _ = file.flush();
                return Err(NetError::Transient(format!("下载中断: {e}")));
            }
        };
        written += n as u64;
        on_progress(written, total.max(written));
    }
    file.flush()
        .map_err(|e| NetError::Local(format!("flush 失败: {e}")))?;
    Ok(TransferOutcome {
        bytes: written,
        resumed,
        content_type,
    })
}

/// 小文件一次性取回（歌词、封面），带 Referer。限制最大字节数防爆内存。
pub fn fetch_bytes(
    client: &Client,
    url: &str,
    referer: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, NetError> {
    fetch_bytes_with_ua(client, url, referer, "", max_bytes)
}

pub fn fetch_bytes_with_ua(
    client: &Client,
    url: &str,
    referer: &str,
    ua: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, NetError> {
    let mut req = client.get(url).header("User-Agent", effective_ua(ua));
    if !referer.is_empty() {
        req = req.header("Referer", referer);
    }
    let resp = req.send().map_err(|e| NetError::Transient(format!("请求失败: {e}")))?;
    if let Some(err) = classify(resp.status()) {
        return Err(err);
    }
    let mut buf = Vec::new();
    let mut limited = resp.take(max_bytes as u64 + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| NetError::Transient(format!("读取失败: {e}")))?;
    if buf.len() > max_bytes {
        return Err(NetError::Local(format!("响应超过 {} 字节上限", max_bytes)));
    }
    Ok(buf)
}

#[allow(dead_code)]
pub fn fetch_text(client: &Client, url: &str, referer: &str) -> Result<String, NetError> {
    let bytes = fetch_bytes(client, url, referer, 4 * 1024 * 1024)?;
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

pub fn fetch_json(client: &Client, url: &str, referer: &str) -> Result<serde_json::Value, NetError> {
    let bytes = fetch_bytes(client, url, referer, 8 * 1024 * 1024)?;
    serde_json::from_slice(&bytes).map_err(|e| NetError::Transient(format!("JSON 解析失败: {e}")))
}

/// 带自定义 UA 的 JSON 拉取（咪咕等移动端接口需要 iPhone UA）
pub fn fetch_json_with_ua(
    client: &Client,
    url: &str,
    referer: &str,
    ua: &str,
) -> Result<serde_json::Value, NetError> {
    let bytes = fetch_bytes_with_ua(client, url, referer, ua, 8 * 1024 * 1024)?;
    serde_json::from_slice(&bytes).map_err(|e| NetError::Transient(format!("JSON 解析失败: {e}")))
}

/// 跟随重定向取最终 URL（短链解析用）
pub fn follow(client: &Client, url: &str, referer: &str) -> String {
    let mut req = client.get(url);
    if !referer.is_empty() {
        req = req.header("Referer", referer);
    }
    req.send()
        .map(|r| r.url().to_string())
        .unwrap_or_else(|_| url.to_string())
}

/// 由 Content-Type 猜图片 mime；拿不到就按扩展名推，最后兜底 jpeg。
pub fn sniff_image_mime(content_type: &str, url_or_path: &str) -> String {
    let ct = content_type.to_ascii_lowercase();
    if ct.starts_with("image/") {
        return ct.split(';').next().unwrap_or("image/jpeg").trim().to_string();
    }
    let p = url_or_path.to_ascii_lowercase();
    if p.ends_with(".png") {
        "image/png".into()
    } else if p.ends_with(".webp") {
        "image/webp".into()
    } else if p.ends_with(".gif") {
        "image/gif".into()
    } else if p.ends_with(".bmp") {
        "image/bmp".into()
    } else {
        "image/jpeg".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_classes() {
        assert!(classify(StatusCode::OK).is_none());
        assert!(matches!(
            classify(StatusCode::NOT_FOUND),
            Some(NetError::Expired(_))
        ));
        assert!(classify(StatusCode::BAD_GATEWAY).unwrap().retryable());
        assert!(matches!(
            classify(StatusCode::TOO_MANY_REQUESTS),
            Some(NetError::Transient(_))
        ));
    }

    #[test]
    fn mime_sniffing() {
        assert_eq!(sniff_image_mime("image/png; charset=x", "a"), "image/png");
        assert_eq!(sniff_image_mime("", "https://a/b.webp"), "image/webp");
        assert_eq!(sniff_image_mime("", "https://a/b"), "image/jpeg");
    }

    #[test]
    fn parses_content_range_forms() {
        assert_eq!(parse_content_range("bytes 10-99/100"), Some((10, Some(100))));
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, None)));
        assert_eq!(parse_content_range("garbage"), None);
    }

    fn spawn_http_server(responses: Vec<(u16, &'static str, Vec<u8>)>) -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for (code, extra_headers, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let reason = if code == 200 { "OK" } else { "ERR" };
                let head = format!(
                    "HTTP/1.1 {code} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        format!("http://{addr}/test.bin")
    }

    fn test_client() -> Client {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
    }

    #[test]
    fn content_range_mismatch_restarts_from_zero() {
        let dir = std::env::temp_dir().join(format!("aurora_http_range_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("x.part");
        std::fs::write(&tmp, b"JUNK").unwrap(); // offset = 4

        // 第一次回 206 但 Content-Range 起点是 0（不等于 4）→ 客户端必须放弃追加，重发不带 Range 的请求
        let url = spawn_http_server(vec![
            (206, "Content-Range: bytes 0-5/20\r\n", b"012345".to_vec()),
            (200, "", b"0123456789".to_vec()),
        ]);
        let out = download_to_file_with_ua(&test_client(), &url, "", "", &tmp, |_, _| {}, || false)
            .expect("重下应成功");
        assert!(!out.resumed);
        assert_eq!(std::fs::read(&tmp).unwrap(), b"0123456789");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_client_reads_idle_timeout_not_total_duration() {
        use std::io::Write;
        // 本地服务：先发头，再分 4 段每隔 350ms 吐 512 字节（总耗时 ~1.4s 远超单块间隔，但持续有数据）
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 512];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let body_len = 512 * 4;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n"
                );
                if stream.write_all(head.as_bytes()).is_err() {
                    return;
                }
                for i in 0..4 {
                    std::thread::sleep(std::time::Duration::from_millis(350));
                    let chunk = vec![(b'a' + i) as u8; 512];
                    if stream.write_all(&chunk).is_err() {
                        return;
                    }
                    let _ = stream.flush();
                }
            }
        });

        let dl_client = download_client().expect("共享下载连接池可用");
        let dir = std::env::temp_dir().join(format!("aurora_dl_pool_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let tmp = dir.join("slow.part");
        let t0 = std::time::Instant::now();
        let out = download_to_file_with_ua(
            &dl_client,
            &format!("http://{addr}/slow.bin"),
            "",
            "",
            &tmp,
            |_, _| {},
            || false,
        )
        .expect("持续有数据的慢速流不应被总超时掐断");
        assert_eq!(out.bytes, 2048);
        assert!(t0.elapsed() >= std::time::Duration::from_millis(1300), "应确实跨过了多段慢速供流");
        assert_eq!(std::fs::read(&tmp).unwrap().len(), 2048);
        // 再次取 download_client / client / cover_client 均成功（共享池复用）
        assert!(download_client().is_ok() && client().is_ok() && cover_client().is_ok());
        assert!(!effective_ua("").is_empty());
        assert_eq!(effective_ua("Custom/1.0"), "Custom/1.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn range_416_recovers_full_download() {
        let dir = std::env::temp_dir().join(format!("aurora_http_416_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("x.part");
        std::fs::write(&tmp, b"TOO-LONG-PART").unwrap();

        let url = spawn_http_server(vec![
            (416, "", Vec::new()),
            (200, "", b"fresh-body".to_vec()),
        ]);
        let out = download_to_file_with_ua(&test_client(), &url, "", "", &tmp, |_, _| {}, || false)
            .expect("416 后重下应成功");
        assert!(!out.resumed);
        assert_eq!(std::fs::read(&tmp).unwrap(), b"fresh-body");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 查询串编码（只保留 RFC3986 unreserved，其余全部 %XX）。
///
/// 不引 `urlencoding` crate：这里只需要一个函数，而且必须对中文按键
/// 逐个字节编码（`bytes()` 而不是 `chars()`），否则多字节字符会被拆错。
pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod encode_tests {
    use super::urlencode;

    #[test]
    fn encodes_chinese_and_spaces() {
        assert_eq!(urlencode("周杰伦"), "%E5%91%A8%E6%9D%B0%E4%BC%A6");
        assert_eq!(urlencode("a b"), "a%20b");
        assert_eq!(urlencode("abc-_.~"), "abc-_.~");
    }
}
