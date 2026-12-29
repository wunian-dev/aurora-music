//! 自定义音源运行时：把脚本跑在**隐藏、沙箱化的 iframe** 里。
//!
//! 对标洛雪用隐藏 BrowserWindow 跑脚本的思路，但在 Tauri/WebView2 下是
//! 一个 `sandbox="allow-scripts"` 的 iframe（无 `allow-same-origin`）：
//! 脚本看不到主窗口 DOM、localStorage、父页面 window，只能通过 `postMessage`
//! 和宿主桥说话。脚本能用的宿主能力与洛雪 `preload.js` 等价（`globalThis.lx`）：
//!
//! - `lx.EVENT_NAMES` / `lx.on('request', handler)` / `lx.send('inited'|'updateAlert')`
//! - `lx.request(url, opt, cb) -> abort()`   ← 走 Rust `sources_http`（避 CORS、统一 UA/超时）
//! - `lx.utils.crypto.{md5,aesEncrypt,rsaEncrypt,randomBytes}`、`buffer.{from,bufToString}`、
//!   `zlib.{inflate,deflate}`                  ← 走 Rust 命令（ring/aes/flate2）
//! - 环境桩：`window = globalThis`、`process = { exit(){} }`、`setTimeout/clearTimeout`
//!
//! ## 一次取链的链路
//!
//! ```
//! resolve_track_with ─► sources::try_resolve（Rust 组装 ScriptRequest）
//!   ─► runtime::call ─► 请求进 SLOT 队列，阻塞等结果
//!   ─► 前端定时器轮询 commands::sources_bridge_poll 取走请求
//!   ─► sources-runtime.ts postMessage 给沙箱 iframe
//!   ─► 脚本 on('request') 返回 Promise ─► postMessage 回
//!   ─► 前端调 commands::sources_bridge_respond 回填
//!   ─► Rust 校验 validate_url ─► RemoteSong.streams
//! ```
//!
//! 🔴 桥是**拉取式**的：不依赖 `Webview::eval` 回调线程，也不会在 Rust 已持有
//!    全局锁时再进 IPC。一次只允许一个挂起请求（与洛雪单实例一致）。

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use crate::logger::log;

/// 宿主 → 脚本的取链请求
#[derive(Clone, Debug)]
pub struct ScriptRequest {
    pub source: String,
    pub action: String,
    pub info: Value,
}

/// 脚本返回的结果（已通过协议校验）
#[derive(Clone, Debug)]
pub struct ScriptResult {
    pub source: String,
    pub action: String,
    pub data: Value,
}

/// 等待前端桥取走/回填的请求（可多个并行：并发搜索会同时触发多次取链）
type BridgeReply = (bool, String);

struct BridgeSlot {
    id: u64,
    req_json: String,
    resp: Option<Sender<BridgeReply>>,
    /// 是否已被前端取走（防止同一请求被重复派发）
    taken: bool,
}

static SLOTS: Mutex<Vec<BridgeSlot>> = Mutex::new(Vec::new());
static NEXT_SLOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 当前脚本 `inited` 声明（经白名单求交）的源 → 能力。
static DECLARED: Mutex<Option<Value>> = Mutex::new(None);

pub fn set_declared(sources: Value) {
    if let Ok(mut g) = DECLARED.lock() {
        *g = Some(sources);
    }
}

pub fn clear_declared() {
    if let Ok(mut g) = DECLARED.lock() {
        *g = None;
    }
}

/// 当前声明的源（未初始化时返回空 map）
pub fn declared_sources() -> Value {
    DECLARED
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| json!({}))
}

/// 当前是否还有脚本请求在等前端桥
pub fn has_pending() -> bool {
    SLOTS.lock().map(|g| !g.is_empty()).unwrap_or(false)
}

/// 前端轮询：取走一个尚未交给前端的请求（**从待取队列弹出**，保留在 in-flight）。
/// 返回 `(slot_id, req_json)`。
pub fn poll_request() -> Option<(u64, String)> {
    let mut g = SLOTS.lock().ok()?;
    let slot = g.iter_mut().find(|s| s.resp.is_some() && !s.taken)?;
    slot.taken = true;
    Some((slot.id, slot.req_json.clone()))
}

/// 前端按 slot_id 回填结果。
pub fn respond(slot_id: u64, ok: bool, json: String) -> bool {
    let slot = {
        let mut g = match SLOTS.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let idx = g.iter().position(|s| s.id == slot_id);
        idx.map(|i| g.remove(i))
    };
    match slot {
        Some(s) => {
            if let Some(tx) = s.resp {
                let _ = tx.send((ok, json));
            }
            true
        }
        None => false,
    }
}

/// 清掉所有挂起的请求（停用/切换音源时调用）。
pub fn cancel_pending() {
    if let Ok(mut g) = SLOTS.lock() {
        for s in g.drain(..) {
            if let Some(tx) = s.resp {
                let _ = tx.send((false, "Cancel request".to_string()));
            }
        }
    }
}

/// 走脚本取链（阻塞等待前端运行时把结果填回来）。
/// 超时 = 洛雪同款 20s。
pub fn call(req: ScriptRequest) -> Result<ScriptResult, String> {
    let payload = json!({
        "source": req.source,
        "action": req.action,
        "info": req.info,
    })
    .to_string();
    let (tx, rx): (Sender<BridgeReply>, Receiver<BridgeReply>) = channel();
    let slot_id = {
        let mut g = SLOTS.lock().map_err(|_| "音源运行时锁异常".to_string())?;
        let id = NEXT_SLOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.push(BridgeSlot {
            id,
            req_json: payload,
            resp: Some(tx),
            taken: false,
        });
        id
    };
    // 事件唤醒前端立即拉取（替代 50ms 空转轮询）：释放 SLOTS 锁后再 emit，
    // 前端收到 sources:bridge-wake 会调 sources_bridge_poll 取走请求。
    // 前端另保留低频兜底轮询，即便本事件在页面重载瞬间丢失也不会卡住取链。
    if let Some(app) = crate::native_playback::app_handle_pub() {
        let _ = tauri::Emitter::emit_to(&app, "main", "sources:bridge-wake", ());
    }
    let timeout = Duration::from_millis(crate::sources::protocol::REQUEST_TIMEOUT_MS);
    match rx.recv_timeout(timeout) {
        Ok((true, raw)) => {
            let v: Value = serde_json::from_str(&raw).map_err(|e| format!("音源返回格式非法: {e}"))?;
            let out = ScriptResult {
                source: v.get("source").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                action: v.get("action").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                data: v.get("data").cloned().unwrap_or(Value::Null),
            };
            // 只记来源/动作/字节数：不把带签名 token 的播放 URL 写进日志文件
            log(&format!(
                "[sources] 脚本返回 source={} action={} bytes={}",
                out.source,
                out.action,
                out.data.to_string().len()
            ));
            Ok(out)
        }
        Ok((false, msg)) => Err(if msg.is_empty() { "脚本取链失败".to_string() } else { msg }),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // 超时：移除自己这个 slot，并返回可与「脚本主动取消」区分的错误
            if let Ok(mut g) = SLOTS.lock() {
                g.retain(|s| s.id != slot_id);
            }
            Err("音源请求超时（20s）".into())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            if let Ok(mut g) = SLOTS.lock() {
                g.retain(|s| s.id != slot_id);
            }
            Err("音源桥通道已断开".into())
        }
    }
}

/// 状态查询（前端/排查用）
pub fn status_json() -> Value {
    let active = crate::sources::active_id();
    json!({
        "activeId": active,
        "activeScript": crate::sources::active_script().map(|(_, s)| s.len()),
        "timeoutMs": crate::sources::protocol::REQUEST_TIMEOUT_MS,
        "declared": declared_sources(),
        "pending": has_pending(),
    })
}
