//! 音源账号「软件内唤起网页扫码登录 → 自动读取 Cookie 写进凭据库」。
//!
//! 为什么用原生顶层 `WebviewWindow` 而不是在页面里嵌 `<iframe>`（前次实机失败复盘）：
//! 1. **反嵌入**：`<iframe>` 会触发平台 `X-Frame-Options` / `top.location` 反嵌入白屏；
//!    而原生顶层 WebView2 窗口里 `window.top === window.self`，帧防护根本不触发，
//!    各平台官方登录页在顶层窗口里与系统浏览器表现完全一致。
//! 2. **`cookies()` 死锁（wry#583）**：Tauri 的 `cookies()` 内部是把消息投递到 UI 主线程再 `rx.recv()` 等结果。
//!    若在主线程（同步 command / 事件回调）调用，就是自己等自己死锁。
//!    本模块的登录命令一律用 `async fn`（跑在 tokio 工作线程，绝不在 WebView2 IPC 回调里同步建窗），
//!    建窗时直接 `WebviewWindowBuilder::build()`（由 Tauri 投递顶层事件到主循环），禁用 `run_on_main_thread` 包裹 `build`；
//!    把 `cookies()` 读取严格放到**独立的后台 `std::thread` 轮询线程**里执行（Tauri 官方推荐做法）。
//! 3. **跨子域 Cookie**：用 `cookies()` 一次读取该独立 WebView2 Profile 下所有 Cookie
//!    （含 HttpOnly 的 `MUSIC_U` / `qm_keyst` / 酷狗 `token`），再按严格域名后缀筛选合并，不遗漏子域票证。
//!
//! 安全与隔离原则：
//! - 登录窗口**复用 Tauri 默认共享 WebView2 环境**（绝不指定独立 `data_directory`；打开前清理当前平台域名旧 Cookie），
//!   不碰系统浏览器的 Cookie，不同平台 Cookie 按域名天然隔离；
//! - 识别出登录 Cookie 后写入系统凭据管理器（复用 `CredentialStore`），Cookie 原文**绝不写日志、绝不传给前端**；
//! - 网易云额外调用一次官方账户接口确认非「游客 MUSIC_U」并顺带取回真实昵称回显；
//! - 全程有取消按钮、手动关窗检测、10 分钟超时保护，绝不卡死主进程。

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::download::credential::PlatformCredential;

const SUPPORTED_PLATFORMS: [&str; 3] = ["netease", "kugou", "qqmusic"];
/// 最长等待扫码时间：10 分钟（超时自动关窗并通知前端）
const MAX_WAIT_SECS: u64 = 600;
/// 两次正式账户核验之间的最小间隔（防止游客 Cookie 存在时每 1 秒打一次平台接口）
const VERIFY_COOLDOWN_SECS: u64 = 2;

/// 正在监听扫码的平台会话：`platform -> cancel_flag`。同平台重复点登录不会重复起线程。
static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginBrowserEvent {
    pub platform: String,
    /// `waiting` 等待扫码中 / `success` 登录成功已写入 / `cancelled` 用户取消或关窗 / `timeout` 超时 / `error` 异常
    pub state: String,
    pub message: String,
}

fn emit_event(app: &AppHandle, platform: &str, state: &str, message: impl Into<String>) {
    let _ = app.emit(
        "credential-login-changed",
        LoginBrowserEvent {
            platform: platform.to_string(),
            state: state.to_string(),
            message: message.into(),
        },
    );
}

pub(crate) fn platform_label(platform: &str) -> Option<&'static str> {
    match platform {
        "netease" => Some("music-login-netease"),
        "qqmusic" => Some("music-login-qqmusic"),
        "kugou" => Some("music-login-kugou"),
        _ => None,
    }
}

pub(crate) fn platform_cn(platform: &str) -> &'static str {
    match platform {
        "netease" => "网易云音乐",
        "kugou" => "酷狗音乐",
        "qqmusic" => "QQ 音乐",
        _ => "音源平台",
    }
}

fn login_page_url(platform: &str) -> &'static str {
    match platform {
        // 网易 hash 路由 #/login 会直接弹出登录框（默认含二维码登录）
        "netease" => "https://music.163.com/#/login",
        "qqmusic" => "https://y.qq.com/",
        "kugou" => "https://www.kugou.com/",
        _ => "https://music.163.com/",
    }
}

fn domain_suffix(platform: &str) -> &'static str {
    match platform {
        "netease" => "163.com",
        "qqmusic" => "qq.com",
        "kugou" => "kugou.com",
        _ => "163.com",
    }
}

/// 页面加载完成后只尝试一次「自动展开登录弹窗」的辅助脚本（best-effort，失败完全无影响）。
/// 带严格防重复点击保护：若页面上已经有可见二维码或登录弹窗，绝不点击（避免把弹出的二维码又点关掉）。
fn auto_open_modal_js(platform: &str) -> &'static str {
    match platform {
        "netease" => {
            // 网易 #/login 一般已自动弹登录框，这里仅兜底检查可见「登录」按钮一次
            r#"setTimeout(function(){try{
var q=document.querySelector('img[src*="qrcode"],.login,#login,[class*="login-modal"],[class*="loginModal"]');
if(q && q.offsetParent!==null) return;
var es=document.querySelectorAll('a,button,span,div');
for(var i=0;i<es.length;i++){var e=es[i];var t=(e.innerText||'').trim();
if((t==='登录'||t==='登录/注册')&&e.children.length===0){var r=e.getBoundingClientRect();if(r.width>0&&r.height>0&&r.top<220){e.click();break;}}}
}catch(e){}},1500);"#
        }
        "qqmusic" => {
            r#"setTimeout(function(){try{
var q=document.querySelector('#loginDialog,#qqLogin,.login_dialog,[class*="login-modal"],iframe[src*="ptlogin"]');
if(q && q.offsetParent!==null) return;
var es=document.querySelectorAll('a,button,span,div');
for(var i=0;i<es.length;i++){var e=es[i];var t=(e.innerText||'').trim();
if(t==='登录'&&e.children.length===0){var r=e.getBoundingClientRect();if(r.width>0&&r.height>0&&r.top<180){e.click();break;}}}
}catch(e){}},1800);"#
        }
        _ => {
            r#"setTimeout(function(){try{
var q=document.querySelector('[class*="login"],#loginBox');
if(q && q.offsetParent!==null){var f=q.querySelector('iframe[src*="login"],img[src*="qr"]');if(f&&f.offsetParent!==null)return;}
var es=document.querySelectorAll('a,button,span');
for(var i=0;i<es.length;i++){var e=es[i];var t=(e.innerText||'').trim();
if((t==='登录'||t==='登录/注册')&&e.children.length===0){var r=e.getBoundingClientRect();if(r.width>0&&r.height>0&&r.top<200){e.click();break;}}}
}catch(e){}},1800);"#
        }
    }
}

// ---------------------------------------------------------------- 纯函数（可单测）

/// 从 WebView2 原始 Cookie 三元组（domain, name, value）中按严格域名后缀筛选、清理控制字符并去重。
/// 严格匹配 `domain == suffix` 或 `domain` 以 `.suffix` 结尾 —— 杜绝 `music.163.com.evil.com` 这种伪装域混入。
pub(crate) fn collect_domain_cookie_map(
    raw: Vec<(String, String, String)>,
    domain_suffix: &str,
) -> BTreeMap<String, String> {
    // 同名 Cookie 在不同 domain（如 qm_keyst@qq.com 与 qm_keyst@y.qq.com，或 wxuin@qq.com(len=19) 与 wxuin@y.qq.com(len=1)）
    // 会同时返回。必须确定性择优，绝不能让「"0"」或随机顺序覆盖真票证：
    // 优先级 ① 非空非全零值  ② 值更长（真票证更长）  ③ 域名更短（父域 .qq.com 优先于子域 y.qq.com）
    #[derive(Clone)]
    struct Cand { val: String, domain_len: usize, non_zero: bool }

    fn is_non_zero(v: &str) -> bool {
        !v.is_empty() && v.chars().any(|c| c != '0')
    }

    let suf = domain_suffix.to_lowercase();
    let mut best: BTreeMap<String, Cand> = BTreeMap::new();
    for (domain, name, value) in raw {
        let d = domain.trim().trim_start_matches('.').to_lowercase();
        if d != suf && !d.ends_with(&format!(".{suf}")) {
            continue;
        }
        let k = name.trim().to_string();
        if k.is_empty() || k.chars().any(|c| c.is_control()) {
            continue;
        }
        let v: String = value.chars().filter(|c| !c.is_control()).collect();
        let v = v.trim().to_string();
        let cand = Cand { non_zero: is_non_zero(&v), val: v, domain_len: d.len() };
        match best.get(&k) {
            None => { best.insert(k, cand); }
            Some(cur) => {
                let better = (cand.non_zero, cand.val.len(), std::cmp::Reverse(cand.domain_len))
                    > (cur.non_zero, cur.val.len(), std::cmp::Reverse(cur.domain_len));
                if better { best.insert(k, cand); }
            }
        }
    }
    best.into_iter().map(|(k, c)| (k, c.val)).collect()
}

#[allow(dead_code)]
pub(crate) fn cookie_header_from_map(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// 本地登录票证初判（纯函数）：
/// - 网易：必须有非空 `MUSIC_U`（`MUSIC_A` 是匿名游客票证，只有它不算登录）；
/// - QQ：必须有 `qm_keyst` 或 `qqmusic_key`，且 `uin` 是非零数字串；
/// - 酷狗：必须有长度足够的 `token`，且 `userid`（或 `KugooID`）非 `"0"`。
/// 归一化 QQ 号：Cookie 中常见 `o0123456789` / `0123456789` / 纯数字 → 去前缀与前导零后的纯数字 QQ 号（≥4 位且非全零）。
pub(crate) fn normalize_qq_uin(raw: &str) -> Option<String> {
    let t = raw.trim();
    let t = t.strip_prefix('o').or_else(|| t.strip_prefix('O')).unwrap_or(t);
    let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    let trimmed = digits.trim_start_matches('0');
    if trimmed.len() >= 4 { Some(trimmed.to_string()) } else { None }
}

/// 酷狗登录票证别名解析：token 可能是 `token` 或网页会话键 `t`；用户 ID 可能是 `userid` 或 `KugooID`。
fn kugou_ticket_parts(map: &BTreeMap<String, String>) -> Option<(String, String, Option<String>)> {
    let pick_tok = |k: &str| map.get(k).map(|v| v.trim().to_string()).filter(|v| v.len() >= 12);
    let tok = pick_tok("token").or_else(|| pick_tok("t")).or_else(|| pick_tok("kg_token"))?;
    let uid = map.get("userid").or_else(|| map.get("KugooID")).map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && v != "0")?;
    Some((tok, uid, map.get("t").map(|v| v.trim().to_string())))
}

/// QQ 音乐登录票证解析：支持 QQ 扫码（uin/qm_keyst）与微信扫码（wxuin + qm_keyst，无 uin Cookie）。
/// 返回 `(cookie_uin, key, is_wechat)`。
fn qq_ticket_parts(map: &BTreeMap<String, String>) -> Option<(String, String, bool)> {
    let key = map.get("qm_keyst").or_else(|| map.get("qqmusic_key"))?.trim().to_string();
    if key.len() <= 8 { return None; }
    // 1) QQ 登录：有纯数字非零 QQ 号
    if let Some(uin) = ["uin", "qqmusic_uin", "pt2gguin", "p_uin", "t_uin"]
        .iter()
        .find_map(|k| map.get(*k).and_then(|v| normalize_qq_uin(v)))
    {
        return Some((uin, key, false));
    }
    // 2) 微信扫码登录：无 uin，但有非零 wxuin（实测微信登录下发 wxuin=19位数字 + wxopenid + qm_keyst）
    let wx = map.get("wxuin")
        .map(|v| v.trim().chars().filter(|c| c.is_ascii_digit()).collect::<String>())?;
    let wx_trim = wx.trim_start_matches('0');
    if wx_trim.len() >= 5 {
        return Some((wx.to_string(), key, true));
    }
    None
}

pub(crate) fn local_login_account_hint(platform: &str, map: &BTreeMap<String, String>) -> Option<String> {
    match platform {
        "netease" => {
            let u = map.get("MUSIC_U")?;
            if u.trim().len() >= 20 { Some(String::new()) } else { None }
        }
        "qqmusic" => qq_ticket_parts(map).map(|(id, _, _)| id),
        "kugou" => kugou_ticket_parts(map).map(|(_, uid, _)| uid),
        _ => None,
    }
}

/// 登录票证签名（只含核心登录字段，忽略反爬跟踪 Cookie 变化）。
pub(crate) fn auth_ticket_signature(platform: &str, map: &BTreeMap<String, String>) -> Option<String> {
    local_login_account_hint(platform, map)?;
    match platform {
        "netease" => map.get("MUSIC_U").map(|v| format!("netease:{}", v.trim())),
        "qqmusic" => qq_ticket_parts(map).map(|(uin, key, _)| format!("qq:{uin}:{key}")),
        "kugou" => kugou_ticket_parts(map).map(|(tok, uid, _)| format!("kg:{uid}:{tok}")),
        _ => None,
    }
}

/// 构造平台专属、紧凑（远低于 2560 上限）的凭据对象；fields 同时填 `cookie` 与适配器兼容字段。
pub(crate) fn build_compact_credential(
    platform: &str,
    map: &BTreeMap<String, String>,
    account: String,
) -> Option<PlatformCredential> {
    let mut fields = HashMap::new();
    match platform {
        "netease" => {
            // 只保留登录与接口必需项，剔除几十条跟踪 Cookie，避免撑爆 2560 上限
            let keep = ["MUSIC_U", "__csrf", "NMTID"];
            let mut parts: Vec<String> = Vec::new();
            for k in keep {
                if let Some(v) = map.get(k).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    parts.push(format!("{k}={v}"));
                }
            }
            parts.push("os=pc".to_string());
            fields.insert("cookie".to_string(), parts.join("; "));
        }
        "kugou" => {
            let (tok, uid, t_opt) = kugou_ticket_parts(map)?;
            let mut ck = format!("token={tok}; userid={uid}; KugooID={uid}");
            if let Some(t) = t_opt.filter(|t| t.len() >= 12 && t.as_str() != tok.as_str()) {
                ck.push_str(&format!("; t={t}"));
            }
            fields.insert("cookie".to_string(), ck);
            fields.insert("token".to_string(), tok);
            fields.insert("userid".to_string(), uid);
        }
        "qqmusic" => {
            let (uin, key, is_wechat) = qq_ticket_parts(map)?;
            // 带上 QQ 域内非空且不过长的 Cookie 上下文（排除 psrf_* 这类空值 Cookie 与巨型跟踪串），
            // 对微信登录态服务端会读 wxuin / tmeLoginType / qm_keyst 组合鉴权。
            let mut parts: Vec<String> = Vec::new();
            for (k, v) in map {
                if v.trim().is_empty() || v.trim().len() > 400 { continue; }
                if k == "uin" || k == "qm_keyst" || k == "qqmusic_key" { continue; } // 下面统一权威写入
                parts.push(format!("{k}={}", v.trim()));
            }
            let mut ck = if is_wechat {
                if !parts.iter().any(|p| p.starts_with("tmeLoginType=")) {
                    parts.push("tmeLoginType=2".to_string());
                }
                format!("wxuin={uin}; ")
            } else {
                format!("uin={uin}; ")
            };
            ck.push_str(&format!("qm_keyst={key}; qqmusic_key={key}"));
            if !parts.is_empty() {
                ck.push_str("; ");
                ck.push_str(&parts.join("; "));
            }
            fields.insert("cookie".to_string(), ck);
            fields.insert("uin".to_string(), uin);
            fields.insert("authst".to_string(), key);
        }
        _ => return None,
    }
    Some(PlatformCredential {
        platform: platform.to_string(),
        account,
        fields,
    })
}

/// 生成只含 `name@domain(值长度)` 的摘要（绝不包含 Cookie 值），供无敏感信息诊断日志使用。
pub(crate) fn summarize_cookie_keys(raw_pairs: &[(String, String)], max_n: usize) -> String {
    let mut items: Vec<String> = raw_pairs
        .iter()
        .take(max_n)
        .map(|(name, meta)| format!("{name}[{meta}]"))
        .collect();
    if items.is_empty() { items.push("(空)".to_string()); }
    items.join(", ")
}

/// 网易二次核验：用采集到的完整 Cookie 请求官方账户接口，确认不是「游客 MUSIC_U」并取真实昵称。
/// 返回 `Ok(Some(cred))` = 确认登录；`Ok(None)` = 明确未登录/游客态；`Err(())` = 网络抖动需稍后重试。
fn verify_netease_cookie(cookie_header: &str) -> Result<Option<PlatformCredential>, String> {
    let client = crate::download::http::client_with_timeout(6, 4).map_err(|e| format!("客户端初始化失败: {}", e.message()))?;
    let csrf = cookie_header
        .split(';')
        .map(|s| s.trim())
        .find_map(|s| s.strip_prefix("__csrf=").map(str::to_string))
        .unwrap_or_default();
    // 与官方网页一致的 POST 表单提交（附 csrf_token，降低 WAF 风控拦截概率）
    let resp = client
        .post("https://music.163.com/api/nuser/account/get")
        .header("User-Agent", crate::download::http::ua_pc())
        .header("Referer", "https://music.163.com/")
        .header("Origin", "https://music.163.com")
        .header("Cookie", cookie_header)
        .form(&[("csrf_token", csrf)])
        .send()
        .map_err(|e| format!("网络请求失败: {}", e.to_string().chars().take(120).collect::<String>()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("账户接口 HTTP {}", status.as_u16()));
    }
    let v: serde_json::Value = resp
        .json()
        .map_err(|_| "账户接口返回非 JSON（可能被风控拦截）".to_string())?;
    let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
    if code == 301 {
        return Ok(None); // 未登录
    }
    if code != 200 {
        return Err(format!("账户接口返回 code={code}"));
    }
    let profile = v.get("profile").filter(|p| p.is_object());
    let account = v.get("account").filter(|a| a.is_object());
    if profile.is_none() && account.is_none() {
        return Err("账户接口 code=200 但未返回用户资料".to_string());
    }
    let nickname = profile
        .and_then(|p| p.get("nickname"))
        .and_then(|n| n.as_str())
        .or_else(|| account.and_then(|a| a.get("name")).and_then(|n| n.as_str()))
        .or_else(|| account.and_then(|a| a.get("userName")).and_then(|n| n.as_str()))
        .unwrap_or("")
        .trim()
        .to_string();
    let uid = account
        .and_then(|a| a.get("id"))
        .map(|x| x.to_string().trim_matches('"').to_string())
        .unwrap_or_default();
    let account_label = if !nickname.is_empty() { nickname } else { uid };
    Ok(Some(PlatformCredential {
        platform: "netease".to_string(),
        account: account_label,
        fields: [("cookie".to_string(), cookie_header.to_string())].into_iter().collect(),
    }))
}

fn build_verified_credential(
    platform: &str,
    map: &BTreeMap<String, String>,
    account_hint: &str,
) -> Result<Option<PlatformCredential>, String> {
    let compact = build_compact_credential(platform, map, account_hint.to_string())
        .ok_or_else(|| "凭据字段提取失败（别名不匹配）".to_string())?;
    match platform {
        "netease" => {
            let ch = compact.get("cookie").unwrap_or("").to_string();
            match verify_netease_cookie(&ch)? {
                Some(mut verified) => {
                    // 核验返回的字段换成我们紧凑版 fields（避免 verify 内原样回写过长 Cookie）
                    verified.fields = compact.fields;
                    Ok(Some(verified))
                }
                None => Ok(None),
            }
        }
        _ => Ok(Some(compact)),
    }
}

fn close_login_window(app: &AppHandle, label: &str) {
    // 只在非主线程调用本函数（后台轮询线程或 async 命令工作线程）：走 proxy.send_event 投递到主事件循环顶层关闭，
    // 绝不使用 run_on_main_thread（主线程内会原地执行，触发 WebView2 重入或在 IPC 回调里同步销毁）。
    if let Some(win) = app.get_webview_window(label) {
        let _ = win.close();
    }
}

/// 后台轮询线程主函数（严格在独立 `std::thread` 中运行，在此线程内调用 `win.cookies()` 绝不死锁主线程）。
/// 在后台线程清理该登录窗口环境里属于目标平台域名的旧 Cookie。
/// 目的：登录窗口共享默认 WebView2 环境（不能用独立 data_directory，见上方铁律），
/// 用户点「扫码换号」或重开登录时若残留上次 Cookie，会被后台首轮误判为「已登录」瞬间关窗，
/// 或因旧票证失效一直停在半登录态。只清当前平台域名，不碰其它平台域名与本地主窗口来源。
fn clear_platform_domain_cookies(app: &AppHandle, label: &str, platform: &str) {
    let suf = domain_suffix(platform);
    let Some(win) = app.get_webview_window(label) else { return };
    match win.cookies() {
        Ok(list) => {
            let mut n = 0usize;
            for c in list {
                let d = c.domain().unwrap_or("").trim().trim_start_matches('.').to_lowercase();
                if d == suf || d.ends_with(&format!(".{suf}")) {
                    if win.delete_cookie(c).is_ok() {
                        n += 1;
                    }
                }
            }
            if n > 0 {
                crate::logger::log(&format!("[login] 已清理 {platform} 旧 Cookie {n} 枚（为本次扫码准备干净环境）"));
                // delete_cookie 是投递消息给主线程异步执行，稍等让删除生效后再开始轮询
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        Err(e) => {
            crate::logger::log(&format!("[login] 预清理 {platform} 旧 Cookie 失败（不影响继续监听）: {e}"));
        }
    }
}

fn poll_login_session(app: AppHandle, platform: String, label: &'static str, cancel: Arc<AtomicBool>) {
    let start = Instant::now();
    let mut last_sig: Option<String> = None;
    let mut sig_first_seen: Option<Instant> = None;
    let mut last_verify_at: Option<Instant> = None;
    let mut last_fail_reason = String::new();
    let mut last_fail_log_at: Option<Instant> = None;
    let mut last_stage_msg = String::new();
    let mut ever_seen_window = false;

    let is_owner = |c: &Arc<AtomicBool>| -> bool {
        sessions()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&platform)
            .map(|cur| Arc::ptr_eq(cur, c))
            .unwrap_or(false)
    };
    let mut cleaned_stale = false;
    let mut last_diag_log_at: Option<Instant> = None;

    // 状态文字去重后推给前端（避免每 2 秒刷一次相同提示）
    let mut push_stage = |msg: &str| {
        if msg != last_stage_msg {
            last_stage_msg = msg.to_string();
            emit_event(&app, &platform, "verifying", msg.to_string());
        }
    };

    loop {
        if !is_owner(&cancel) {
            return; // 已被新会话替换或取消命令清理
        }
        if cancel.load(Ordering::SeqCst) {
            close_login_window(&app, label);
            sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(&platform);
            emit_event(&app, &platform, "cancelled", "已取消登录");
            return;
        }
        let win_present = app.get_webview_window(label).is_some();
        if win_present {
            ever_seen_window = true;
            if !cleaned_stale {
                cleaned_stale = true;
                clear_platform_domain_cookies(&app, label, &platform);
            }
        } else if ever_seen_window {
            sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(&platform);
            emit_event(&app, &platform, "cancelled", "已关闭登录窗口");
            return;
        } else if start.elapsed() >= Duration::from_secs(15) {
            sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(&platform);
            emit_event(&app, &platform, "error", "登录窗口初始化超时，请重新点击登录");
            return;
        }
        if start.elapsed() >= Duration::from_secs(MAX_WAIT_SECS) {
            close_login_window(&app, label);
            sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(&platform);
            emit_event(
                &app,
                &platform,
                "timeout",
                format!("{} 等待扫码超时（10 分钟），窗口已自动关闭，可重新点击登录", platform_cn(&platform)),
            );
            return;
        }

        std::thread::sleep(Duration::from_millis(1000));

        let Some(win) = app.get_webview_window(label) else { continue };
        // 后台线程读取全量 Cookie（含 HttpOnly）——绝不在主线程调这个方法
        let cookies = match win.cookies() {
            Ok(cs) => cs,
            Err(e) => {
                crate::logger::log(&format!("[login] 读取 {platform} WebView Cookie 失败（下轮重试）: {e}"));
                continue;
            }
        };
        let total_cookies = cookies.len();
        let raw: Vec<(String, String, String)> = cookies
            .into_iter()
            .map(|c| {
                (
                    c.domain().unwrap_or("").to_string(),
                    c.name().to_string(),
                    c.value().to_string(),
                )
            })
            .collect();
        // 诊断用键名摘要（只含 name@domain(长度)，绝不记录 Cookie 值）
        let suf = domain_suffix(&platform);
        let mut kv_diag: Vec<(String, String)> = Vec::new();
        for (d, n, v) in &raw {
            let dc = d.trim().trim_start_matches('.').to_lowercase();
            if dc == suf || dc.ends_with(&format!(".{suf}")) {
                kv_diag.push((format!("{n}@{}", d.trim()), format!("{}", v.trim().len())));
            }
        }
        let map = collect_domain_cookie_map(raw, domain_suffix(&platform));

        let Some(sig) = auth_ticket_signature(&platform, &map) else {
            last_sig = None;
            sig_first_seen = None;
            if last_diag_log_at.map(|t| t.elapsed() >= Duration::from_secs(20)).unwrap_or(true) {
                last_diag_log_at = Some(Instant::now());
                let summary = summarize_cookie_keys(&kv_diag, 35);
                crate::logger::log(&format!(
                    "[login] 尚未识别 {platform} 登录票证（域内 Cookie {} 枚，环境共 {} 枚），可见键名（不含值）: {}",
                    kv_diag.len(),
                    total_cookies,
                    summary
                ));
            }
            continue; // 尚未出现登录票证（或只有游客 cookie），继续等扫码
        };
        last_diag_log_at = None;

        // 票证签名变化时：立即通知前端「已获取登录信息，正在验证」，无需等全量 Cookie 静止
        if last_sig.as_deref() != Some(sig.as_str()) {
            last_sig = Some(sig.clone());
            sig_first_seen = Some(Instant::now());
            last_fail_reason.clear();
            crate::logger::log(&format!(
                "[login] 检测到 {platform} 登录票证（当前域 Cookie {} 枚 / 环境共 {} 枚），开始自动核验账号…",
                map.len(),
                total_cookies
            ));
        }
        push_stage("已获取登录信息，正在验证…");

        // 给登录跳转落 Cookie 留出短暂稳定时间（签名连续保持 1.5s），且两次正式核验间隔 ≥ 冷却时间
        if sig_first_seen.map(|t| t.elapsed() < Duration::from_millis(1500)).unwrap_or(true) {
            continue;
        }
        if let Some(t) = last_verify_at {
            if t.elapsed() < Duration::from_secs(VERIFY_COOLDOWN_SECS) {
                continue;
            }
        }
        last_verify_at = Some(Instant::now());

        if cancel.load(Ordering::SeqCst) || app.get_webview_window(label).is_none() {
            continue;
        }

        let account_hint = local_login_account_hint(&platform, &map).unwrap_or_default();
        let result = build_verified_credential(&platform, &map, &account_hint);
        // 核验期间若用户已关窗/取消，本轮结果直接丢弃，绝不在关窗后写库或发成功提示
        if cancel.load(Ordering::SeqCst) || !is_owner(&cancel) || app.get_webview_window(label).is_none() {
            if app.get_webview_window(label).is_none() {
                sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(&platform);
                emit_event(&app, &platform, "cancelled", "已关闭登录窗口");
            }
            return;
        }

        match result {
            Ok(Some(cred)) => {
                let masked = cred.masked_summary();
                let saved_ok = app
                    .try_state::<crate::state::AppState>()
                    .map(|st| st.credentials.save(cred).is_ok())
                    .unwrap_or(false);
                if !saved_ok {
                    crate::logger::log(&format!("[login] {platform} 凭据写入系统凭据库失败"));
                    emit_event(&app, &platform, "error", "登录信息写入凭据库失败，请重试");
                    sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(&platform);
                    close_login_window(&app, label);
                    return;
                }
                crate::logger::log(&format!(
                    "[login] {} 扫码登录成功并已写入凭据库（{}）",
                    platform_cn(&platform),
                    masked
                ));
                sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(&platform);
                emit_event(
                    &app,
                    &platform,
                    "success",
                    format!("{} 登录成功，已自动保存登录信息", platform_cn(&platform)),
                );
                close_login_window(&app, label);
                return;
            }
            Ok(None) | Err(_) => {
                let reason = match &result {
                    Ok(None) => "接口确认当前仍是未登录/游客态（code=301）".to_string(),
                    Err(r) => r.clone(),
                    _ => String::new(),
                };
                // 留痕：原因变化立即写日志；同一原因每 30 秒最多记一次（绝不包含 Cookie 明文）
                let should_log = reason != last_fail_reason
                    || last_fail_log_at.map(|t| t.elapsed() >= Duration::from_secs(30)).unwrap_or(true);
                if should_log {
                    crate::logger::log(&format!("[login] {platform} 登录核验暂未通过：{reason}（继续自动重试）"));
                    last_fail_reason = reason.clone();
                    last_fail_log_at = Some(Instant::now());
                }
                push_stage("已获取信息，等待平台确认…");
            }
        }
    }
}

// ---------------------------------------------------------------- Tauri 命令

/// 在软件内打开指定平台的官方登录窗口（内嵌 WebView2 顶层窗口），并启动后台 Cookie 自动采集。
/// 返回当前正在登录中的平台列表（供前端立即同步按钮「等待扫码…」状态）。
#[tauri::command]
pub async fn credential_login_open(app: AppHandle, platform: String) -> Result<Vec<String>, String> {
    let p = platform.trim();
    if !SUPPORTED_PLATFORMS.contains(&p) {
        return Err(format!("该平台不支持一键扫码登录：{p}"));
    }
    let label = platform_label(p).unwrap();

    // 防重：同一平台已在监听中 → 只把已有窗口拉到前台聚焦，不重复起后台线程
    {
        let map = sessions().lock().unwrap_or_else(|e| e.into_inner());
        if map.contains_key(p) && app.get_webview_window(label).is_some() {
            if let Some(win) = app.get_webview_window(label) {
                let _ = win.show();
                let _ = win.set_focus();
            }
            return Ok(map.keys().cloned().collect());
        }
    }

    // 若旧会话窗口已关但旧后台线程还没完全退出：先把旧 cancel 置位，再覆盖为新会话 token
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut map = sessions().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = map.insert(p.to_string(), cancel.clone()) {
            old.store(true, Ordering::SeqCst);
        }
    }

    // 建窗必须在「非主线程 + 不经 run_on_main_thread」下调用 build()：
    // 由 Tauri 原生 dispatcher（proxy.send_event）把 Message::CreateWindow 作为独立顶层事件投递到主事件循环执行。
    let app_for_build = app.clone();
    let label_owned = label.to_string();
    let p_owned = p.to_string();
    let url = WebviewUrl::External(
        login_page_url(p)
            .parse()
            .map_err(|e| format!("登录页地址解析失败: {e}"))?,
    );

    // 若并发清理已关掉同名旧窗口，先关闭
    if let Some(old_win) = app.get_webview_window(&label_owned) {
        let _ = old_win.close();
        std::thread::sleep(Duration::from_millis(150));
    }

    let p_for_load = p_owned.clone();
    let p_for_js = p_for_load.clone();
    // 🔴 两条铁律均由 2026-12-30 对照实验实证（缺一都会白窗）：
    // 1) 绝不加 `.data_directory(...)`：复用 Tauri 默认 WebView2 环境（同浏览器不同窗口视图），三家 Cookie 域名不同天然隔离。
    // 2) 绝不在命令里用 `app.run_on_main_thread` 包裹 `build()`：
    //    同步 `#[tauri::command]` 在主线程的 WebView2 IPC（WebResourceRequested）回调里执行，
    //    而 `run_on_main_thread` 检测到已在主线程会原地同步执行闭包 → 新 WebView2 初始化嵌套重入旧 WebView2 的
    //    IPC 消息回调中，导致新 `Chrome_WidgetWin_0` 永远是 0×0 隐藏、不导航、白屏且阻塞后续 IPC。
    //    改为 `async fn` 命令（tokio 工作线程执行）后直接调用 `build()`，实测通过真实前端 invoke 打开 980×700 完整渲染。
    let build_res = WebviewWindowBuilder::new(&app_for_build, &label_owned, url)
        .title(format!("{} 登录 — 在窗口内扫码确认后自动写回，无需复制 Cookie", platform_cn(&p_for_load)))
        .inner_size(980.0, 700.0)
        .min_inner_size(720.0, 520.0)
        .center()
        .visible(true)
        .resizable(true)
        .decorations(true)
        .on_page_load(move |webview, payload| {
            // 仅在目标平台主页面加载完成时尝试一次自动展开登录弹窗（辅助点击，失败不影响用户手动点）
            if payload.event() == tauri::webview::PageLoadEvent::Finished {
                let cur = payload.url().as_str();
                let host_ok = cur.contains("music.163.com")
                    || cur.contains("y.qq.com")
                    || cur.contains("www.kugou.com");
                if host_ok {
                    let _ = webview.eval(auto_open_modal_js(&p_for_js));
                }
            }
        })
        .build();

    match build_res {
        Ok(win) => {
            let _ = win.show();
            let _ = win.set_focus();
            emit_event(&app_for_build, &p_for_load, "waiting", "登录窗口已打开，请扫码登录…");
        }
        Err(e) => {
            crate::logger::log(&format!("[login] 创建 {p_for_load} 登录窗口失败: {e}"));
            if let Some(flag) = sessions()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&p_for_load)
            {
                flag.store(true, Ordering::SeqCst);
            }
            emit_event(
                &app_for_build,
                &p_for_load,
                "error",
                format!("无法打开登录窗口：{e}"),
            );
            return Err(format!("无法打开登录窗口：{e}"));
        }
    }

    // 如果窗口创建失败，后台轮询线程会立刻发现窗口不存在而自行清理并 emit cancelled ——
    // 为避免把「创建失败 error」盖成 cancelled，启动前先确认 session 未被移除，轮询循环以 SESSIONS 里仍是自己的 cancel 为准。
    let app_for_poll = app.clone();
    let p_for_poll = p.to_string();
    let cancel_for_thread = cancel.clone();
    std::thread::Builder::new()
        .name(format!("aurora-login-{p}"))
        .spawn(move || {
            // 给主线程建窗留出短暂时间
            std::thread::sleep(Duration::from_millis(300));
            // 若会话已被替换或清除则不运行
            {
                let map = sessions().lock().unwrap_or_else(|e| e.into_inner());
                let still_owner = map
                    .get(&p_for_poll)
                    .map(|c| Arc::ptr_eq(c, &cancel_for_thread))
                    .unwrap_or(false);
                if !still_owner {
                    return;
                }
            }
            // 兜底防静默暴毙：任何未预期 panic（如字符串边界 panic）都必须写日志、清理会话、通知前端并关窗，
            // 绝不出现「线程死了但界面一直停在等待/核验中、凭据也没写」的黑洞（2026-12-30 中文昵称 panic 事故）。
            let guard_app = app_for_poll.clone();
            let guard_p = p_for_poll.clone();
            let guard_cancel = cancel_for_thread.clone();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                poll_login_session(app_for_poll, p_for_poll, label, cancel_for_thread);
            }));
            if let Err(panic_payload) = res {
                let detail = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "未知 panic".to_string()
                };
                crate::logger::log(&format!("[login] 严重：{guard_p} 登录监听线程发生 panic：{detail}"));
                let still_owner = sessions()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&guard_p)
                    .map(|cur| std::sync::Arc::ptr_eq(cur, &guard_cancel))
                    .unwrap_or(false);
                if still_owner {
                    sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(&guard_p);
                    emit_event(&guard_app, &guard_p, "error", format!("登录处理异常中断（{detail}），请重新扫码或用手动方式"));
                    close_login_window(&guard_app, label);
                }
            }
        })
        .map_err(|e| format!("启动登录监听线程失败: {e}"))?;

    let active: Vec<String> = sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    Ok(active)
}

/// 取消某平台正在进行的网页登录：终止后台监听并立即关闭登录窗口。
#[tauri::command]
pub async fn credential_login_cancel(app: AppHandle, platform: String) -> Vec<String> {
    let p = platform.trim().to_string();
    if let Some(flag) = sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&p)
    {
        flag.store(true, Ordering::SeqCst);
    }
    if let Some(label) = platform_label(&p) {
        close_login_window(&app, label);
    }
    emit_event(&app, &p, "cancelled", "已取消登录");
    sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_cookie_names_pick_nonzero_longer_and_parent_domain() {
        let raw = vec![
            (".qq.com".into(), "wxuin".into(), "1234567890123456789".into()),
            ("y.qq.com".into(), "wxuin".into(), "0".into()), // 子域上的 "0" 绝不能覆盖真值
            ("y.qq.com".into(), "qm_keyst".into(), "key_from_subdomain_12345".into()),
            (".qq.com".into(), "qm_keyst".into(), "key_from_subdomain_12345".into()), // 同长时父域优先
        ];
        let m = collect_domain_cookie_map(raw, "qq.com");
        assert_eq!(m.get("wxuin").map(|s| s.as_str()), Some("1234567890123456789"));
        assert_eq!(m.get("qm_keyst").map(|s| s.as_str()), Some("key_from_subdomain_12345"));
    }

    #[test]
    fn qq_wechat_qr_login_without_uin_is_recognized() {
        // 完全复刻日志里微信扫码 QQ 音乐的键名组合（无 uin，有 wxuin + qm_keyst + qqmusic_key + tmeLoginType）
        let mut map = BTreeMap::new();
        map.insert("qm_keyst".to_string(), "qm_keyst_value_12345678901234567890".to_string());
        map.insert("qqmusic_key".to_string(), "qm_keyst_value_12345678901234567890".to_string());
        map.insert("wxuin".to_string(), "9876543210987654321".to_string());
        map.insert("wxopenid".to_string(), "oXxY1234567890abcdef".to_string());
        map.insert("tmeLoginType".to_string(), "2".to_string());
        map.insert("euin".to_string(), "abc123def456".to_string());
        map.insert("psrf_qqaccess_token".to_string(), String::new());

        assert_eq!(local_login_account_hint("qqmusic", &map).as_deref(), Some("9876543210987654321"));
        let cred = build_compact_credential("qqmusic", &map, "9876543210987654321".into()).unwrap();
        let ck = cred.cookie_header().unwrap();
        assert!(ck.contains("wxuin=9876543210987654321"), "Cookie 必须含 wxuin: {ck}");
        assert!(ck.contains("qm_keyst=qm_keyst_value_12345678901234567890"));
        assert!(ck.contains("tmeLoginType=2"));
        assert!(!ck.contains("psrf_qqaccess_token="), "空值 Cookie 不应拼入");
        assert!(ck.len() < 2400, "紧凑 Cookie 必须可直接进系统凭据库（<2400）: {}", ck.len());
    }

    #[test]
    fn kugou_and_qq_alias_keys_are_recognized_and_compact() {
        // 酷狗：只有网页常见 t + KugooID（没有 token / userid 命名）也应识别
        let mut kg = BTreeMap::new();
        kg.insert("t".to_string(), "k".repeat(32));
        kg.insert("KugooID".to_string(), "987654321".to_string());
        let ch = local_login_account_hint("kugou", &kg);
        assert_eq!(ch.as_deref(), Some("987654321"));
        let cred = build_compact_credential("kugou", &kg, ch.unwrap()).unwrap();
        let ck = cred.cookie_header().unwrap();
        assert!(ck.contains("token=") && ck.contains("userid=987654321") && ck.contains("KugooID=987654321"));
        assert!(ck.len() < 500, "紧凑酷狗 Cookie 绝不能超长: {}", ck.len());

        // QQ：qm_keyst + p_uin=o0xxx 互联别名也应识别并归一化 QQ 号
        let mut qq = BTreeMap::new();
        qq.insert("qm_keyst".to_string(), "qmkey_1234567890_abcdef".to_string());
        qq.insert("p_uin".to_string(), "o0123456789".to_string());
        assert_eq!(local_login_account_hint("qqmusic", &qq).as_deref(), Some("123456789"));
        assert_eq!(normalize_qq_uin("o0123456789").as_deref(), Some("123456789"));
        assert_eq!(normalize_qq_uin("u=123456789").as_deref(), Some("123456789"));
        let q_cred = build_compact_credential("qqmusic", &qq, "123456789".into()).unwrap();
        let qck = q_cred.cookie_header().unwrap();
        assert!(qck.contains("uin=123456789") && qck.contains("qm_keyst=qmkey_1234567890_abcdef"));
        assert_eq!(q_cred.get("authst"), Some("qmkey_1234567890_abcdef"));

        // 网易紧凑 Cookie 只含必要项，长度远低于 2560
        let mut ne = BTreeMap::new();
        ne.insert("MUSIC_U".to_string(), "u".repeat(60));
        ne.insert("__csrf".to_string(), "csrf123".to_string());
        ne.insert("NMTID".to_string(), "n".repeat(40));
        ne.insert("gdxidpyhxdE".to_string(), "g".repeat(600));
        ne.insert("another_giant_tracker".to_string(), "z".repeat(2000));
        let ncred = build_compact_credential("netease", &ne, "昵称".into()).unwrap();
        assert!(ncred.cookie_header().unwrap().len() < 300, "网易紧凑 Cookie 应剔除巨型跟踪项");
    }

    #[test]
    fn auth_signature_ignores_rotating_tracking_cookies() {
        let mut m1 = BTreeMap::new();
        m1.insert("MUSIC_U".to_string(), "a".repeat(40));
        m1.insert("NMTID".to_string(), "track-1".to_string());
        m1.insert("gdxidpyhxdE".to_string(), "bot-1".to_string());
        let mut m2 = m1.clone();
        m2.insert("NMTID".to_string(), "track-2-rotated".to_string());
        m2.insert("gdxidpyhxdE".to_string(), "bot-2-rotated".to_string());
        m2.insert("new_analytics_ck".to_string(), "extra".to_string());
        assert_eq!(auth_ticket_signature("netease", &m1), auth_ticket_signature("netease", &m2));
        assert!(auth_ticket_signature("netease", &m1).is_some());

        // 核心票证本身变化时签名才变化
        let mut m3 = m1.clone();
        m3.insert("MUSIC_U".to_string(), "b".repeat(40));
        assert_ne!(auth_ticket_signature("netease", &m1), auth_ticket_signature("netease", &m3));

        // 游客态（无 MUSIC_U / 只有 MUSIC_A）不产生签名
        let mut guest = BTreeMap::new();
        guest.insert("MUSIC_A".to_string(), "x".repeat(40));
        assert!(auth_ticket_signature("netease", &guest).is_none());
    }

    #[test]
    fn domain_matching_rejects_phishing_suffix_and_strips_controls() {
        let raw = vec![
            ("music.163.com".into(), "MUSIC_U".into(), "abc123456789012345678901".into()),
            (".163.com".into(), "__csrf".into(), "csrf-token".into()),
            // 钓鱼后缀域绝不能混入
            ("music.163.com.evil.com".into(), "MUSIC_U".into(), "hacker-cookie-value-123456".into()),
            // 其它平台域不混入
            ("y.qq.com".into(), "qm_keyst".into(), "qqkey123456".into()),
            // 空值与换行注入被清理
            ("163.com".into(), "bad\nheader".into(), "x".into()),
            ("163.com".into(), "NMTID".into(), "val\nue".into()),
        ];
        let map = collect_domain_cookie_map(raw, "163.com");
        assert_eq!(map.get("MUSIC_U").map(String::as_str), Some("abc123456789012345678901"), "绝不采用钓鱼子域里的 MUSIC_U");
        assert_eq!(map.get("__csrf").map(String::as_str), Some("csrf-token"));
        assert!(!map.contains_key("qm_keyst"));
        assert_eq!(map.get("NMTID").map(String::as_str), Some("value"), "控制字符被剔除");
    }

    #[test]
    fn local_hint_rejects_guest_cookies_and_zero_uin() {
        // 网易只有游客 MUSIC_A 不能算登录
        let mut m = BTreeMap::new();
        m.insert("MUSIC_A".into(), "a".repeat(40));
        assert!(local_login_account_hint("netease", &m).is_none());

        m.insert("MUSIC_U".into(), "u".repeat(32));
        assert!(local_login_account_hint("netease", &m).is_some());

        // QQ：有 qm_keyst 但 uin 为 0 或缺 uin 都不算
        let mut q = BTreeMap::new();
        q.insert("qm_keyst".into(), "k".repeat(32));
        assert!(local_login_account_hint("qqmusic", &q).is_none());
        q.insert("uin".into(), "o0123456789".into());
        assert_eq!(local_login_account_hint("qqmusic", &q).as_deref(), Some("123456789"));
        q.insert("uin".into(), "0".into());
        assert!(local_login_account_hint("qqmusic", &q).is_none());

        // 酷狗：token + userid 非 0
        let mut kg = BTreeMap::new();
        kg.insert("token".into(), "t".repeat(40));
        assert!(local_login_account_hint("kugou", &kg).is_none());
        kg.insert("userid".into(), "9527".into());
        assert_eq!(local_login_account_hint("kugou", &kg).as_deref(), Some("9527"));

        // 三个平台产出的 cookie 串都能放进 PlatformCredential.cookie 并被 cookie_header() 直接采用
        let cred = PlatformCredential {
            platform: "qqmusic".into(),
            account: "0123456789".into(),
            fields: [("cookie".to_string(), "uin=0123456789; qm_keyst=xyz123456".into())].into_iter().collect(),
        };
        assert_eq!(cred.cookie_header().as_deref(), Some("uin=0123456789; qm_keyst=xyz123456"));
    }
}
