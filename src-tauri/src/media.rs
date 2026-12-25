//! 自定义 `media://` 协议：把本地媒体流给 WebView，支持 HTTP Range 与受限 CORS。
//!
//! 安全边界（2026-12-25 收紧）：
//! 1. **目录范围**：只允许访问数据目录（含开场音效与缓存）、下载目录、导入目录，
//!    以及曲库歌曲自身与其同目录歌词/封面。磁盘上任意路径不再可读。
//! 2. **Origin 白名单**：带 `Origin` 的请求只接受 Tauri 主窗与本地 dev 源；
//!    `Origin: null`（自定义音源沙箱 iframe 的 opaque origin）一律 403，
//!    且所有响应都不再回 `Access-Control-Allow-Origin: *`，杜绝跨源 fetch 读取。
//! 3. 仅允许 `main` WebView 使用本协议（在 `lib.rs` 注册处校验）。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use tauri::http::{header, Request, Response, StatusCode};

use crate::state::{path_key, AppState};

/// 单次响应最大字节数：超大文件分段传输，避免内存峰值
const MAX_CHUNK: u64 = 24 * 1024 * 1024;

pub fn base_url() -> &'static str {
    if cfg!(target_os = "windows") {
        "http://media.localhost/"
    } else {
        "media://localhost/"
    }
}

pub fn media_url(path: &str) -> String {
    let encoded = utf8_percent_encode(path, NON_ALPHANUMERIC).to_string();
    format!("{}?p={}", base_url(), encoded)
}

fn mime_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/ogg",
        "m4a" | "m4r" | "aac" | "mp4" => "audio/mp4",
        "lrc" | "srt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn allowed_ext(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    matches!(
        ext.as_str(),
        "mp3" | "wav" | "flac" | "ogg" | "oga" | "opus" | "m4a" | "m4r" | "aac" | "mp4"
            | "lrc" | "srt" | "jpg" | "jpeg" | "png" | "webp"
    )
}

fn err_response(code: StatusCode, msg: &str) -> Response<Vec<u8>> {
    // 错误响应一律不带 CORS 头，跨源 fetch 连错误体都读不到
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(msg.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

pub fn forbidden_window_response() -> Response<Vec<u8>> {
    err_response(StatusCode::FORBIDDEN, "window not allowed")
}

fn query_path(request: &Request<Vec<u8>>) -> Option<PathBuf> {
    let query = request.uri().query()?;
    let raw = query.split('&').find_map(|kv| kv.strip_prefix("p="))?;
    let decoded = percent_decode_str(raw).decode_utf8().ok()?.to_string();
    Some(PathBuf::from(decoded))
}

fn origin_allowed(origin: Option<&str>) -> bool {
    match origin {
        // 简单 GET（如不带 crossorigin 的媒体标签）不带 Origin 头
        None | Some("") => true,
        Some(o) => matches!(
            o,
            "http://tauri.localhost"
                | "https://tauri.localhost"
                | "http://localhost:1420"
                | "http://127.0.0.1:1420"
        ),
    }
}

fn cors_origin(request: &Request<Vec<u8>>) -> Option<String> {
    let o = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())?;
    if origin_allowed(Some(o)) {
        Some(o.to_string())
    } else {
        None
    }
}

fn canonical(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok()
}

/// 判断 `canon`（已 canonicalize）是否在给定根目录（已 canonicalize）之内。
fn under_roots(canon: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|r| canon.starts_with(r))
}

fn path_allowed_for_state(path: &Path, state: &AppState) -> bool {
    // 先拿当前库快照里的歌曲/歌词路径（克隆出字符串，避免持锁做磁盘 canonicalize）
    let file_paths: Vec<String> = state.read(|d| {
        let mut v = Vec::new();
        for s in &d.songs {
            if !s.filepath.is_empty() {
                v.push(s.filepath.clone());
            }
            if !s.lrc_path.is_empty() {
                v.push(s.lrc_path.clone());
            }
        }
        v
    });

    let canon = match canonical(path) {
        Some(c) => c,
        None => return false,
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(r) = canonical(&state.dir) {
        roots.push(r);
    }
    let dir_setting = state.get_str("downloadDir", "");
    if !dir_setting.trim().is_empty() {
        if let Some(r) = canonical(Path::new(dir_setting.trim())) {
            roots.push(r);
        }
    }
    let dl_dir = state.downloads.settings().save_dir;
    if !dl_dir.trim().is_empty() {
        if let Some(r) = canonical(Path::new(dl_dir.trim())) {
            roots.push(r);
        }
    }
    if let Some(folders) = state.get_setting("importedFolders").and_then(|v| {
        v.as_array().map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect::<Vec<_>>()
        })
    }) {
        for f in folders {
            if let Some(r) = canonical(Path::new(&f)) {
                roots.push(r);
            }
        }
    }
    if under_roots(&canon, &roots) {
        return true;
    }

    // 精确文件（库内歌曲/歌词）与歌曲同目录（只读其歌词/封面扩展名）
    let canon_key = path_key(&canon.to_string_lossy());
    let mut parent_dirs: Vec<PathBuf> = Vec::new();
    for p in &file_paths {
        if let Some(cp) = canonical(Path::new(p)) {
            if path_key(&cp.to_string_lossy()) == canon_key {
                return true;
            }
            if let Some(parent) = cp.parent() {
                // 歌曲恰好在盘符根目录时，不把整个盘符放开
                if parent.parent().is_some() {
                    parent_dirs.push(parent.to_path_buf());
                }
            }
        }
    }
    under_roots(&canon, &parent_dirs)
}

fn parse_range(value: &str, total: u64) -> Option<(u64, u64)> {
    // 只支持单段 `bytes=start-end`（Chromium 音频播放的实际请求形态）
    let spec = value.strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    if a.trim().is_empty() {
        // 后缀区间 `bytes=-N`：最后 N 字节（注意 end 必须是 total-1）
        let n: u64 = b.trim().parse().ok()?;
        if n == 0 || total == 0 {
            return None;
        }
        let n = n.min(total);
        return Some((total - n, total - 1));
    }
    let start: u64 = a.trim().parse().ok()?;
    let end: u64 = if b.trim().is_empty() {
        total.saturating_sub(1)
    } else {
        b.trim().parse::<u64>().ok()?.min(total.saturating_sub(1))
    };
    if start > end || start >= total {
        return None;
    }
    Some((start, end))
}

pub fn handle(request: &Request<Vec<u8>>, state: &AppState) -> Response<Vec<u8>> {
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok());
    if !origin_allowed(origin) {
        crate::logger::log(&format!("[media] 拒绝非法 Origin: {}", origin.unwrap_or("")));
        return err_response(StatusCode::FORBIDDEN, "origin not allowed");
    }
    let acao = cors_origin(request);

    if request.method() == "OPTIONS" {
        let mut b = Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS")
            .header(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                "range, content-type, accept",
            )
            .header(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                "Content-Range, Content-Length, Accept-Ranges",
            )
            .header(header::VARY, "Origin");
        if let Some(o) = &acao {
            b = b.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, o.as_str());
        }
        return b.body(Vec::new()).unwrap_or_else(|_| Response::new(Vec::new()));
    }

    let path = match query_path(request) {
        Some(p) => p,
        None => return err_response(StatusCode::BAD_REQUEST, "missing path"),
    };
    if !allowed_ext(&path) {
        crate::logger::log(&format!("[media] 拒绝非法类型: {}", path.display()));
        return err_response(StatusCode::FORBIDDEN, "unsupported file type");
    }
    if !path_allowed_for_state(&path, state) {
        crate::logger::log(&format!("[media] 拒绝越界路径: {}", path.display()));
        return err_response(StatusCode::FORBIDDEN, "path outside allowed roots");
    }
    serve(request, &path, acao.as_deref())
}

fn serve(
    request: &Request<Vec<u8>>,
    path: &Path,
    acao: Option<&str>,
) -> Response<Vec<u8>> {
    let meta = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        _ => {
            crate::logger::log(&format!("[media] 文件不存在: {}", path.display()));
            return err_response(StatusCode::NOT_FOUND, "file not found");
        }
    };
    let total = meta.len();
    if total == 0 {
        return err_response(StatusCode::NOT_FOUND, "empty file");
    }

    let range_header = request
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let (start, mut end, mut partial) = match range_header.as_deref() {
        Some(v) => match parse_range(v, total) {
            Some((s, e)) => (s, e, true),
            None => return err_response(StatusCode::RANGE_NOT_SATISFIABLE, "bad range"),
        },
        None => (0, total - 1, false),
    };
    // 无 Range 头但文件过大时，也要转成 206 分段，否则 Content-Length 会与实际 body 不符
    if end - start + 1 > MAX_CHUNK {
        end = start + MAX_CHUNK - 1;
        partial = true;
    }
    let len = end - start + 1;

    let mut buf = vec![0u8; len as usize];
    let read_ok = File::open(path)
        .and_then(|mut f| {
            f.seek(SeekFrom::Start(start))?;
            f.read_exact(&mut buf)?;
            Ok(())
        })
        .is_ok();
    if !read_ok {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "read failed");
    }

    let mut builder = Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, mime_for(path))
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "range, content-type, accept")
        .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS")
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Range, Content-Length, Accept-Ranges",
        )
        .header(header::VARY, "Origin")
        .header("Cross-Origin-Resource-Policy", "cross-origin")
        .header(header::CACHE_CONTROL, "no-store");

    if let Some(o) = acao {
        builder = builder.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
    }

    if partial {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", start, end, total),
        );
    }

    builder
        .body(buf)
        .unwrap_or_else(|_| err_response(StatusCode::INTERNAL_SERVER_ERROR, "build failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("aurora_media_{tag}_{}_{}", std::process::id(), n));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn temp_file_in(dir: &Path, name: &str, bytes: usize) -> PathBuf {
        let path = dir.join(name);
        let mut f = File::create(&path).unwrap();
        f.write_all(&vec![7u8; bytes]).unwrap();
        path
    }

    fn request_for(path: &Path, range: Option<&str>, origin: Option<&str>) -> Request<Vec<u8>> {
        let uri = media_url(&path.to_string_lossy());
        let mut builder = Request::builder().method("GET").uri(uri);
        if let Some(r) = range {
            builder = builder.header(header::RANGE, r);
        }
        if let Some(o) = origin {
            builder = builder.header(header::ORIGIN, o);
        }
        builder.body(Vec::new()).unwrap()
    }

    #[test]
    fn parses_range_forms() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=0-99999", 1000), Some((0, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("garbage", 1000), None);
    }

    #[test]
    fn serves_partial_content_with_matching_origin() {
        let d = temp_dir("cors");
        let path = temp_file_in(&d, "a.mp3", 4096);
        let req = request_for(&path, Some("bytes=0-1023"), Some("http://tauri.localhost"));
        let resp = serve(&req, &path, cors_origin(&req).as_deref());
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(resp.body().len(), 1024);
        assert_eq!(
            resp.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 0-1023/4096"
        );
        assert_eq!(
            resp.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
            "http://tauri.localhost"
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn sandbox_null_origin_rejected_without_cors() {
        let d = temp_dir("null_origin");
        let path = temp_file_in(&d, "a.mp3", 2048);
        let req = request_for(&path, None, Some("null"));
        let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
        assert!(!origin_allowed(origin));
        let req_evil = request_for(&path, None, Some("https://evil.example"));
        let o2 = req_evil.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
        assert!(!origin_allowed(o2));
        // 非 origin 请求（普通媒体加载）正常可读且不返回通配 ACAO
        let req_plain = request_for(&path, None, None);
        let resp = serve(&req_plain, &path, None);
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn rejects_unknown_extension_and_missing_file() {
        let d = temp_dir("ext");
        let txt = temp_file_in(&d, "a.txt", 10);
        assert!(!allowed_ext(&txt));
        let missing = d.join("missing.mp3");
        let req = request_for(&missing, None, None);
        assert_eq!(serve(&req, &missing, None).status(), StatusCode::NOT_FOUND);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn clamps_oversized_chunk_to_partial() {
        let d = temp_dir("big");
        let path = temp_file_in(&d, "big.mp3", (MAX_CHUNK + 1024) as usize);
        let req = request_for(&path, Some("bytes=0-"), None);
        let resp = serve(&req, &path, None);
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(resp.body().len() as u64, MAX_CHUNK);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn path_roots_check_blocks_sibling_escape() {
        let base = temp_dir("roots");
        let inside = base.join("allowed");
        std::fs::create_dir_all(&inside).unwrap();
        let secret = base.join("secret.mp3");
        std::fs::write(&secret, b"x").unwrap();
        let ok_file = inside.join("ok.mp3");
        std::fs::write(&ok_file, b"x").unwrap();

        let canon_secret = canonical(&secret).unwrap();
        let roots = vec![canonical(&inside).unwrap()];
        assert!(!under_roots(&canon_secret, &roots));
        assert!(under_roots(&canonical(&ok_file).unwrap(), &roots));
        let _ = std::fs::remove_dir_all(base);
    }
}
