//! 自定义音源：脚本解析、存储与启用状态。
//!
//! 对标洛雪音乐（lx-music）的「自定义源」机制，只做「壳」——不内置、不分发
//! 任何音源脚本，具体音源由用户自行导入。
//!
//! | 文件 | 职责 |
//! |---|---|
//! | 本文件 | 头注释解析、白名单校验、副本存储（`sources.json`）、启用 id |
//!
//! 存储口径（2026-12-16 用户拍板 方案 A）：**导入 = 复制内容**。脚本原文在
//! 导入时压缩（zlib deflate + Base64，`gz_` 前缀）写入 `sources.json`；
//! 原文件路径只作展示元数据，运行时不读原路径，原文件被删/挪走不影响。
//!
//! 安全边界：
//! - 头注释必须以 `/*` 开头，否则判「无效的自定义源文件」。
//! - `inited.sources` 的 key/type/actions/qualitys 与白名单求交集（`normalize_sources`）。
//! - 删除只删副本，绝不碰用户原文件。
//! - 任何失败写 `aurora.log`，不 panic。
//!
//! 本模块不 import `crate::audio`，也不碰播放管线。

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use base64::Engine;
use serde_json::{json, Value};

use crate::logger::log;

pub mod alert;
pub mod bridge;
pub mod protocol;
pub mod runtime;

/// 元数据字段的保留名与长度上限（与洛雪一致）。
const INFO_NAMES: &[(&str, usize)] = &[
    ("name", 24),
    ("description", 36),
    ("author", 56),
    ("homepage", 1024),
    ("version", 36),
];

/// 脚本体积上限：在线导入与服务端拉取都受此限制（9MB，与移动端口径一致）。
const MAX_SCRIPT_BYTES: usize = 9 * 1024 * 1024;

/// 可用的源 key（白名单，脚本无法伪造）。
pub const ALL_SOURCES: &[&str] = &["kw", "kg", "tx", "wy", "mg", "local"];
const QUALITYS: &[&str] = &["128k", "320k", "flac", "flac24bit"];

const SOURCE_NAMES: &[(&str, &str)] = &[
    ("kw", "酷我音乐"),
    ("kg", "酷狗音乐"),
    ("tx", "QQ音乐"),
    ("wy", "网易云音乐"),
    ("mg", "咪咕音乐"),
    ("local", "本地音乐"),
];

static USER_PATH: OnceLock<PathBuf> = OnceLock::new();
static STORE: OnceLock<RwLock<Store>> = OnceLock::new();

#[derive(Default, Clone)]
struct Store {
    apis: Vec<Value>,
    active_id: Option<String>,
}

pub fn init(dir: &std::path::Path) {
    let path = dir.join("sources.json");
    let _ = USER_PATH.set(path.clone());
    let next = load_store(&path);
    let (n, active) = (next.apis.len(), next.active_id.clone());
    // 🔴 不能用 `let _ = STORE.set(...)`：OnceLock 一旦被任何提前到来的调用方
    //    （`store()` / `store_mut()` 里的 `get_or_init`）用空默认值初始化过，
    //    `set` 会静默返回 Err，把读到的真实音源整个丢掉 —— 表现为「磁盘 sources.json
    //    有 3 条，启动却随机加载 0 条」（2026-12-25 实锤）。
    //    这里始终拿写锁覆盖已初始化的 Store，保证后执行者一定生效。
    {
        let mut guard = store_mut();
        *guard = next;
    }
    // 若运行时此前基于空 Store 初始化过（无激活脚本/空声明），强制失效并重建
    runtime::clear_declared();
    alert::reset();
    bump_active_version();
    log(&format!(
        "[sources] 已加载 {} 个自定义音源 · 激活 {:?}",
        n, active
    ));
}

/// 从磁盘解析音源列表（纯函数，不碰全局 OnceLock，便于单测）。
/// 文件不存在 = 首次运行属正常；读取/解析失败必须写日志，绝不静默当成空列表。
fn load_store(path: &PathBuf) -> Store {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log(&format!("[sources] 读取 sources.json 失败（未改动磁盘文件）: {e}"));
            }
            return Store::default();
        }
    };
    let data: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            log(&format!("[sources] sources.json 解析失败（未改动磁盘文件）: {e}"));
            return Store::default();
        }
    };
    let mut apis = data
        .get("apis")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    // 迁移：缺 version 的旧条目重新解析补齐；解析失败静默剔除
    apis.retain(|a| a.get("script").and_then(|v| v.as_str()).is_some());
    for a in &mut apis {
        if a.get("version").and_then(|v| v.as_str()).map(|s| s.is_empty()).unwrap_or(true) {
            if let Some(script) = a.get("script").and_then(|v| v.as_str()).and_then(decode_script) {
                if let Ok(info) = parse_script_info(&script) {
                    for (k, _) in INFO_NAMES {
                        if let Some(v) = info.get(*k).map(|v| v.as_str()) {
                            a[k] = json!(v);
                        }
                    }
                }
            }
        }
    }
    let active_id = data
        .get("activeId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|id| apis.iter().any(|a| a.get("id").and_then(|v| v.as_str()) == Some(id.as_str())));
    Store { apis, active_id }
}

/// 版本计数：每次启用/停用/删除激活项 +1。运行时用它判断"当前 iframe 是否还配得上 active"。
static ACTIVE_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn active_version() -> u64 {
    ACTIVE_VERSION.load(std::sync::atomic::Ordering::Relaxed)
}

fn bump_active_version() {
    ACTIVE_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn store() -> std::sync::RwLockReadGuard<'static, Store> {
    STORE.get_or_init(|| RwLock::new(Store::default())).read().unwrap()
}

fn store_mut() -> std::sync::RwLockWriteGuard<'static, Store> {
    STORE.get_or_init(|| RwLock::new(Store::default())).write().unwrap()
}

fn persist(st: &Store) {
    let Some(path) = USER_PATH.get() else { return };
    // 覆盖前若磁盘上还有非空音源列表，先留一份 .bak 快照 —— 防误清空后可找回
    if path.exists() {
        let old = load_store(path);
        if !old.apis.is_empty() {
            let bak = path.with_extension("json.bak");
            let old_body = json!({ "apis": old.apis, "activeId": old.active_id });
            let _ = std::fs::write(bak, serde_json::to_string(&old_body).unwrap_or_default());
        }
    }
    let body = json!({ "apis": st.apis, "activeId": st.active_id });
    if let Err(e) = write_atomic(path, &serde_json::to_string(&body).unwrap_or_default()) {
        log(&format!("[sources] 保存失败: {e}"));
    }
}

/// 原子写盘：先写临时文件再 rename，避免半截 JSON。
fn write_atomic(path: &PathBuf, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

// ---------------------------------------------------------------- 压缩 / 解压

pub fn encode_script(script: &str) -> String {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    if enc.write_all(script.as_bytes()).is_err() {
        return format!("raw_{}", base64::engine::general_purpose::STANDARD.encode(script.as_bytes()));
    }
    match enc.finish() {
        Ok(z) => format!("gz_{}", base64::engine::general_purpose::STANDARD.encode(z)),
        Err(_) => format!("raw_{}", base64::engine::general_purpose::STANDARD.encode(script.as_bytes())),
    }
}

pub fn decode_script(stored: &str) -> Option<String> {
    if let Some(b64) = stored.strip_prefix("gz_") {
        let raw = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
        let mut dec = flate2::read::ZlibDecoder::new(raw.as_slice());
        let mut out = String::new();
        dec.read_to_string(&mut out).ok()?;
        return Some(out);
    }
    if let Some(b64) = stored.strip_prefix("raw_") {
        let raw = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
        return String::from_utf8(raw).ok();
    }
    None
}

// ---------------------------------------------------------------- 头注释解析

/// 解析脚本头部块注释元数据。要求以 `/* ... */` 开头，否则报错。
pub fn parse_script_info(script: &str) -> Result<BTreeMap<String, String>, String> {
    // 去 BOM，避免首字符不是 `/`
    let script = script.trim_start_matches('\u{feff}');
    if !script.starts_with("/*") {
        return Err("无效的自定义源文件".into());
    }
    let Some(end) = script.find("*/") else {
        return Err("无效的自定义源文件".into());
    };
    let block = &script[..end + 2];
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for line in block.lines() {
        let line = line.trim_start();
        let line = line.strip_prefix('*').map(|l| l.trim_start()).unwrap_or(line);
        if let Some(rest) = line.strip_prefix('@') {
            let mut parts = rest.splitn(2, |c: char| c.is_whitespace());
            let key = parts.next().unwrap_or("");
            let val = parts.next().unwrap_or("").trim();
            if let Some((_, max)) = INFO_NAMES.iter().find(|(k, _)| *k == key) {
                if val.is_empty() {
                    continue;
                }
                let v = if val.chars().count() > *max {
                    let mut s: String = val.chars().take(*max).collect();
                    s.push_str("...");
                    s
                } else {
                    val.to_string()
                };
                out.insert(key.to_string(), v);
            }
        }
    }
    Ok(out)
}

/// 脚本声明的 `sources` 与白名单求交集（宿主侧，供运行时校验用）。
/// 入参即脚本 `inited` 事件里的 `sources` 对象。
pub fn normalize_sources(raw: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for &src in ALL_SOURCES {
        let Some(us) = raw.get(src) else { continue };
        if us.get("type").and_then(|v| v.as_str()) != Some("music") {
            continue;
        }
        let declared_actions: Vec<&str> = us
            .get("actions")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let allowed_actions: &[&str] = if src == "local" {
            &["musicUrl", "lyric", "pic"]
        } else {
            &["musicUrl"]
        };
        let declared_q: Vec<&str> = us
            .get("qualitys")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let qualitys: Vec<&str> = if src == "local" {
            Vec::new()
        } else {
            QUALITYS.iter().copied().filter(|q| declared_q.contains(q)).collect()
        };
        if qualitys.is_empty() && src != "local" {
            continue;
        }
        let actions: Vec<&str> = allowed_actions
            .iter()
            .copied()
            .filter(|a| declared_actions.contains(a))
            .collect();
        let name = us
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| SOURCE_NAMES.iter().find(|(k, _)| *k == src).map(|(_, n)| n.to_string()))
            .unwrap_or_default();
        out.insert(
            src.to_string(),
            json!({ "name": name, "type": "music", "actions": actions, "qualitys": qualitys }),
        );
    }
    Value::Object(out)
}

/// 返回给前端的源标签列表（列表展示用）。
fn source_labels(sources: &Value) -> Vec<String> {
    let Some(map) = sources.as_object() else { return Vec::new() };
    map.iter()
        .map(|(k, v)| {
            v.get("name")
                .and_then(|n| n.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| k.clone())
        })
        .collect()
}

// ---------------------------------------------------------------- 对外接口

/// 导入：解析头 → 去重 → 压缩存储。返回 `{ apiInfo, apiList }`。
pub fn import_script(script: &str, source_path: Option<String>, source_url: Option<String>) -> Result<Value, String> {
    let info = parse_script_info(script).map_err(|e| {
        log(&format!("[sources] 导入失败: {e}"));
        e
    })?;
    let stored = encode_script(script);
    let mut st = store_mut();
    if let Some(existing) = st.apis.iter().find(|a| a.get("script").and_then(|v| v.as_str()) == Some(stored.as_str())) {
        let name = existing.get("name").and_then(|v| v.as_str()).unwrap_or("未命名");
        return Err(format!("导入失败，脚本内容与已有的源「{name}」相同"));
    }
    let name = info
        .get("name")
        .cloned()
        .unwrap_or_else(|| format!("user_api_{}", crate::state::now_ts()));
    let id = format!("user_api_{}_{}", rand3(), now_ms());
    let api = json!({
        "id": id,
        "name": name,
        "description": info.get("description").cloned().unwrap_or_default(),
        "version": info.get("version").cloned().unwrap_or_default(),
        "author": info.get("author").cloned().unwrap_or_default(),
        "homepage": info.get("homepage").cloned().unwrap_or_default(),
        "script": stored,
        "sourcePath": source_path,
        "sourceUrl": source_url,
        "allowShowUpdateAlert": true,
        "importedAt": crate::state::now_ts(),
    });
    st.apis.push(api.clone());
    if st.active_id.as_deref() == Some(id.as_str()) {
        st.active_id = None;
    }
    persist(&st);
    log(&format!("[sources] 导入音源「{name}」 id={id}"));
    Ok(json!({ "apiInfo": public_entry(&api), "apiList": public_list(&st) }))
}

/// 公开给前端的条目：**不含脚本原文**（体积大，界面用不到）。
fn public_entry(api: &Value) -> Value {
    json!({
        "id": api.get("id"),
        "name": api.get("name"),
        "description": api.get("description"),
        "version": api.get("version"),
        "author": api.get("author"),
        "homepage": api.get("homepage"),
        "sourcePath": api.get("sourcePath"),
        "sourceUrl": api.get("sourceUrl"),
        "allowShowUpdateAlert": api.get("allowShowUpdateAlert"),
        "importedAt": api.get("importedAt"),
    })
}

fn public_list(st: &Store) -> Vec<Value> {
    st.apis.iter().map(public_entry).collect()
}

/// 运行用：取原始脚本（已解压）。供后续沙箱取链用。
pub fn script_of(id: &str) -> Option<String> {
    let st = store();
    let entry = st.apis.iter().find(|a| a.get("id").and_then(|v| v.as_str()) == Some(id))?;
    entry.get("script").and_then(|v| v.as_str()).and_then(decode_script)
}

/// 列表 + 当前启用 id + 脚本声明的源信息（静态分析）。
pub fn state_json() -> Value {
    let st = store();
    let entries: Vec<Value> = st
        .apis
        .iter()
        .map(|a| {
            let mut e = public_entry(a);
            let sources = a
                .get("script")
                .and_then(|v| v.as_str())
                .and_then(decode_script)
                .map(|s| declared_sources_hint(&s))
                .map(|v| source_labels(&v))
                .unwrap_or_default();
            e["sources"] = json!(sources);
            e
        })
        .collect();
    json!({
        "apis": entries,
        "activeId": st.active_id,
        "activeVersion": active_version(),
    })
}

/// 静态分析脚本里 `inited` 的 `sources` 声明（只做展示提示，不参与运行）。
/// 解析不到就返回空对象——脚本可能在运行时才组装 sources，不报错。
fn declared_sources_hint(script: &str) -> Value {
    let Some(idx) = script.find("sources") else { return json!({}) };
    let after = &script[idx + "sources".len()..];
    let Some(open_rel) = after.find('{') else { return json!({}) };
    if after[..open_rel].chars().any(|c| c != ':' && !c.is_whitespace() && c != '=') {
        return json!({});
    }
    let block = take_block(after, open_rel);
    let mut out = serde_json::Map::new();
    for &src in ALL_SOURCES {
        let needle = format!("{src}:");
        let Some(pos) = block.find(&needle) else { continue };
        // 确认前面是边界（`{`、`,`、空白），避免 `kwx:` 之类误匹配
        let ok_before = block[..pos]
            .chars()
            .last()
            .map(|c| c.is_whitespace() || c == '{' || c == ',')
            .unwrap_or(true);
        if !ok_before {
            continue;
        }
        let tail = &block[pos + needle.len()..];
        let Some(open) = tail.find('{') else { continue };
        let obj = take_block(tail, open);
        let normalized = obj.replace('\'', "\"");
        match serde_json::from_str::<Value>(&normalized) {
            Ok(v) => {
                out.insert(src.to_string(), v);
            }
            Err(_) => {
                out.insert(src.to_string(), json!({ "name": "", "type": "music" }));
            }
        }
    }
    normalize_sources(&Value::Object(out))
}

/// 从 `from` 起取一个花括号块（含首尾），轻量配对，不处理字符串里的花括号。
fn take_block(s: &str, from: usize) -> &str {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    for (i, &b) in bytes.iter().enumerate().skip(from) {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &s[from..=i];
                }
            }
            _ => {}
        }
    }
    &s[from..]
}

/// 删除（只删副本；若删的是激活项则清空 activeId）。返回新列表。
pub fn remove(ids: &[String]) -> Vec<Value> {
    let mut st = store_mut();
    let before = st.apis.len();
    st.apis.retain(|a| !ids.iter().any(|id| a.get("id").and_then(|v| v.as_str()) == Some(id.as_str())));
    if st.active_id.as_deref().map(|id| ids.iter().any(|x| x == id)).unwrap_or(false) {
        st.active_id = None;
        runtime::clear_declared();
        bump_active_version();
    }
    if st.apis.len() != before {
        persist(&st);
        log(&format!("[sources] 删除 {} 个音源（仅副本，原文件未动）", before - st.apis.len()));
    }
    public_list(&st)
}

/// 设置当前启用的音源（传 None 表示停用）。返回新的 activeId。
pub fn set_active(id: Option<String>) -> Result<Option<String>, String> {
    let mut st = store_mut();
    let next = match id {
        Some(id) => {
            if !st.apis.iter().any(|a| a.get("id").and_then(|v| v.as_str()) == Some(id.as_str())) {
                return Err("音源不存在".into());
            }
            Some(id)
        }
        None => None,
    };
    st.active_id = next.clone();
    runtime::clear_declared();
    alert::reset();
    bump_active_version();
    persist(&st);
    Ok(next)
}

pub fn active_id() -> Option<String> {
    store().active_id.clone()
}

/// 前端运行时启动某音源时取：元信息 + 已解压原文。
pub fn script_for_runtime(id: &str) -> Option<Value> {
    let st = store();
    let entry = st.apis.iter().find(|a| a.get("id").and_then(|v| v.as_str()) == Some(id))?;
    let script = decode_script(entry.get("script").and_then(|v| v.as_str())?)?;
    Some(json!({
        "id": entry.get("id"),
        "name": entry.get("name"),
        "description": entry.get("description"),
        "version": entry.get("version"),
        "author": entry.get("author"),
        "homepage": entry.get("homepage"),
        "script": script,
    }))
}

/// 当前启用音源的原始脚本（已解压）。
pub fn active_script() -> Option<(String, String)> {
    let st = store();
    let id = st.active_id.clone()?;
    let entry = st.apis.iter().find(|a| a.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))?;
    let script = decode_script(entry.get("script").and_then(|v| v.as_str())?)?;
    Some((id, script))
}

/// 在线导入的脚本文本校验（体积 + 基本格式）。
pub fn check_remote_script(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_SCRIPT_BYTES {
        return Err(format!(
            "脚本体积过大（{} 字节，上限 {} 字节）",
            bytes.len(),
            MAX_SCRIPT_BYTES
        ));
    }
    let text = String::from_utf8(bytes.to_vec()).map_err(|_| "脚本不是 UTF-8 文本".to_string())?;
    parse_script_info(&text)?;
    Ok(text)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 3 位十六进制随机后缀（与洛雪 id 形态接近）。
fn rand3() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0) as u64
        ^ (std::process::id() as u64).wrapping_mul(2654435761);
    format!("{:03x}", n & 0xfff)
}

#[cfg(test)]
mod tests {
    #[test]
    fn load_store_reads_apis_and_active_from_file() {
        let dir = std::env::temp_dir().join(format!("aurora-src-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("sources.json");
        std::fs::write(&p, r#"{"apis":[{"id":"a1","script":"gz_xxx"},{"id":"a2","script":"gz_yyy"}],"activeId":"a2"}"#).unwrap();
        let st = super::load_store(&p);
        assert_eq!(st.apis.len(), 2);
        assert_eq!(st.active_id.as_deref(), Some("a2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn parses_header() {
        let s = "/**\n * @name 测试源\n * @description 描述\n * @version 1.0.0\n * @author xx\n */\nconsole.log(1)";
        let info = parse_script_info(s).unwrap();
        assert_eq!(info.get("name").unwrap(), "测试源");
        assert_eq!(info.get("version").unwrap(), "1.0.0");
    }

    #[test]
    fn rejects_without_block_comment() {
        assert!(parse_script_info("console.log(1)").is_err());
    }

    #[test]
    fn roundtrip_compress() {
        let s = "/** @name x */ 中文脚本内容";
        let enc = encode_script(s);
        assert!(enc.starts_with("gz_"));
        assert_eq!(decode_script(&enc).unwrap(), s);
    }

    #[test]
    fn normalize_whitelists() {
        let raw = json!({
            "kw": { "name": "酷我", "type": "music", "actions": ["musicUrl", "lyric"], "qualitys": ["128k", "flac", "hires"] },
            "bad": { "type": "music", "actions": ["musicUrl"], "qualitys": ["128k"] },
            "local": { "name": "本地", "type": "music", "actions": ["pic", "musicUrl"], "qualitys": [] }
        });
        let out = normalize_sources(&raw);
        assert_eq!(out["kw"]["qualitys"], json!(["128k", "flac"]));
        assert_eq!(out["kw"]["actions"], json!(["musicUrl"]));
        assert!(out.get("bad").is_none());
        assert_eq!(out["local"]["actions"], json!(["musicUrl", "pic"]));
    }
}


// ---------------------------------------------------------------- 取链（供 download::resolve_track_with 用）

/// 当前启用音源对某平台 `(source_id, track_id)` 的取链尝试。
///
/// 返回 `Some(streams)`：脚本给出了可用地址（可能多档）；`None`：没启用音源。
/// `Err`：已启用但脚本失败（调用方决定是否降级到内置 adapter）。
///
/// `source_id` 是内部平台 key（netease/kugou/qqmusic），先映射到洛雪的 wy/kg/tx；
/// 脚本声明里没有该源或其音质时直接跳过（不浪费一次 round-trip）。
pub fn try_resolve(
    source_id: &str,
    track_id: &str,
    name: &str,
    artist: &str,
    album: &str,
    preferred: crate::download::Quality,
) -> Option<Result<Vec<crate::download::types::AudioStream>, String>> {
    let lx_source = match source_id {
        "netease" => "wy",
        "kugou" => "kg",
        "qqmusic" => "tx",
        "kuwo" => "kw",
        "migu" => "mg",
        _ => return None,
    };
    let id = active_id()?;
    let _ = id;
    let declared = runtime::declared_sources();
    let declared_map = declared.as_object();
    if !declared_map.map(|m| m.contains_key(lx_source)).unwrap_or(false) {
        return Some(Err(format!("当前音源未声明 {lx_source}")));
    }
    let qualitys = declared
        .get(lx_source)
        .and_then(|v| v.get("qualitys"))
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();

    // 按 降级链 映射到洛雪音质（flac24bit 只在 lossless 档试）
    let order = ["flac24bit", "flac", "320k", "128k"];
    let want: Vec<&str> = match preferred {
        crate::download::Quality::Master => vec!["flac24bit", "flac", "320k", "128k"],
        crate::download::Quality::Lossless => vec!["flac", "320k", "128k"],
        crate::download::Quality::High => vec!["320k", "128k"],
        _ => vec!["128k"],
    };
    let _ = order;
    let music_info = crate::sources::music_info_for(source_id, track_id, name, artist, album);
    let mut streams = Vec::new();
    let mut last_err = String::new();
    for q in want {
        if !qualitys.iter().any(|x| *x == q) {
            continue;
        }
        let req = runtime::ScriptRequest {
            source: lx_source.to_string(),
            action: "musicUrl".to_string(),
            info: json!({ "type": q, "musicInfo": music_info }),
        };
        match runtime::call(req) {
            Ok(res) => {
                let _ = &res;
                match protocol::validate_url(&res.data) {
                    Ok(url) => {
                        let quality = match q {
                            "flac24bit" => crate::download::Quality::Master,
                            "flac" => crate::download::Quality::Lossless,
                            "320k" => crate::download::Quality::High,
                            _ => crate::download::Quality::Standard,
                        };
                        let ext = match q {
                            "flac24bit" | "flac" => "flac",
                            "320k" | "128k" => "mp3",
                            _ => "mp3",
                        };
                        streams.push(crate::download::types::AudioStream {
                            url,
                            quality,
                            ext: ext.to_string(),
                            referer: default_referer(lx_source).to_string(),
                            ua: crate::download::http::UA_PC.to_string(),
                        });
                    }
                    Err(e) => last_err = e,
                }
            }
            Err(e) => last_err = e,
        }
    }
    if streams.is_empty() {
        return Some(Err(if last_err.is_empty() {
            "脚本未返回可用地址".into()
        } else {
            last_err
        }));
    }
    log(&format!(
        "[sources] 取链成功 source={source_id} id={track_id} 档位={}",
        streams.len()
    ));
    Some(Ok(streams))
}

/// 脚本返回的 CDN 直链大多带防盗链，播放/下载要补 Referer（与平台网页同源）。
pub fn default_referer(lx_source: &str) -> &'static str {
    match lx_source {
        "wy" => "https://music.163.com/",
        "kg" => "https://www.kugou.com/",
        "tx" => "https://y.qq.com/",
        "kw" => "https://www.kuwo.cn/",
        "mg" => "https://music.migu.cn/",
        _ => "",
    }
}

/// 构造与洛雪 `musicInfo` 兼容的字段（不同平台脚本各取所需）。
fn music_info_for(
    source_id: &str,
    track_id: &str,
    name: &str,
    artist: &str,
    album: &str,
) -> Value {
    match source_id {
        "netease" => json!({ "songmid": track_id, "id": track_id, "songId": track_id, "name": name, "singer": artist, "album": album }),
        "kugou" => json!({ "hash": track_id, "name": name, "singer": artist, "album": album, "songmid": track_id }),
        "qqmusic" => json!({ "songmid": track_id, "mid": track_id, "name": name, "singer": artist, "album": album }),
        "kuwo" => json!({ "rid": track_id, "songmid": track_id, "id": track_id, "name": name, "singer": artist, "album": album }),
        "migu" => json!({ "copyrightId": track_id, "songmid": track_id, "id": track_id, "contentId": track_id, "name": name, "singer": artist, "album": album }),
        _ => json!({ "songmid": track_id, "id": track_id, "name": name, "singer": artist, "album": album }),
    }
}

/// updateAlert 的入站处理：按启用音源的 allowShowUpdateAlert 决定是否放行。
pub fn push_update_alert(name: &str, log_text: &str, update_url: Option<&str>) -> bool {
    let allow = {
        let st = store();
        st.active_id
            .as_deref()
            .and_then(|id| st.apis.iter().find(|a| a.get("id").and_then(|v| v.as_str()) == Some(id)))
            .map(|a| a.get("allowShowUpdateAlert").and_then(|v| v.as_bool()).unwrap_or(true))
            .unwrap_or(false)
    };
    alert::push(name, log_text, update_url, allow)
}

/// 设置某音源是否允许弹出更新提示。返回是否成功。
pub fn set_allow_update_alert(id: &str, allow: bool) -> bool {
    let mut st = store_mut();
    let Some(entry) = st.apis.iter_mut().find(|a| a.get("id").and_then(|v| v.as_str()) == Some(id)) else {
        return false;
    };
    entry["allowShowUpdateAlert"] = json!(allow);
    persist(&st);
    true
}

/// `local` 源的 `lyric` 动作：返回 `{ lyric, tlyric, rlyric, lxlyric }`（经协议校验）。
/// 仅在当前音源声明了 `local` 且含 `lyric` 时可用。
pub fn try_lyric(
    name: &str,
    artist: &str,
    album: &str,
    file_path: &str,
) -> Option<Result<Value, String>> {
    if active_id().is_none() {
        return None;
    }
    let declared = runtime::declared_sources();
    let local = declared.get("local")?;
    let actions = local
        .get("actions")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    if !actions.contains(&"lyric") {
        return None;
    }
    let music_info = json!({
        "id": file_path,
        "name": name,
        "singer": artist,
        "album": album,
        "title": name,
        "artist": artist,
        "file": file_path,
    });
    let req = runtime::ScriptRequest {
        source: "local".into(),
        action: "lyric".into(),
        info: json!({ "type": null, "musicInfo": music_info }),
    };
    Some(match runtime::call(req) {
        Ok(res) => protocol::validate_lyric(&res.data),
        Err(e) => Err(e),
    })
}

/// 平台源 lyric：按平台 sourceId（netease/kugou/qqmusic/kuwo/migu）让当前启用的脚本
/// 用该平台的 `lyric` 动作取歌词（洛雪脚本里 kw/mg 等平台源可以声明 lyric 动作）。
///
/// 返回：
/// - `Some(Ok(lyric))`：脚本返回了可用歌词文本；
/// - `Some(Err(..))`：脚本声明了 lyric 但调用失败；
/// - `None`：未启用音源 / 脚本未声明该平台或该平台没有 lyric 动作（调用方走内置兜底）。
pub fn try_platform_lyric(
    source_id: &str,
    track_id: &str,
    name: &str,
    artist: &str,
    album: &str,
) -> Option<Result<String, String>> {
    if active_id().is_none() {
        return None;
    }
    let lx_source = match source_id {
        "netease" => "wy",
        "kugou" => "kg",
        "qqmusic" => "tx",
        "kuwo" => "kw",
        "migu" => "mg",
        _ => return None,
    };
    let declared = runtime::declared_sources();
    let src = declared.get(lx_source)?;
    let actions: Vec<&str> = src
        .get("actions")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    if !actions.contains(&"lyric") {
        return None;
    }
    let music_info = music_info_for(source_id, track_id, name, artist, album);
    let req = runtime::ScriptRequest {
        source: lx_source.to_string(),
        action: "lyric".to_string(),
        info: json!({ "type": null, "musicInfo": music_info }),
    };
    Some(match runtime::call(req) {
        Ok(res) => {
            let lyric = res
                .data
                .get("lyric")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if lyric.trim().is_empty() {
                Err("脚本返回空歌词".into())
            } else {
                Ok(lyric)
            }
        }
        Err(e) => Err(e),
    })
}

/// `local` 源的 `pic` 动作：返回封面 URL（经协议校验）。
pub fn try_pic(
    name: &str,
    artist: &str,
    album: &str,
    file_path: &str,
) -> Option<Result<String, String>> {
    if active_id().is_none() {
        return None;
    }
    let declared = runtime::declared_sources();
    let local = declared.get("local")?;
    let actions = local
        .get("actions")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    if !actions.contains(&"pic") {
        return None;
    }
    let music_info = json!({
        "id": file_path,
        "name": name,
        "singer": artist,
        "album": album,
        "title": name,
        "artist": artist,
        "file": file_path,
    });
    let req = runtime::ScriptRequest {
        source: "local".into(),
        action: "pic".into(),
        info: json!({ "type": null, "musicInfo": music_info }),
    };
    Some(match runtime::call(req) {
        Ok(res) => protocol::validate_url(&res.data),
        Err(e) => Err(e),
    })
}


/// `local` 源取链：脚本返回本地文件的播放 URL（如 http 代理或本地 http 服务地址）。
/// 仅当声明 `local` 且 action 含 `musicUrl` 时可用；返回单档流。
pub fn try_local_music_url(
    name: &str,
    artist: &str,
    album: &str,
    file_path: &str,
) -> Option<Result<Vec<crate::download::types::AudioStream>, String>> {
    if active_id().is_none() {
        return None;
    }
    let declared = runtime::declared_sources();
    let local = declared.get("local")?;
    let actions = local
        .get("actions")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    if !actions.contains(&"musicUrl") {
        return None;
    }
    let music_info = json!({
        "id": file_path,
        "name": name,
        "singer": artist,
        "album": album,
        "title": name,
        "artist": artist,
        "file": file_path,
    });
    let req = runtime::ScriptRequest {
        source: "local".into(),
        action: "musicUrl".into(),
        info: json!({ "type": null, "musicInfo": music_info }),
    };
    Some(match runtime::call(req) {
        Ok(res) => match protocol::validate_url(&res.data) {
            Ok(url) => Ok(vec![crate::download::types::AudioStream {
                url,
                quality: crate::download::Quality::Lossless,
                ext: String::new(),
                referer: String::new(),
                ua: crate::download::http::UA_PC.to_string(),
            }]),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    })
}

/// 自定义音源能给某平台提供的音质档（内部 Quality），用于搜索结果里「可用音质/可下载」展示。
/// 仅当启用了音源、且脚本 `inited` 声明了该平台时返回。
/// 映射：flac24bit→Master、flac→Lossless、320k→High、128k→Standard。
pub fn declared_qualities_for(source_id: &str) -> Option<Vec<crate::download::Quality>> {
    use crate::download::Quality;
    if active_id().is_none() {
        return None;
    }
    let lx_source = match source_id {
        "netease" => "wy",
        "kugou" => "kg",
        "qqmusic" => "tx",
        "kuwo" => "kw",
        "migu" => "mg",
        _ => return None,
    };
    let declared = runtime::declared_sources();
    let qs = declared
        .get(lx_source)
        .and_then(|v| v.get("qualitys"))
        .and_then(|v| v.as_array())?;
    let mut out: Vec<Quality> = Vec::new();
    for q in qs.iter().filter_map(|x| x.as_str()) {
        let quality = match q {
            "flac24bit" => Quality::Master,
            "flac" => Quality::Lossless,
            "320k" => Quality::High,
            "128k" => Quality::Standard,
            _ => continue,
        };
        if !out.contains(&quality) {
            out.push(quality);
        }
    }
    out.sort_by_key(|q| q.rank());
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

