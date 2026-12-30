//! 脚本执行桥：Rust 宿主的 `sources_http` / `sources_crypto` 命令，供沙箱 iframe 里的
//! `lx.request` 与 `lx.utils.*` 走 Rust 实现（避开 WebView CORS、统一 UA/超时）。
//!
//! 安全口径：
//! - `sources_http` 只放行 http/https；单次响应上限 8MB；超时钳制 60s。
//! - 防 SSRF：拒绝回环 / 内网 / 链路本地 / CGNAT / 保留地址（含 IPv4-mapped IPv6），
//!   重定向目标每次复查，拒绝脚本覆盖 Host 等跳数相关头。
//! - 只支持 GET/POST/PUT/PATCH/DELETE/HEAD。
//! - 失败一律返回 Err 字符串（脚本侧 callback 收到 err），不 panic。

use std::io::Read;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};

const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_INFLATE: usize = 16 * 1024 * 1024;
const MAX_PEM_LEN: usize = 64 * 1024;

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.octets()[0] == 0
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || v6.segments()[0] < 0x1000)
        }
    }
}

/// 校验 URL 是 http/https 且主机（含 DNS 解析结果）不指向本机或内网。
pub(crate) fn ensure_public_url(url_str: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(url_str).map_err(|e| format!("URL 非法: {e}"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("只支持 http/https 链接".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL 不允许携带账号密码".into());
    }
    let host = url.host_str().ok_or_else(|| "URL 缺少主机名".to_string())?;
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost") {
        return Err("禁止访问本机地址".into());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err("禁止访问内网或回环地址".into());
        }
        return Ok(url);
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("域名解析失败: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err("域名未解析到任何 IP".into());
    }
    if addrs.iter().any(|s| !is_public_ip(s.ip())) {
        return Err("域名解析到内网或保留地址，已拦截".into());
    }
    Ok(url)
}

fn bridge_client() -> Result<&'static reqwest::blocking::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(crate::download::http::ua_pc())
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 8 {
                    return attempt.error("重定向次数过多");
                }
                if let Err(e) = ensure_public_url(attempt.url().as_str()) {
                    return attempt.error(format!("重定向目标被拒绝: {e}"));
                }
                attempt.follow()
            }))
            .build()
            .map_err(|e| format!("请求初始化失败: {e}"))
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// 单次脚本 HTTP 请求（阻塞）。`opts` 结构同洛雪 `lx.request`：
/// `{ method, headers, body, form, timeout }`。
pub fn http_request(url: &str, opts: &Value) -> Result<Value, String> {
    let url = ensure_public_url(url)?;
    let method_str = opts
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("get")
        .to_ascii_uppercase();
    let method = match method_str.as_str() {
        "GET" => reqwest::Method::GET,
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "PATCH" => reqwest::Method::PATCH,
        "DELETE" => reqwest::Method::DELETE,
        "HEAD" => reqwest::Method::HEAD,
        _ => return Err(format!("不支持的 HTTP 方法: {method_str}")),
    };
    let timeout_ms = opts
        .get("timeout")
        .and_then(|v| v.as_f64())
        .filter(|n| *n > 0.0)
        .map(|n| (n as u64).clamp(100, 60_000))
        .unwrap_or(60_000);

    let client = bridge_client()?;
    let mut rb = client
        .request(method, url)
        .timeout(Duration::from_millis(timeout_ms));
    if let Some(headers) = opts.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in headers {
            // 禁止覆盖跳数相关头，防请求走私/Host 混淆
            let lk = k.to_ascii_lowercase();
            if matches!(
                lk.as_str(),
                "host" | "content-length" | "transfer-encoding" | "connection"
            ) {
                continue;
            }
            if let Some(vs) = v.as_str() {
                rb = rb.header(k.as_str(), vs);
            }
        }
    }
    if let Some(form) = opts.get("form").and_then(|v| v.as_object()) {
        let pairs: Vec<(String, String)> = form
            .iter()
            .map(|(k, v)| {
                let vs = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (k.clone(), vs)
            })
            .collect();
        rb = rb
            .form(&pairs)
            .header("Content-Type", "application/x-www-form-urlencoded");
    } else if let Some(body) = opts.get("body") {
        match body {
            Value::Object(o) if o.get("__lxB64").and_then(|x| x.as_str()).is_some() => {
                match base64::engine::general_purpose::STANDARD.decode(o["__lxB64"].as_str().unwrap_or("")) {
                    Ok(bytes) => rb = rb.body(bytes),
                    Err(_) => return Err("body base64 解码失败".into()),
                }
            }
            Value::String(s) => rb = rb.body(s.clone()),
            other => rb = rb.body(other.to_string()).header("Content-Type", "application/json"),
        }
    } else if let Some(fd) = opts.get("formData").and_then(|v| v.as_object()) {
        // reqwest 未开 multipart feature：用 urlencoded 近似（洛雪脚本里常见的 formData
        // 多为简单的键值表单；文件上传场景极少，暂不支持）。
        let pairs: Vec<(String, String)> = fd
            .iter()
            .map(|(k, v)| {
                let vs = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (k.clone(), vs)
            })
            .collect();
        rb = rb
            .form(&pairs)
            .header("Content-Type", "application/x-www-form-urlencoded");
    }

    let resp = rb.send().map_err(|e| format!("请求失败: {e}"))?;
    let status = resp.status().as_u16();
    let mut headers = serde_json::Map::new();
    for (k, v) in resp.headers() {
        if let Ok(s) = v.to_str() {
            headers.insert(k.as_str().to_string(), json!(s));
        }
    }
    let mut buf: Vec<u8> = Vec::new();
    resp.take((MAX_BODY + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取失败: {e}"))?;
    if buf.len() > MAX_BODY {
        return Err(format!("响应超过 {} 字节上限", MAX_BODY));
    }
    Ok(json!({
        "statusCode": status,
        "headers": headers,
        "bytes": buf.len(),
        "raw": String::from_utf8_lossy(&buf).to_string(),
        // 二进制响应的无损 base64（`raw` 兼容旧的 JSON 文本脚本）
        "rawBase64": base64::engine::general_purpose::STANDARD.encode(&buf),
    }))
}

/// `lx.utils` 的 Rust 实现。
/// - md5(str) -> hex
/// - aesEncrypt(data, mode, key, iv) -> base64；mode 仅 aes-128-cbc / aes-128-ecb（PKCS7）
/// - rsaEncrypt(data, keyPem) -> base64（RSA_NO_PADDING，左填充到模长）
/// - randomBytes(n) -> base64
/// - inflate(b64) -> utf8 字符串；deflate(utf8) -> base64
fn arg_bytes(args: &Value, i: usize) -> Result<Vec<u8>, String> {
    let v = args.get(i).ok_or_else(|| format!("缺少第 {} 个参数", i + 1))?;
    if let Some(s) = v.as_str() {
        return Ok(s.as_bytes().to_vec());
    }
    if let Some(b64) = v.get("__lxB64").and_then(|x| x.as_str()) {
        return base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|_| format!("第 {} 个参数二进制数据 base64 非法", i + 1));
    }
    Err(format!("第 {} 个参数必须是字符串或二进制 Buffer", i + 1))
}

fn aes_encrypt_with_key(key: &[u8], data: &[u8], mode: &str, iv: &[u8]) -> Result<Vec<u8>, String> {
    use aes::cipher::generic_array::GenericArray;
    use aes::cipher::{BlockEncrypt, KeyInit};

    fn run<C: BlockEncrypt + KeyInit>(key: &[u8], mut buf: Vec<u8>, is_cbc: bool, iv: &[u8]) -> Result<Vec<u8>, String> {
        let cipher = C::new_from_slice(key).map_err(|e| format!("AES 初始化失败: {e}"))?;
        if is_cbc {
            if iv.len() != 16 {
                return Err(format!("AES iv 长度非法（需要 16 字节，实际 {}）", iv.len()));
            }
            let mut prev: [u8; 16] = iv.try_into().unwrap_or([0u8; 16]);
            for chunk in buf.chunks_mut(16) {
                for i in 0..16 { chunk[i] ^= prev[i]; }
                cipher.encrypt_block(GenericArray::from_mut_slice(chunk));
                prev.copy_from_slice(chunk);
            }
        } else {
            for chunk in buf.chunks_mut(16) {
                cipher.encrypt_block(GenericArray::from_mut_slice(chunk));
            }
        }
        Ok(buf)
    }

    let pad = 16 - (data.len() % 16);
    let mut padded = data.to_vec();
    padded.extend(std::iter::repeat(pad as u8).take(pad));
    let norm = mode.to_ascii_lowercase().replace("aes-128-", "").replace("aes-192-", "").replace("aes-256-", "");
    match key.len() {
        16 => match norm.as_str() {
            "ecb" => run::<aes::Aes128>(key, padded, false, iv),
            "cbc" => run::<aes::Aes128>(key, padded, true, iv),
            _ => Err(format!("不支持的 AES 模式: {mode}（支持 cbc / ecb）")),
        },
        24 => match norm.as_str() {
            "ecb" => run::<aes::Aes192>(key, padded, false, iv),
            "cbc" => run::<aes::Aes192>(key, padded, true, iv),
            _ => Err(format!("不支持的 AES 模式: {mode}（支持 cbc / ecb）")),
        },
        32 => match norm.as_str() {
            "ecb" => run::<aes::Aes256>(key, padded, false, iv),
            "cbc" => run::<aes::Aes256>(key, padded, true, iv),
            _ => Err(format!("不支持的 AES 模式: {mode}（支持 cbc / ecb）")),
        },
        n => Err(format!("AES key 长度非法（支持 16/24/32 字节，实际 {n}）")),
    }
}

/// `lx.utils` 的 Rust 实现。
/// 支持字符串参数或 `{ __lxB64 }` 二进制参数（沙箱 Buffer 编码而来，避免二进制被 UTF-8 字符串破坏）。
pub fn crypto_call(op: &str, args: &Value) -> Result<Value, String> {
    match op {
        "md5" => {
            use md5::{Digest, Md5};
            let mut h = Md5::new();
            h.update(arg_bytes(args, 0)?);
            Ok(json!(format!("{:x}", h.finalize())))
        }
        "aesEncrypt" => {
            let data = arg_bytes(args, 0)?;
            let mode = args.get(1).and_then(|v| v.as_str()).unwrap_or("aes-128-cbc");
            let key = arg_bytes(args, 2)?;
            let iv = args.get(3).map(|_| arg_bytes(args, 3)).transpose()?.unwrap_or_default();
            let out = aes_encrypt_with_key(&key, &data, mode, &iv)?;
            Ok(json!(base64::engine::general_purpose::STANDARD.encode(out)))
        }
        "rsaEncrypt" => {
            let data = arg_bytes(args, 0)?;
            let key_pem = args.get(1).and_then(|v| v.as_str()).ok_or_else(|| "rsaEncrypt 公钥必须是 PEM 字符串".to_string())?;
            rsa_encrypt_no_padding(&data, key_pem)
        }
        "randomBytes" => {
            use ring::rand::SecureRandom;
            let n = args.get(0).and_then(|v| v.as_u64()).unwrap_or(16) as usize;
            let mut buf = vec![0u8; n.min(4096)];
            let rng = ring::rand::SystemRandom::new();
            rng.fill(&mut buf).map_err(|_| "随机数生成失败".to_string())?;
            Ok(json!(base64::engine::general_purpose::STANDARD.encode(&buf)))
        }
        "inflate" => {
            let raw = arg_bytes(args, 0).and_then(|b| {
                // 兼容旧调用：字符串参数传入的是 base64 文本；__lxB64 则已是原始压缩字节
                let is_b64_obj = args.get(0).and_then(|v| v.get("__lxB64")).is_some();
                if is_b64_obj {
                    Ok(b)
                } else {
                    base64::engine::general_purpose::STANDARD.decode(&b).map_err(|_| "inflate: base64 解码失败".to_string())
                }
            })?;
            use std::io::Read;
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(raw.as_slice())
                .take((MAX_INFLATE as u64) + 1)
                .read_to_end(&mut out)
                .map_err(|e| format!("inflate 失败: {e}"))?;
            if out.len() > MAX_INFLATE {
                return Err(format!("inflate 解压结果超过 {} 字节上限（疑似压缩炸弹）", MAX_INFLATE));
            }
            String::from_utf8(out)
                .map(|s| json!(s))
                .or_else(|e| {
                    let bytes = e.into_bytes();
                    Ok(json!(serde_json::json!({ "__lxB64": base64::engine::general_purpose::STANDARD.encode(bytes) })))
                })
        }
        "deflate" => {
            use std::io::Write;
            let input = arg_bytes(args, 0)?;
            let is_binary = args.get(0).and_then(|v| v.get("__lxB64")).is_some();
            if !is_binary && input.len() > MAX_BODY {
                return Err("deflate 输入超过上限".into());
            }
            if input.len() > MAX_BODY {
                return Err("deflate 输入超过上限".into());
            }
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(&input).map_err(|e| format!("deflate 失败: {e}"))?;
            let out = enc.finish().map_err(|e| format!("deflate 失败: {e}"))?;
            Ok(json!(base64::engine::general_purpose::STANDARD.encode(out)))
        }
        _ => Err(format!("不支持的 crypto 操作: {op}")),
    }
}


// ---------------------------------------------------------------- RSA（无填充）

/// `lx.utils.crypto.rsaEncrypt(buffer, key)`：RSA_NO_PADDING，明文左填充到模长。
/// 只接受标准 `-----BEGIN PUBLIC KEY-----`（SPKI）或 `-----BEGIN RSA PUBLIC KEY-----`。
fn rsa_encrypt_no_padding(msg: &[u8], pem: &str) -> Result<Value, String> {
    use num_bigint::BigUint;
    if pem.len() > MAX_PEM_LEN {
        return Err("RSA 公钥过长".into());
    }
    let (n, e) = parse_rsa_public_key(pem)?;
    if n.bits() < 64 || n.bits() > 16_384 {
        return Err("RSA 模数位数不在允许范围内（64..16384）".into());
    }
    let size = n.bits().div_ceil(8) as usize;
    if msg.len() > size {
        return Err("RSA 明文过长".into());
    }
    let m = BigUint::from_bytes_be(msg);
    if m >= n {
        return Err("RSA 明文数值不小于模数 n".into());
    }
    let c = m.modpow(&e, &n).to_bytes_be();
    let mut out = vec![0u8; size - c.len()];
    out.extend_from_slice(&c);
    Ok(json!(base64::engine::general_purpose::STANDARD.encode(&out)))
}

fn b64_strip_pem(pem: &str) -> Result<Vec<u8>, String> {
    let body: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----") && !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("");
    base64::engine::general_purpose::STANDARD
        .decode(body.trim())
        .map_err(|e| format!("PEM 解码失败: {e}"))
}

/// 取 DER 里的一个 TLV（返回 (tag, 内容, 读完位置)）。
/// 全部长度与偏移计算走 checked_*，畸形 DER 只返回 None，绝不 panic/回绕。
fn der_tlv(b: &[u8], pos: usize) -> Option<(u8, &[u8], usize)> {
    let tag = *b.get(pos)?;
    let first = *b.get(pos.checked_add(1)?)?;
    let (len, hdr) = if first < 0x80 {
        (first as usize, 2usize)
    } else {
        let n = (first & 0x7f) as usize;
        // n=0 是不定长编码（DER 禁止），n 超过 usize 字节数会导致移位溢出
        if n == 0 || n > std::mem::size_of::<usize>() {
            return None;
        }
        let mut l = 0usize;
        for i in 0..n {
            let byte = *b.get(pos.checked_add(2)?.checked_add(i)?)?;
            l = l.checked_mul(256)?.checked_add(byte as usize)?;
        }
        (l, 2usize.checked_add(n)?)
    };
    let start = pos.checked_add(hdr)?;
    let end = start.checked_add(len)?;
    if end > b.len() {
        return None;
    }
    Some((tag, b.get(start..end)?, end))
}

/// 极简 SPKI / PKCS#1 公钥解析：取 (n, e)。
fn parse_rsa_public_key(pem: &str) -> Result<(num_bigint::BigUint, num_bigint::BigUint), String> {
    use num_bigint::BigUint;
    if pem.len() > MAX_PEM_LEN {
        return Err("公钥文本过长".into());
    }
    let der = b64_strip_pem(pem)?;
    if der.len() > 32 * 1024 {
        return Err("公钥 DER 过大".into());
    }
    // SPKI: SEQ { SEQ{algo} BITSTRING{ SEQ{INT n, INT e} } }
    let (tag, seq, _) = der_tlv(&der, 0).ok_or_else(|| "公钥格式非法".to_string())?;
    if tag != 0x30 {
        return Err("公钥格式非法".into());
    }
    let (_, _algo, pos) = der_tlv(seq, 0).ok_or_else(|| "公钥格式非法".to_string())?;
    // 尝试 BITSTRING；若不是（PKCS#1 直接是两个 INT），回退到把 seq 当 RSAPublicKey
    if let Some((t, bits, _)) = der_tlv(seq, pos) {
        if t == 0x03 {
            if let Some(inner) = bits.get(1..) {
                if let Some((t2, keyseq, _)) = der_tlv(inner, 0) {
                    if t2 == 0x30 {
                        return ints_from_key_seq(keyseq);
                    }
                }
            }
            return Err("公钥 BITSTRING 内容非法".into());
        }
    }
    // PKCS#1：seq 的第一个元素是 INT（不是 SEQ）——重新从 seq 起点读两个 INT
    let mut p = 0usize;
    let mut n = None;
    let mut e = None;
    while let Some((t, v, next)) = der_tlv(seq, p) {
        if next <= p {
            return Err("公钥 DER 解析位置异常".into());
        }
        if t == 0x02 {
            if n.is_none() {
                n = Some(BigUint::from_bytes_be(v));
            } else {
                e = Some(BigUint::from_bytes_be(v));
                break;
            }
        }
        p = next;
    }
    Ok((n.ok_or_else(|| "公钥缺少模数".to_string())?, e.ok_or_else(|| "公钥缺少指数".to_string())?))
}

fn ints_from_key_seq(keyseq: &[u8]) -> Result<(num_bigint::BigUint, num_bigint::BigUint), String> {
    use num_bigint::BigUint;
    let (t1, n, p1) = der_tlv(keyseq, 0).ok_or_else(|| "公钥缺少模数".to_string())?;
    let (t2, e, _) = der_tlv(keyseq, p1).ok_or_else(|| "公钥缺少指数".to_string())?;
    if t1 != 0x02 || t2 != 0x02 {
        return Err("公钥 n/e 不是整数".into());
    }
    Ok((BigUint::from_bytes_be(n), BigUint::from_bytes_be(e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_known() {
        assert_eq!(crypto_call("md5", &json!(["abc"])).unwrap(), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn aes_ecb_shape() {
        let out = crypto_call("aesEncrypt", &json!(["hello", "aes-128-ecb", "0123456789abcdef", ""])).unwrap();
        let s = out.as_str().unwrap();
        let raw = base64::engine::general_purpose::STANDARD.decode(s).unwrap();
        assert_eq!(raw.len() % 16, 0);
        assert!(raw.len() >= 16);
    }

    #[test]
    fn deflate_roundtrip() {
        let z = crypto_call("deflate", &json!(["中文 abc"])).unwrap();
        let back = crypto_call("inflate", &json!([z.as_str().unwrap()])).unwrap();
        assert_eq!(back, "中文 abc");
    }

    #[test]
    fn malformed_der_never_panics() {
        // 不定长、超长长度字段、截断长度、空 BITSTRING 等畸形输入都只能返回 Err
        for bytes in [
            vec![0x30, 0x80],
            vec![0x30, 0x89, 1, 2, 3],
            vec![0x30, 0xff, 255, 255, 255, 255, 255, 255, 255, 255],
            vec![0x30, 0x03, 0x30, 0x81],
            vec![0x30, 0x09, 0x30, 0x05, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x03, 0x00],
        ] {
            let pem = format!(
                "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
                base64::engine::general_purpose::STANDARD.encode(&bytes)
            );
            assert!(rsa_encrypt_no_padding(b"hi", &pem).is_err());
        }
    }

    #[test]
    fn aes_rejects_non_string_instead_of_empty_plaintext() {
        assert!(crypto_call("aesEncrypt", &json!([123, "aes-128-ecb", "0123456789abcdef", ""])).is_err());
        assert!(crypto_call("aesEncrypt", &json!([null, "aes-128-ecb", "0123456789abcdef", ""])).is_err());
    }

    #[test]
    fn inflate_bomb_is_capped() {
        use std::io::Write;
        let big = vec![b'a'; MAX_INFLATE + 1024];
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&big).unwrap();
        let compressed = enc.finish().unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&compressed);
        assert!(crypto_call("inflate", &json!([b64])).is_err());
    }

    #[test]
    fn ssrf_blocks_local_and_private_targets() {
        for u in [
            "http://127.0.0.1:8080/x",
            "http://localhost/x",
            "http://[::1]/x",
            "http://192.168.1.1/",
            "http://10.0.0.5/",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.1.2/",
            "http://[::ffff:127.0.0.1]/",
            "file:///C:/Windows/win.ini",
            "ftp://example.com/a",
        ] {
            assert!(ensure_public_url(u).is_err(), "应拦截 {u}");
        }
        assert!(ensure_public_url("https://music.163.com/api/test").is_ok());
    }
}
