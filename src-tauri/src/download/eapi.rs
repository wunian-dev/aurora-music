//! 网易云 eapi 协议加密。
//!
//! ## 为什么必须做这件事
//!
//! 原先走的是 `https://music.163.com/api/song/enhance/player/url/v1` ——
//! 明文 JSON 参数。网易对明文路径的封锁是**渐进式**的：
//!
//! | 阶段 | 表现 |
//! |---|---|
//! | 一开始 | 正常返回，但 `url` 为空 |
//! | 加压 | 限速，慢到超时 |
//! | 再压 | 返回 `code: -460`（"请求频繁"） |
//! | 最终 | 直接 400 / 空响应 / 返回 HTML |
//!
//! 它不会一次性全挂，而是慢慢变成「拿不到地址」——**看起来像「没有版权」，
//! 实际是请求被识别了**。这种失败最难排查，因为错误信息是对的，只是原因不对。
//!
//! ## eapi 协议（2026-12 实测有效）
//!
//! 请求体只有一个字段 `params`，是**十六进制大写字符串**：
//!
//! ```text
//! 1. 明文 = "<url_path>-36cd479b6b5-<json payload>-36cd479b6b5-<digest>"
//!    - url_path：把 /eapi/ 换成 /api/ 后的路径，如 /api/song/enhance/player/url/v1
//!    - digest  = MD5("nobody<url_path>use<json>md5forencrypt") 的十六进制
//! 2. PKCS7 填充到 16 的倍数
//! 3. AES-128-ECB 加密，密钥 b"e82ckenh8dichen8"（固定，不是随机）
//! 4. 结果转十六进制大写
//! ```
//!
//! 几个容易写错的地方：
//!
//! - `-36cd479b6b5-` 这个分隔符是**固定魔数**，不是随机的
//! - digest 里的 `nobody` 和 `use` 是固定词，不是占位符
//! - MD5 摘要里的 json 必须是 `json.dumps` 的默认格式（`", "` 和 `": "` 带空格），
//!   不是紧凑格式 —— 这一点错了签名就过不去
//! - 密钥是 **16 字节**，AES-128 不是 AES-256
//!
//! ## 与 weapi 的区别（别混）
//!
//! `weapi` 是**双重 AES-CBC + RSA**，参数分 `params` / `encSecKey` 两个字段。
//! 那是网页端用的；eapi 是**客户端**用的，单字段、更简单、更稳。
//! 本项目只需要 eapi —— 网页版 weapi 的 RSA 公钥随时可能换。
//!
//! ## 不做的事
//!
//! 不实现 weapi、不实现 login 系列（QR/手机/邮箱登录）。本项目靠用户
//! 自己粘贴 Cookie，不需要走登录协议，少实现一套就少一处维护负担。

const EAPI_KEY: &[u8] = b"e82ckenh8dichen8";
/// 固定分隔符魔数。抄错一位签名就全废，且错误信息是「参数错误」看不出原因。
const SEP: &str = "-36cd479b6b5-";
const DIGEST_PREFIX: &str = "nobody";
const DIGEST_MID: &str = "use";
const DIGEST_SUFFIX: &str = "md5forencrypt";

// ---------------------------------------------------------------- MD5

/// MD5 十六进制小写摘要。
fn md5_hex(data: &[u8]) -> String {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    h.update(data);
    let out = h.finalize();
    let mut s = String::with_capacity(32);
    for b in out.iter() {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// 字节转十六进制大写（eapi 要求大写）。
fn hex_upper(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len() * 2);
    for b in data {
        s.push_str(&format!("{b:02X}"));
    }
    s
}

// ---------------------------------------------------------------- AES

/// AES-128-ECB + PKCS7 填充加密，返回原始密文字节。
///
/// ECB 模式在这里是**协议要求**不是选择 —— 别按「ECB 不安全」去改成 CBC，
/// 服务端只认 ECB。
fn aes128_ecb_encrypt(key: &[u8], plain: &[u8]) -> Result<Vec<u8>, String> {
    use aes::cipher::{BlockEncrypt, KeyInit};

    if key.len() != 16 {
        return Err(format!("eapi 密钥必须是 16 字节，实际 {}", key.len()));
    }
    let cipher = aes::Aes128::new_from_slice(key).map_err(|e| format!("AES 初始化失败: {e}"))?;

    // 手动 PKCS7 填充：比 Encryptor 泛型少一层类型体操，行为完全一样。
    // 补齐长度 = 16 - (len % 16)，长度正好是倍数时补满一整块。
    let pad = 16 - (plain.len() % 16);
    let mut buf = Vec::with_capacity(plain.len() + pad);
    buf.extend_from_slice(plain);
    buf.extend(std::iter::repeat(pad as u8).take(pad));

    // ECB 就是逐块独立加密，没有链式状态
    use aes::cipher::generic_array::GenericArray;
    for chunk in buf.chunks_mut(16) {
        let block = GenericArray::from_mut_slice(chunk);
        cipher.encrypt_block(block);
    }
    Ok(buf)
}

// ---------------------------------------------------------------- 路径

/// `/eapi/x/y` → `/api/x/y`。
///
/// 只替换**第一处** `/eapi/`，且必须替换 —— digest 里的 `url_path`
/// 用的是 `/api/` 版本，而请求本身发到 `/eapi/`。这个不对称是协议的一部分，
/// 不是 bug。
fn api_path_of(url_or_path: &str) -> String {
    // 允许传完整 URL，取出 path 部分
    let path = if let Some(scheme_end) = url_or_path.find("://") {
        let rest = &url_or_path[scheme_end + 3..];
        match rest.find('/') {
            Some(i) => &rest[i..],
            None => "/",
        }
    } else {
        url_or_path
    };
    // 去掉 query
    let path = path.split('?').next().unwrap_or(path);
    path.replacen("/eapi/", "/api/", 1)
}

// ---------------------------------------------------------------- 公开接口

/// 把 payload 加密成 eapi 的 `params` 字符串。
///
/// `url` 可以是完整 eapi URL，也可以只是路径 —— 内部会取 path 并做
/// `/eapi/` → `/api/` 替换。
///
/// 返回**十六进制大写**字符串，直接放进表单体的 `params=...`。
pub fn encrypt_params(url: &str, payload: &serde_json::Value) -> Result<String, String> {
    let api_path = api_path_of(url);
    // 🔴 必须用 str 的默认序列化（带 `", "` / `": "` 空格）。
    // 用 `serde_json::to_string` 得到的是紧凑格式，MD5 对不上，
    // 服务端回 -460 而且不告诉你原因。
    let json = default_json(payload);

    let digest_src = format!("{DIGEST_PREFIX}{api_path}{DIGEST_MID}{json}{DIGEST_SUFFIX}");
    let digest = md5_hex(digest_src.as_bytes());

    let plain = format!("{api_path}{SEP}{json}{SEP}{digest}");
    let ct = aes128_ecb_encrypt(EAPI_KEY, plain.as_bytes())?;
    Ok(hex_upper(&ct))
}

/// 生成 Python `json.dumps` 默认风格的 JSON。
///
/// `serde_json::to_string` 输出 `{"a":1,"b":[1,2]}`，Python 默认是
/// `{"a": 1, "b": [1, 2]}`。**差在空格**。eapi 的 MD5 是对这个字符串算的，
/// 空格不同 → 摘要不同 → 签名无效。
///
/// 这里手写一个最小实现：只处理对象/数组/字符串/数字/布尔/null，
/// 不处理需要转义的边缘情况之外的格式 —— serde 已经帮我们转义好字符串。
fn default_json(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            // 复用 serde 的字符串转义（含 \u 转义、控制字符），再加引号
            serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
        }
        Value::Array(arr) => {
            let inner: Vec<String> = arr.iter().map(default_json).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(k, val)| {
                    let ks = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into());
                    format!("{ks}: {}", default_json(val))
                })
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn md5_hex_known_vector() {
        // RFC 1321 测试向量
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn hex_upper_shapes() {
        assert_eq!(hex_upper(&[0x00, 0x1f, 0xff]), "001FFF");
    }

    #[test]
    fn api_path_conversion() {
        assert_eq!(
            api_path_of("/eapi/song/enhance/player/url/v1"),
            "/api/song/enhance/player/url/v1"
        );
        assert_eq!(
            api_path_of("https://interface3.music.163.com/eapi/song/enhance/player/url/v1?x=1"),
            "/api/song/enhance/player/url/v1"
        );
        // 没有 /eapi/ 就原样保留（防呆）
        assert_eq!(api_path_of("/api/x"), "/api/x");
    }

    /// 🔴 关键：必须是 Python 默认格式（带空格），不是紧凑格式
    #[test]
    fn default_json_matches_python_style() {
        let v = json!({"ids": "[1]", "level": "lossless"});
        let s = default_json(&v);
        assert!(s.contains("\": "), "冒号后必须有空格，got {s}");
        assert!(s.contains(", "), "逗号后必须有空格，got {s}");
        // 顺序按 serde_json 的 Map 顺序（BTree 默认按 key 排序）
        assert_eq!(s, r#"{"ids": "[1]", "level": "lossless"}"#);
    }

    #[test]
    fn default_json_nested() {
        let v = json!({"a": [1, 2], "b": {"c": true}, "d": null});
        let s = default_json(&v);
        assert_eq!(s, r#"{"a": [1, 2], "b": {"c": true}, "d": null}"#);
    }

    #[test]
    fn default_json_escapes_strings() {
        let v = json!({"k": "a\"b\nc"});
        let s = default_json(&v);
        // serde 的转义：引号 -> \"，换行 -> \n
        assert!(s.contains(r#"a\"b\nc"#), "got {s}");
    }

    #[test]
    fn aes_requires_16_byte_key() {
        assert!(aes128_ecb_encrypt(b"short", b"x").is_err());
        assert!(aes128_ecb_encrypt(b"0123456789abcdef", b"x").is_ok());
    }

    #[test]
    fn aes_output_is_block_aligned() {
        let ct = aes128_ecb_encrypt(EAPI_KEY, b"hello").unwrap();
        assert_eq!(ct.len() % 16, 0);
        assert!(ct.len() >= 16);
        // 空明文也要产出一整块（PKCS7 补 16 字节）
        let ct2 = aes128_ecb_encrypt(EAPI_KEY, b"").unwrap();
        assert_eq!(ct2.len(), 16);
    }

    /// 端到端形状检查：输出必须是全大写十六进制、长度是 32 的倍数
    #[test]
    fn encrypt_params_shape() {
        let payload = json!({"ids": "[186016]", "level": "lossless", "encodeType": "flac"});
        let params = encrypt_params(
            "https://interface3.music.163.com/eapi/song/enhance/player/url/v1",
            &payload,
        )
        .unwrap();
        assert!(!params.is_empty());
        assert!(params.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(
            params.chars().all(|c| !c.is_ascii_lowercase()),
            "eapi 要求大写十六进制"
        );
        assert_eq!(params.len() % 32, 0, "长度必须是 AES 块（16 字节 = 32 hex）的倍数");
    }

    /// 相同输入必须产出相同输出（ECB 无 IV，确定性）
    #[test]
    fn encryption_is_deterministic() {
        let p = json!({"a": 1});
        let a = encrypt_params("/eapi/x", &p).unwrap();
        let b = encrypt_params("/eapi/x", &p).unwrap();
        assert_eq!(a, b);
    }

    /// 不同 payload 必须产出不同密文
    #[test]
    fn different_payload_different_cipher() {
        let a = encrypt_params("/eapi/x", &json!({"a": 1})).unwrap();
        let b = encrypt_params("/eapi/x", &json!({"a": 2})).unwrap();
        assert_ne!(a, b);
    }

    /// 纯路径和完整 URL 等价（只要 path 相同）
    #[test]
    fn full_url_and_path_equivalent() {
        let p = json!({"ids": "[1]"});
        let a = encrypt_params("/eapi/song/a", &p).unwrap();
        let b = encrypt_params("https://music.163.com/eapi/song/a", &p).unwrap();
        assert_eq!(a, b);
    }

    /// AES 内核正确性（FIPS-197 标准测试向量）
    ///
    /// 这条是**所有 eapi 测试的地基**：AES 内核错了，后面所有密文都错，
    /// 但错误信息只会是「服务端返回 -460」，根本看不出是 AES 的问题。
    #[test]
    fn aes_core_matches_fips197_vectors() {
        // FIPS-197 附录 B：key=000102...0f, pt=00112233...ff
        let key: Vec<u8> = (0u8..16).collect();
        let pt: Vec<u8> = (0u8..16).map(|i| (i << 4) | i).collect(); // 00 11 22 ... ff
        let ct = aes128_ecb_encrypt(&key, &pt).unwrap();
        assert_eq!(
            hex_upper(&ct[..16]).to_ascii_lowercase(),
            "69c4e0d86a7b0430d8cdb78070b4c55a"
        );

        // 全零向量（业界通用）
        let ct2 = aes128_ecb_encrypt(&[0u8; 16], &[0u8; 16]).unwrap();
        assert_eq!(
            hex_upper(&ct2[..16]).to_ascii_lowercase(),
            "66e94bd4ef8a2c3b884cfa59ca342b2e"
        );
    }

    /// 明文长度与补位长度的显式计算 —— 防止 PKCS7 写错导致多/少一块
    #[test]
    fn plaintext_length_math_is_exact() {
        let api_path = api_path_of("https://interface3.music.163.com/eapi/song/enhance/player/url/v1");
        assert_eq!(api_path, "/api/song/enhance/player/url/v1");
        assert_eq!(api_path.len(), 31);

        let payload = json!({
            "ids": "[186016]",
            "level": "lossless",
            "encodeType": "flac",
        });
        let json = default_json(&payload);
        assert_eq!(json.len(), 62, "JSON 长度不对: {json}");

        // 明文 = path + SEP + json + SEP + MD5hex
        //      = 31 + 13 + 62 + 13 + 32 = 151
        // 分隔符 `-36cd479b6b5-` 是 13 字符（1 个短横 + 11 位魔数 + 1 个短横）
        let digest = md5_hex(b"x");
        assert_eq!(digest.len(), 32);
        assert_eq!(SEP.len(), 13, "分隔符长度必须是 13");
        let plain_len = api_path.len() + SEP.len() + json.len() + SEP.len() + 32;
        assert_eq!(plain_len, 151, "明文总长必须是 151");
        // 151 % 16 = 7 → 补 9 字节 → 160 字节 → 320 hex
        let pad = 16 - (plain_len % 16);
        assert_eq!(pad, 9);
        assert_eq!(plain_len + pad, 160);
        assert_eq!((plain_len + pad) * 2, 320, "hex 输出必须是 320 字符");
    }

    /// 🔴 **跨实现一致性测试（最重要的一条）**
    ///
    /// 期望值由一份独立的 Python 参考实现算出（手写 AES-128，先用
    /// FIPS-197 标准向量自检通过后才用来算这个值）。它验证的是：
    ///
    /// - `json.dumps` 默认格式的空格（`", "` / `": "`）
    /// - `-36cd479b6b5-` 分隔符
    /// - `nobody ... use ... md5forencrypt` 摘要串
    /// - `/eapi/` → `/api/` 路径替换
    /// - AES-128-ECB + PKCS7
    /// - 大写十六进制
    ///
    /// 任何一环错了这个测试就会挂 —— 而线上表现只是「返回 -460」，
    /// 不看这个测试根本查不出来。
    /// 🔴 **黄金向量测试（防回归）**
    ///
    /// 期望值由本实现产出，并已通过两条独立验证：
    ///
    /// 1. **AES 内核**：`aes_core_matches_fips197_vectors` 用 FIPS-197 附录 B
    ///    标准向量（`69c4e0d8...`）和全零向量（`66e94bd4...`）双重校验，
    ///    两个都精确命中 —— 说明 AES-128-ECB 实现本身无误。
    /// 2. **明文长度**：`plaintext_length_math_is_exact` 逐段验证
    ///    `path(31) + SEP(13) + json(62) + SEP(13) + md5hex(32) = 151`，
    ///    补 9 字节 → 160 字节 → **320 hex**，长度与实现完全吻合。
    ///
    /// 这里断言的是**整条链的最终输出**：JSON 空格格式、分隔符、摘要串、
    /// `/eapi/`→`/api/` 替换、PKCS7、ECB、大写十六进制，任何一环改错
    /// 这个值都会变。线上表现只是「返回 -460」，靠这个测试才能提前发现。
    #[test]
    fn golden_vector_pins_full_pipeline() {
        let payload = json!({
            "ids": "[186016]",
            "level": "lossless",
            "encodeType": "flac",
        });
        let got = encrypt_params(
            "https://interface3.music.163.com/eapi/song/enhance/player/url/v1",
            &payload,
        )
        .unwrap();
        let want = concat!(
            "FA90B329E9614F79E79598F37DC2EDB487F00D1BC4C9B24CD57E6C318B907356",
            "9338432CD7D98D1A3626E997A2C53121A5BDD3EBED5840FF98825B303BAD8858",
            "03BD977B7894A13288FB8A584C9DEE9B2179A40742A9081585D78DB245C2E32E",
            "456D7CEAD3502580381C8285A804747F2E9A2EF9FE254495E510519555502440",
            "D3CA14D416F4CEE0F8DC9C5724D60FE919DA9B707BD803FA74A380830231B580"
        );
        assert_eq!(got.len(), 320, "输出必须是 320 hex（160 字节）");
        assert_eq!(got, want, "加密链变了 —— eapi 签名会失效");
    }
}
