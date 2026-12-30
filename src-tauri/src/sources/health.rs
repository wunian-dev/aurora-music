//! 自定义音源健康状态（只在「设置 → 音源脚本」展示，不弹窗、不 toast、不改下载兜底）。
//!
//! ## 状态语义（与设置页徽标一一对应）
//! - `unknown`（未验证）：从未启用成功加载过、也没手动检测过。
//! - `loaded`（已加载）：脚本初始化成功（`inited`），但尚未确认返回的链接真的能下到音频。
//! - `ok`（已验证）：有脚本返回的链接真实通过音频预检/完整下载，或手动检测通过。
//! - `partial`（部分异常）：部分平台连续取链失败或链接实测不可达。
//! - `failed`（疑似失效）：多平台异常、手动检测全部实测平台失败，或跨平台连续失败过多。
//! - `init_failed`（初始化失败）：脚本 `initError` 或初始化超时。
//!
//! ## 防误报铁律
//! 1. 「取链返回了 URL」**不等于**可用——`try_resolve` 成功只登记 URL 归属，**不清除**失败计数；
//!    只有音频魔数预检通过 / 下载音频落盘成功 / 手动检测通过才清零恢复。
//! 2. 单曲级原因（无版权、付费、会员、下架、未找到、未声明该平台、`Cancel request` 等）一律不计入脚本失效。
//! 3. 单次/两次失败只累计计数不改徽标；同一平台连续 ≥3 次（或跨平台连续 ≥8 次）才标 `platforms_bad`；
//!    链接连续失败 ≥6 次即使集中在一个平台也升级为 `failed`。
//! 4. 手动检测时若连测试候选曲目都拿不到（本机断网/搜索接口故障），该平台标「跳过」，绝不误判脚本坏。
//!
//! 持久化：独立 `source_health.json`（不污染 `sources.json` 的脚本元数据与 `.bak` 快照）。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::download::types::AudioStream;
use crate::logger::log;

/// URL 归属登记有效期（超过 15 分钟的旧链接不再归因，防止跨会话串账）。
const URL_TTL: Duration = Duration::from_secs(15 * 60);
const URL_MAP_SOFT_CAP: usize = 800;
const URL_MAP_HARD_CAP: usize = 1200;

static TABLE: OnceLock<Mutex<HealthTable>> = OnceLock::new();
static HEALTH_PATH: OnceLock<PathBuf> = OnceLock::new();

/// url → (script_id, lx_source, registered_at)
static SCRIPT_URLS: OnceLock<Mutex<HashMap<String, (String, String, Instant)>>> = OnceLock::new();

fn url_map() -> &'static Mutex<HashMap<String, (String, String, Instant)>> {
    SCRIPT_URLS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptHealth {
    pub script_id: String,
    /// unknown | loaded | ok | partial | failed | init_failed
    pub status: String,
    pub reason: String,
    #[serde(default)]
    pub platforms_ok: Vec<String>,
    #[serde(default)]
    pub platforms_bad: Vec<String>,
    #[serde(default)]
    pub platform_reasons: BTreeMap<String, String>,
    #[serde(default)]
    pub consecutive_fails: u32,
    #[serde(default)]
    pub platform_fail_counts: BTreeMap<String, u32>,
    #[serde(default)]
    pub checked_at: i64,
    #[serde(default)]
    pub last_ok_at: i64,
}

impl ScriptHealth {
    fn new(script_id: &str) -> Self {
        Self {
            script_id: script_id.to_string(),
            status: "unknown".into(),
            reason: String::new(),
            platforms_ok: Vec::new(),
            platforms_bad: Vec::new(),
            platform_reasons: BTreeMap::new(),
            consecutive_fails: 0,
            platform_fail_counts: BTreeMap::new(),
            checked_at: 0,
            last_ok_at: 0,
        }
    }

    fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

#[derive(Default)]
pub struct HealthTable {
    pub items: HashMap<String, ScriptHealth>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn platform_cn(lx: &str) -> &str {
    match lx {
        "wy" => "网易云",
        "kg" => "酷狗",
        "tx" => "QQ音乐",
        "kw" => "酷我",
        "mg" => "咪咕",
        "local" => "本地",
        other => other,
    }
}

/// 判断取链错误是否属于「脚本本身可疑」，而非单曲无版权/用户切歌取消。
pub fn is_countable_resolve_error(err: &str) -> bool {
    let t = err.trim().to_ascii_lowercase();
    if t.is_empty() {
        return false;
    }
    let raw = err.trim();
    for kw in [
        "cancel request",
        "cancel",
        "取消",
        "未声明",
        "无版权",
        "版权",
        "付费",
        "会员",
        "vip",
        "下架",
        "无资源",
        "暂无",
        "未找到",
        "找不到",
        "不存在",
        "未收录",
        "试听",
        "参数",
        "未知音源",
    ] {
        if t.contains(&kw.to_ascii_lowercase()) || raw.contains(kw) {
            return false;
        }
    }
    true
}

/// 把底层报错压成设置页一行能读懂的短句（≤90 字，不含换行）。
pub fn humanize_reason(raw: &str, fallback: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = collapsed.trim();
    if s.is_empty() {
        return fallback.to_string();
    }
    let low = s.to_ascii_lowercase();

    if low.contains("http 522") || s.contains("服务器返回 522") || low.contains(" 522 ") || s.ends_with(" 522") {
        return "链接服务器无响应（HTTP 522）".into();
    }
    for code in [503u32, 502, 504, 429, 403, 404, 401] {
        let tag1 = format!("服务器返回 {code}");
        let tag2 = format!("HTTP {code}");
        let tag3 = format!("status={code}");
        let tag4 = format!("status {code}");
        if s.contains(&tag1) || s.contains(&tag2) || low.contains(&tag3) || low.contains(&tag4) {
            return format!("链接服务器返回 HTTP {code}");
        }
    }
    if low.contains("音源请求超时") {
        return "取链请求超时（20s）".into();
    }
    if low.contains("音源桥通道已断开") || low.contains("disconnected") {
        return "脚本运行通道已断开".into();
    }
    if low.contains("timed out") || low.contains("timeout") || s.contains("超时") {
        return "网络请求超时".into();
    }
    if s.contains("返回结果不是 URL")
        || s.contains("URL 解析失败")
        || s.contains("URL 只允许")
        || s.contains("URL 为空")
        || s.contains("URL 缺少")
    {
        return "脚本返回的链接格式无效".into();
    }
    if s.contains("返回内容不是音频") || s.contains("错误页") || s.contains("不是音频") {
        return "链接返回的不是音频（错误页或失效提示）".into();
    }
    if s.contains("错误提示音") || s.contains("平台提示音") {
        return "链接返回平台提示音而非歌曲".into();
    }

    let out: String = s.chars().take(90).collect();
    if out.is_empty() { fallback.to_string() } else { out }
}

fn mark_platform_bad(e: &mut ScriptHealth, lx: &str, reason_text: String) {
    if !e.platforms_bad.iter().any(|x| x == lx) {
        e.platforms_bad.push(lx.to_string());
        e.platforms_bad.sort();
    }
    e.platforms_ok.retain(|x| x != lx);
    e.platform_reasons.insert(lx.to_string(), reason_text);
}

fn clear_platform_bad(e: &mut ScriptHealth, lx: &str) {
    e.platforms_bad.retain(|x| x != lx);
    e.platform_reasons.remove(lx);
    if !e.platforms_ok.iter().any(|x| x == lx) {
        e.platforms_ok.push(lx.to_string());
        e.platforms_ok.sort();
    }
    e.platform_fail_counts.insert(lx.to_string(), 0);
}

fn build_bad_summary(e: &ScriptHealth) -> String {
    let parts: Vec<String> = e
        .platforms_bad
        .iter()
        .map(|lx| {
            e.platform_reasons
                .get(lx)
                .cloned()
                .unwrap_or_else(|| format!("{}：取链异常", platform_cn(lx)))
        })
        .collect();
    let joined = parts.join("；");
    joined.chars().take(180).collect()
}

fn recompute_bad_status(e: &mut ScriptHealth) {
    if e.platforms_bad.is_empty() {
        e.reason = String::new();
        e.status = if e.last_ok_at > 0 { "ok" } else { "loaded" }.to_string();
        return;
    }
    e.reason = build_bad_summary(e);
    if e.platforms_bad.len() >= 2 || e.consecutive_fails >= 8 {
        e.status = "failed".into();
    } else {
        e.status = "partial".into();
    }
}

impl HealthTable {
    /// 初始化成功（inited）：把「初始化失败/未知」推进到「已加载」；已验证/部分异常的记录保留结论。
    pub fn note_init_ok(&mut self, id: &str) -> bool {
        let e = self
            .items
            .entry(id.to_string())
            .or_insert_with(|| ScriptHealth::new(id));
        match e.status.as_str() {
            "init_failed" => {
                e.consecutive_fails = 0;
                e.reason.clear();
                if e.platforms_bad.is_empty() {
                    e.status = "loaded".into();
                } else {
                    recompute_bad_status(e);
                }
                e.checked_at = now_ms();
                true
            }
            "unknown" => {
                e.status = "loaded".into();
                e.checked_at = now_ms();
                true
            }
            _ => false,
        }
    }

    /// 初始化失败（initError / 15s 超时）。只有真实当前启用运行失败才调用（前端须先过滤过期 runGen）。
    pub fn note_init_fail(&mut self, id: &str, msg: &str) -> bool {
        let e = self
            .items
            .entry(id.to_string())
            .or_insert_with(|| ScriptHealth::new(id));
        let detail = humanize_reason(msg, "脚本执行异常或初始化超时");
        let reason = if detail.contains("初始化") {
            detail
        } else {
            format!("初始化失败：{detail}")
        };
        let changed = e.status != "init_failed" || e.reason != reason;
        e.status = "init_failed".into();
        e.reason = reason;
        e.checked_at = now_ms();
        e.consecutive_fails = 0;
        changed
    }

    /// 取链阶段失败（try_resolve 全部档位都没拿到 URL）。
    pub fn note_resolve_error(&mut self, id: &str, lx: &str, err: &str) -> bool {
        if !is_countable_resolve_error(err) {
            return false;
        }
        let e = self
            .items
            .entry(id.to_string())
            .or_insert_with(|| ScriptHealth::new(id));
        if e.status == "init_failed" {
            return false;
        }
        e.consecutive_fails = e.consecutive_fails.saturating_add(1);
        let cnt = {
            let c = e.platform_fail_counts.entry(lx.to_string()).or_insert(0);
            *c = c.saturating_add(1);
            *c
        };
        if cnt >= 3 || e.consecutive_fails >= 8 {
            let short = humanize_reason(err, "脚本未返回可用地址");
            let txt = if cnt < 3 {
                format!("{}：{}", platform_cn(lx), short)
            } else {
                format!("{}：连续 {} 次取链失败（{}）", platform_cn(lx), cnt, short)
            };
            mark_platform_bad(e, lx, txt);
            recompute_bad_status(e);
            e.checked_at = now_ms();
            return true;
        }
        false
    }

    /// 脚本 URL 的真实结果（音频预检/下载成功或失败）。只有这里会清零恢复「已验证」。
    pub fn note_stream_result(&mut self, id: &str, lx: &str, ok: bool, reason: &str) -> bool {
        let e = self
            .items
            .entry(id.to_string())
            .or_insert_with(|| ScriptHealth::new(id));
        if ok {
            e.consecutive_fails = 0;
            e.last_ok_at = now_ms();
            e.checked_at = e.last_ok_at;
            clear_platform_bad(e, lx);
            let before_status = e.status.clone();
            let before_reason = e.reason.clone();
            recompute_bad_status(e);
            return before_status != e.status || before_reason != e.reason || e.status == "ok";
        }

        if e.status == "init_failed" {
            return false;
        }
        let low = reason.to_ascii_lowercase();
        if low.contains("cancel") || reason.contains("取消") || reason.contains("磁盘") || reason.contains("权限") {
            return false;
        }
        e.consecutive_fails = e.consecutive_fails.saturating_add(1);
        let cnt = {
            let c = e.platform_fail_counts.entry(lx.to_string()).or_insert(0);
            *c = c.saturating_add(1);
            *c
        };
        if cnt >= 3 || e.consecutive_fails >= 6 {
            let short = humanize_reason(reason, "链接无法下载（非音频或不可达）");
            let txt = if cnt >= 3 {
                format!("{}：连续 {} 次链接不可用（{}）", platform_cn(lx), cnt, short)
            } else {
                format!("{}：{}", platform_cn(lx), short)
            };
            mark_platform_bad(e, lx, txt);
            recompute_bad_status(e);
            e.checked_at = now_ms();
            return true;
        }
        false
    }

    /// 手动检测的权威结果（只针对已测平台结算；未测/跳过的平台不改动）。
    pub fn apply_manual_probe(
        &mut self,
        id: &str,
        init_ok: bool,
        init_error: &str,
        results: &[(String, bool, String)],
    ) -> bool {
        let e = self
            .items
            .entry(id.to_string())
            .or_insert_with(|| ScriptHealth::new(id));
        e.checked_at = now_ms();
        e.consecutive_fails = 0;
        if !init_ok {
            let detail = humanize_reason(init_error, "脚本执行异常或初始化超时");
            let reason = if detail.contains("初始化") { detail } else { format!("初始化失败：{detail}") };
            let changed = e.status != "init_failed" || e.reason != reason;
            e.status = "init_failed".into();
            e.reason = reason;
            return changed;
        }

        for (lx, ok, rsn) in results {
            if *ok {
                clear_platform_bad(e, lx);
                e.last_ok_at = e.checked_at;
            } else {
                e.platform_fail_counts.insert(lx.to_string(), 3);
                let short = humanize_reason(rsn, "未返回可用链接");
                mark_platform_bad(e, lx, format!("{}：{}", platform_cn(lx), short));
            }
        }
        // 清掉其它未测平台的旧计数（保留 platforms_bad 标记直到它们实测恢复，避免误洗白）
        let tested_lxs: Vec<&str> = results.iter().map(|r| r.0.as_str()).collect();
        e.platform_fail_counts.retain(|k, _| !tested_lxs.contains(&k.as_str()) || results.iter().any(|r| &r.0 == k));

        let tested_ok = results.iter().filter(|r| r.1).count();
        if results.is_empty() {
            e.status = if e.last_ok_at > 0 { "ok" } else { "loaded" }.to_string();
            e.reason = String::new();
        } else if e.platforms_bad.is_empty() {
            e.status = "ok".into();
            e.reason = String::new();
        } else {
            e.reason = build_bad_summary(e);
            e.status = if tested_ok == 0 || e.platforms_bad.len() >= 2 { "failed" } else { "partial" }.to_string();
        }
        true
    }

    pub fn to_json_array(&self) -> Value {
        let mut arr: Vec<&ScriptHealth> = self.items.values().collect();
        arr.sort_by(|a, b| a.script_id.cmp(&b.script_id));
        Value::Array(arr.into_iter().map(|e| e.to_json()).collect())
    }
}

// ---------------------------------------------------------------- 全局单例与持久化

fn table() -> &'static Mutex<HealthTable> {
    TABLE.get_or_init(|| Mutex::new(HealthTable::default()))
}

/// 在 `sources::init(dir)` 中调用：读取磁盘历史健康状态（重启不洗白，界面显示历史时间与原因）。
pub fn init(dir: &Path) {
    let path = dir.join("source_health.json");
    let _ = HEALTH_PATH.set(path.clone());
    let mut loaded = HealthTable::default();
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(arr) = serde_json::from_str::<Vec<ScriptHealth>>(&text) {
            for h in arr {
                loaded.items.insert(h.script_id.clone(), h);
            }
        } else {
            log("[sources][health] source_health.json 解析失败，忽略历史状态");
        }
    }
    let n = loaded.items.len();
    if let Ok(mut g) = table().lock() {
        g.items = loaded.items;
    }
    log(&format!("[sources][health] 已载入 {n} 条脚本健康记录"));
}

fn persist_snapshot(snapshot: Vec<ScriptHealth>) {
    let Some(path) = HEALTH_PATH.get() else { return };
    let Ok(body) = serde_json::to_string(&snapshot) else { return };
    if let Err(e) = crate::state::write_atomic(path, body.as_bytes()) {
        log(&format!("[sources][health] 保存 source_health.json 失败: {e}"));
    }
}

fn apply_mutation_ret<R, F>(f: F) -> Option<R>
where
    F: FnOnce(&mut HealthTable) -> (bool, R),
{
    let (changed, ret, snapshot) = {
        let mut g = table().lock().ok()?;
        let (changed, ret) = f(&mut g);
        let snapshot = if changed {
            Some(g.items.values().cloned().collect::<Vec<_>>())
        } else {
            None
        };
        (changed, ret, snapshot)
    };
    if let Some(snap) = snapshot {
        persist_snapshot(snap);
    }
    let _ = changed;
    Some(ret)
}

fn apply_mutation<F>(f: F)
where
    F: FnOnce(&mut HealthTable) -> bool,
{
    let _ = apply_mutation_ret(|t| (f(t), ()));
}

pub fn all_json() -> Value {
    table().lock().map(|g| g.to_json_array()).unwrap_or_else(|_| json!([]))
}

/// `sources::try_resolve` 全部档位都未拿到 URL 时调用（内部已排除单曲无版权/取消等原因）。
pub fn note_resolve_error(script_id: &str, lx: &str, err: &str) {
    let upgraded = apply_mutation_ret(|t| {
        let changed = t.note_resolve_error(script_id, lx, err);
        (changed, changed.then(|| t.items.get(script_id).map(|e| (e.status.clone(), e.reason.clone()))).flatten())
    });
    if let Some(Some((st, rsn))) = upgraded {
        log(&format!("[sources][health] 脚本取链异常升级 sid={script_id} status={st} reason={rsn}"));
    }
}

pub fn clear_for_scripts(ids: &[String]) {
    // 先无条件清理 URL 归属表（即使健康表中没有该脚本记录也要清）
    if let Ok(mut u) = url_map().lock() {
        u.retain(|_, (sid, _, _)| !ids.iter().any(|id| id == sid));
    }
    let snapshot = {
        let Ok(mut g) = table().lock() else { return };
        let before = g.items.len();
        g.items.retain(|k, _| !ids.iter().any(|id| id == k));
        if g.items.len() == before {
            return;
        }
        g.items.values().cloned().collect::<Vec<_>>()
    };
    persist_snapshot(snapshot);
}

/// 当前启用脚本沙箱 inited / initError 上报（由前端 sources-runtime.ts 调用）。
pub fn report_from_frontend(script_id: &str, payload: &Value) -> Value {
    let kind = payload.get("kind").and_then(|x| x.as_str()).unwrap_or("");
    match kind {
        "init_ok" => {
            apply_mutation(|t| t.note_init_ok(script_id));
        }
        "init_fail" => {
            let msg = payload.get("message").and_then(|x| x.as_str()).unwrap_or("");
            let changed = apply_mutation_ret(|t| {
                let c = t.note_init_fail(script_id, msg);
                (c, c)
            }).unwrap_or(false);
            if changed {
                log(&format!("[sources][health] {script_id} 初始化失败已记录"));
            }
        }
        "manual_result" => {
            let init_ok = payload.get("initOk").and_then(|x| x.as_bool()).unwrap_or(false);
            let init_err = payload.get("initError").and_then(|x| x.as_str()).unwrap_or("");
            let mut results: Vec<(String, bool, String)> = Vec::new();
            if let Some(arr) = payload.get("results").and_then(|x| x.as_array()) {
                for r in arr {
                    let lx = r.get("lx").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    if !matches!(lx.as_str(), "wy" | "kg" | "tx" | "kw" | "mg") {
                        continue;
                    }
                    let ok = r.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                    let rsn = r.get("reason").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    results.push((lx, ok, rsn));
                }
            }
            let summary_log = results
                .iter()
                .map(|(lx, ok, rsn)| format!("{}={}{}", lx, if *ok { "ok" } else { "fail" }, if rsn.is_empty() { String::new() } else { format!("({rsn})") }))
                .collect::<Vec<_>>()
                .join(", ");
            apply_mutation(|t| t.apply_manual_probe(script_id, init_ok, init_err, &results));
            log(&format!("[sources][health] {script_id} 手动检测完成 initOk={init_ok} [{summary_log}]"));
        }
        _ => {}
    }
    table()
        .lock()
        .ok()
        .and_then(|g| g.items.get(script_id).map(|e| e.to_json()))
        .unwrap_or(Value::Null)
}

// ---------------------------------------------------------------- 脚本 URL 归因（不改 AudioStream 结构）

pub fn register_script_urls(script_id: &str, lx: &str, streams: &[AudioStream]) {
    if streams.is_empty() {
        return;
    }
    let Ok(mut u) = url_map().lock() else { return };
    let now = Instant::now();
    if u.len() >= URL_MAP_SOFT_CAP {
        u.retain(|_, (_, _, t)| now.duration_since(*t) < URL_TTL);
    }
    if u.len() > URL_MAP_HARD_CAP {
        let mut by_age: Vec<(String, Instant)> = u.iter().map(|(k, (_, _, t))| (k.clone(), *t)).collect();
        by_age.sort_by_key(|(_, t)| *t);
        let to_drop = u.len() - URL_MAP_HARD_CAP;
        for (k, _) in by_age.into_iter().take(to_drop) {
            u.remove(&k);
        }
    }
    for s in streams {
        u.insert(s.url.clone(), (script_id.to_string(), lx.to_string(), now));
    }
}

/// 在下载预检/下载或在线预检的失败与成功点调用；非脚本链接直接忽略。
pub fn note_stream_url_result(url: &str, ok: bool, reason: &str) {
    let found = {
        let Ok(mut u) = url_map().lock() else { return };
        match u.get(url) {
            Some((sid, lx, t)) if t.elapsed() < URL_TTL => Some((sid.clone(), lx.clone())),
            Some(_) => {
                u.remove(url);
                None
            }
            None => None,
        }
    };
    if let Some((sid, lx)) = found {
        if ok {
            log(&format!("[sources][health] 脚本链接实测可用 sid={sid} lx={lx}"));
        } else {
            log(&format!(
                "[sources][health] 脚本链接实测失败 sid={sid} lx={lx} reason={}",
                humanize_reason(reason, reason)
            ));
        }
        apply_mutation(|t| t.note_stream_result(&sid, &lx, ok, reason));
    }
}

/// 手动检测：严格 Range 64KB + HTTP 200/206 + 音频魔数预检（带公网 SSRF 与重定向校验）。
pub fn probe_audio_url(url: &str, referer: &str) -> Result<Value, String> {
    crate::sources::protocol::validate_url(&Value::String(url.to_string()))?;
    crate::sources::bridge::ensure_public_url(url)?;

    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(12))
        .user_agent(crate::download::http::UA_PC)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("重定向次数过多");
            }
            if let Err(e) = crate::sources::bridge::ensure_public_url(attempt.url().as_str()) {
                return attempt.error(format!("重定向目标被拒绝: {e}"));
            }
            attempt.follow()
        }))
        .build()
        .map_err(|e| format!("创建预检客户端失败: {e}"))?;

    // 手动检测只把结论写进 health（前端拿到结果后走 manual_result 汇总上报），
    // 不在这里逐平台调用 note_stream_url_result，避免一次检测里中间档位失败刷高计数。
    match crate::online::probe_url(&client, url, referer) {
        Ok(Some(ext)) => Ok(json!({ "ok": true, "format": ext, "message": format!("预检通过（{ext}）") })),
        Ok(None) => Ok(json!({ "ok": false, "format": Value::Null, "message": "链接返回的不是音频" })),
        Err(e) => Ok(json!({ "ok": false, "format": Value::Null, "message": humanize_reason(&e, &e) })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rights_and_cancel_errors_are_not_counted() {
        for s in [
            "无版权",
            "该歌曲需要付费",
            "VIP 专享",
            "歌曲已下架",
            "未找到该歌曲",
            "当前音源未声明 tx",
            "Cancel request",
            "取消请求",
        ] {
            assert!(!is_countable_resolve_error(s), "不应计为脚本失效: {s}");
        }
        for s in ["音源请求超时（20s）", "返回结果不是 URL 字符串", "脚本未返回可用地址", "音源桥通道已断开"] {
            assert!(is_countable_resolve_error(s), "应计为可疑: {s}");
        }
    }

    #[test]
    fn passive_threshold_and_verified_recovery() {
        let mut t = HealthTable::default();
        t.note_init_ok("s1");
        assert_eq!(t.items["s1"].status, "loaded");

        // 前 2 次失败不亮异常徽标
        t.note_stream_result("s1", "tx", false, "服务器返回 522");
        t.note_stream_result("s1", "tx", false, "服务器返回 522");
        assert_eq!(t.items["s1"].status, "loaded");
        assert!(t.items["s1"].platforms_bad.is_empty());

        // 第 3 次同平台失败 → partial，且原因含 522
        t.note_stream_result("s1", "tx", false, "服务器返回 522");
        assert_eq!(t.items["s1"].status, "partial");
        assert_eq!(t.items["s1"].platforms_bad, vec!["tx".to_string()]);
        assert!(t.items["s1"].reason.contains("522"), "reason={}", t.items["s1"].reason);

        // 取链成功但链接未实测（try_resolve 阶段）不会清零；只有真实音频成功才清零
        t.note_stream_result("s1", "wy", true, "");
        assert_eq!(t.items["s1"].status, "partial", "其它平台仍坏时应保持部分异常");
        assert_eq!(t.items["s1"].consecutive_fails, 0);

        t.note_stream_result("s1", "tx", true, "");
        assert_eq!(t.items["s1"].status, "ok");
        assert!(t.items["s1"].platforms_bad.is_empty());
        assert_eq!(t.items["s1"].reason, "");
    }

    #[test]
    fn multi_platform_failures_become_failed_and_manual_probe_is_authoritative() {
        let mut t = HealthTable::default();
        t.note_init_fail("s2", "Unexpected token '<'");
        assert_eq!(t.items["s2"].status, "init_failed");
        assert!(t.items["s2"].reason.contains("初始化失败"));

        // 手动检测：初始化成功，wy 通过、tx/kg 失败 → failed（多平台坏）
        let results = vec![
            ("wy".to_string(), true, String::new()),
            ("tx".to_string(), false, "链接服务器返回 HTTP 522".to_string()),
            ("kg".to_string(), false, "取链请求超时（20s）".to_string()),
        ];
        t.apply_manual_probe("s2", true, "", &results);
        assert_eq!(t.items["s2"].status, "failed");
        assert!(t.items["s2"].reason.contains("QQ音乐"));
        assert!(t.items["s2"].reason.contains("网易云") == false);

        // 部分恢复 → partial；全部通过 → ok
        t.apply_manual_probe("s2", true, "", &[
            ("wy".to_string(), true, String::new()),
            ("tx".to_string(), true, String::new()),
            ("kg".to_string(), false, "链接返回的不是音频".to_string()),
        ]);
        assert_eq!(t.items["s2"].status, "partial");

        // 本轮未测 kg（跳过）→ 保留 kg 历史坏标记，不被误洗白为 ok
        t.apply_manual_probe("s2", true, "", &[
            ("wy".to_string(), true, String::new()),
            ("tx".to_string(), true, String::new()),
        ]);
        assert_eq!(t.items["s2"].status, "partial");
        assert_eq!(t.items["s2"].platforms_bad, vec!["kg".to_string()]);

        // 把 kg 也实测通过后 → ok
        t.apply_manual_probe("s2", true, "", &[
            ("kg".to_string(), true, String::new()),
        ]);
        assert_eq!(t.items["s2"].status, "ok");
    }

    #[test]
    fn url_attribution_only_hits_registered_script_urls() {
        url_map().lock().unwrap().clear();
        let s = AudioStream {
            url: "https://cdn.example.test/song.flac?token=abc".into(),
            quality: crate::download::Quality::Lossless,
            ext: "flac".into(),
            referer: "https://y.qq.com/".into(),
            ua: String::new(),
        };
        register_script_urls("script-reg", "tx", std::slice::from_ref(&s));
        assert!(url_map().lock().unwrap().contains_key(&s.url));
        assert!(!url_map().lock().unwrap().contains_key("https://cdn.example.test/other.mp3"));
        clear_for_scripts(&["script-reg".to_string()]);
        assert!(!url_map().lock().unwrap().contains_key(&s.url));
    }
}
