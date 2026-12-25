//! 更新检测与更新说明缓存统一层。
//!
//! ## 目标模型（2026-12-25 用户定案）
//!
//! 1. **打开应用 / 打开 AU「关于」弹窗：只读本地缓存**，绝不发起说明拉取或版本检测网络请求；
//! 2. **仅当后台定时/启动检测或用户手动点「检查更新」时，才做版本检测**：
//!    - 后台启动检测：24 小时节流（延迟 6s 执行；20s 内防重复）；
//!    - 手动「检查更新」：强制可突破 24h 节流，但 20 秒防连点；
//! 3. **检测到新版本时直接复用 `releases/latest` 响应里自带的完整 `body` 落盘**：
//!    不再为说明发第二次 `releases/tags/...` 请求（0 额外说明请求）。
//!    先写缓存成功落盘，再由调用方 emit 事件，保证前端收到通知时缓存里已经有正文；
//! 4. **按版本分桶** `notes_by_version`：新版本只写新桶，绝不覆盖当前运行版本的桶；
//! 5. **当前版本内置快照兜底**（`include_str!("../../release-notes.md")`）：
//!    仅在当前版本桶为空时本地补入（零网络），且永不覆盖已有的在线缓存条目。
//!
//! 缓存独立存 `<数据目录>/update-notes-cache.json`（原子写 + `.bak` + `.corrupt-*` 恢复），
//! 不放进 `settings.json`：避开偏好防抖/水合竞态，也不污染用户偏好文件。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use tauri::Emitter;

use super::updatecheck::{
    bundled_notes_for, check_once, release_page_for_version, short_notes_of, CheckResult, Ver,
    CURRENT_VERSION, MAX_NOTE_CHARS,
};

/// 后台（自动）版本检测节流窗口：24 小时
pub const AUTO_THROTTLE_MS: i64 = 24 * 60 * 60 * 1000;
/// 手动触发（含启动后立刻点检查）防连点窗口：20 秒
pub const MANUAL_COOLDOWN_MS: i64 = 20 * 1000;
/// 最多保留的版本说明桶数（当前版本与待升级版本桶受保护，不会被裁掉）
pub const MAX_NOTES_VERSIONS: usize = 16;
const CACHE_FILE_NAME: &str = "update-notes-cache.json";

// ---------------------------------------------------------------- 数据结构

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NoteEntry {
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `"network"` | `"bundled"` | `"legacy"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KnownLatest {
    pub version: String,
    pub url: String,
    pub published: String,
    #[serde(default)]
    pub setup_url: String,
    #[serde(default)]
    pub portable_url: String,
    #[serde(default)]
    pub setup_sha256: String,
    #[serde(default)]
    pub portable_sha256: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCacheData {
    /// 上次**实际发起网络请求**的时刻（Unix 毫秒）。成功失败都记，防网络故障时每次启动重试轰炸。
    #[serde(default)]
    pub last_check_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_known_latest: Option<KnownLatest>,
    #[serde(default)]
    pub notes_by_version: BTreeMap<String, NoteEntry>,
}

pub struct CheckOutcome {
    pub result: CheckResult,
    pub throttled: bool,
    pub snapshot: Value,
}

// ---------------------------------------------------------------- 纯函数：节流判定

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckDecision {
    RunNetwork,
    SkipBackgroundThrottled,
    SkipManualCooldown,
}

/// 节流决策（纯函数）。时钟回拨时 `elapsed` 取 0（按「刚查过」处理，宁可少查不可轰炸）。
pub fn decide_check(now_ms: i64, last_check_at: i64, force_manual: bool) -> CheckDecision {
    if last_check_at <= 0 {
        return CheckDecision::RunNetwork;
    }
    let elapsed = (now_ms - last_check_at).max(0);
    if elapsed < MANUAL_COOLDOWN_MS {
        return CheckDecision::SkipManualCooldown;
    }
    if !force_manual && elapsed < AUTO_THROTTLE_MS {
        return CheckDecision::SkipBackgroundThrottled;
    }
    CheckDecision::RunNetwork
}

// ---------------------------------------------------------------- 纯函数：清洗、迁移、缓存合并

fn ver_of(s: &str) -> Option<Ver> {
    Ver::parse(s)
}

fn normalize_ver(s: &str) -> Option<String> {
    let v = ver_of(s)?;
    Some(format!("{}.{}.{}", v.major, v.minor, v.patch))
}

fn clean_str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn https_url_field(v: &Value, key: &str) -> Option<String> {
    clean_str_field(v, key).filter(|s| s.starts_with("https://"))
}

/// 从任意 JSON 值逐字段容错解析缓存：单个脏字段/脏桶只丢弃它自己，绝不拖垮整份健康缓存。
pub fn parse_cache_value(v: &Value, current_version: &str) -> UpdateCacheData {
    let last_check_at = v
        .get("lastCheckAt")
        .and_then(|x| x.as_f64())
        .map(|x| x as i64)
        .unwrap_or(0)
        .max(0);
    let mut data = UpdateCacheData {
        last_check_at,
        ..Default::default()
    };

    if let Some(obj) = v.get("notesByVersion").and_then(|x| x.as_object()) {
        for (k, val) in obj {
            let Some(ver) = normalize_ver(k) else { continue };
            let Some(notes) = clean_str_field(val, "notes") else { continue };
            let notes: String = notes.chars().take(MAX_NOTE_CHARS).collect();
            data.notes_by_version.insert(
                ver,
                NoteEntry {
                    notes,
                    published: clean_str_field(val, "published"),
                    url: https_url_field(val, "url"),
                    source: clean_str_field(val, "source"),
                },
            );
        }
    }

    if let Some(kl) = v.get("lastKnownLatest").and_then(|x| x.as_object()) {
        let ver_raw = kl.get("version").and_then(|x| x.as_str()).unwrap_or("");
        if let Some(version) = normalize_ver(ver_raw) {
            let s = |key: &str| {
                kl.get(key)
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            data.last_known_latest = Some(KnownLatest {
                version,
                url: s("url"),
                published: s("published"),
                setup_url: s("setupUrl"),
                portable_url: s("portableUrl"),
                setup_sha256: s("setupSha256"),
                portable_sha256: s("portableSha256"),
            });
        }
    }

    let protected = data.last_known_latest.as_ref().map(|k| k.version.clone());
    prune_notes(&mut data.notes_by_version, current_version, protected.as_deref());
    data
}

/// 桶数超上限时按语义化版本从最旧开始淘汰；当前运行版本与受保护版本桶绝不淘汰。
fn prune_notes(
    notes: &mut BTreeMap<String, NoteEntry>,
    current_version: &str,
    protected: Option<&str>,
) {
    let cur_key = normalize_ver(current_version);
    while notes.len() > MAX_NOTES_VERSIONS {
        let victim = notes
            .keys()
            .filter(|k| Some((*k).clone()) != cur_key && Some(k.as_str()) != protected)
            .min_by(|a, b| {
                let va = ver_of(a).unwrap_or(Ver { major: 0, minor: 0, patch: 0 });
                let vb = ver_of(b).unwrap_or(Ver { major: 0, minor: 0, patch: 0 });
                va.cmp(&vb).then_with(|| a.cmp(b))
            })
            .cloned();
        match victim {
            Some(k) => {
                notes.remove(&k);
            }
            None => break,
        }
    }
}

/// 启动一次性整理：迁移旧 settings 缓存键（只补空桶）、本地内置快照补当前版本空桶、
/// 清理过期的待升级指针（版本号 <= 当前编译版本，说明已经升级过了）。
/// 全程零网络。返回是否修改了 `data`。
pub fn sanitize_and_prepare(
    data: &mut UpdateCacheData,
    current_version: &str,
    legacy_settings: Option<&Value>,
) -> bool {
    let mut dirty = false;

    if let Some(settings) = legacy_settings {
        // 1) 迁移上一版的按版本分桶缓存（只在目标桶不存在时补入）
        if let Some(obj) = settings.get("releaseNotesByVersion").and_then(|x| x.as_object()) {
            for (k, val) in obj {
                let Some(ver) = normalize_ver(k) else { continue };
                let Some(notes) = clean_str_field(val, "notes") else { continue };
                if data.notes_by_version.contains_key(&ver) {
                    continue;
                }
                data.notes_by_version.insert(
                    ver,
                    NoteEntry {
                        notes: notes.chars().take(MAX_NOTE_CHARS).collect(),
                        published: clean_str_field(val, "published"),
                        url: https_url_field(val, "url"),
                        source: Some("legacy".into()),
                    },
                );
                dirty = true;
            }
        }
        // 2) 更早的单槽位 lastUpdateNotes
        if let Some(l) = settings.get("lastUpdateNotes") {
            if let (Some(ver), Some(notes)) = (
                l.get("version")
                    .and_then(|x| x.as_str())
                    .and_then(normalize_ver),
                clean_str_field(l, "notes"),
            ) {
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    data.notes_by_version.entry(ver)
                {
                    slot.insert(NoteEntry {
                        notes: notes.chars().take(MAX_NOTE_CHARS).collect(),
                        published: None,
                        url: None,
                        source: Some("legacy".into()),
                    });
                    dirty = true;
                }
            }
        }
    }

    // 3) 内置快照本地补空桶（零网络，绝不覆盖已有的 online 条目）
    if let Some(body) = bundled_notes_for(current_version) {
        if let std::collections::btree_map::Entry::Vacant(slot) =
            data.notes_by_version.entry(current_version.to_string())
        {
            slot.insert(NoteEntry {
                notes: body,
                published: None,
                url: Some(release_page_for_version(current_version)),
                source: Some("bundled".into()),
            });
            dirty = true;
        }
    }

    // 4) 清理已不新于当前版本的待升级指针（升级完成后旧「待升级」卡片自动消失）
    let stale = match (&data.last_known_latest, ver_of(current_version)) {
        (Some(k), Some(cur)) => match ver_of(&k.version) {
            Some(v) => v <= cur,
            None => true,
        },
        (None, _) => false,
        (Some(_), None) => false,
    };
    if stale {
        data.last_known_latest = None;
        dirty = true;
    }

    let protected = data.last_known_latest.as_ref().map(|k| k.version.clone());
    let before = data.notes_by_version.len();
    prune_notes(&mut data.notes_by_version, current_version, protected.as_deref());
    if data.notes_by_version.len() != before {
        dirty = true;
    }

    dirty
}

/// 把一次真实网络检测结果应用到缓存（纯函数）：
/// - Update：正文写 `latest` 自己的桶 + 更新 `last_known_latest`；
/// - UpToDate：清空 `last_known_latest`（保留所有版本正文缓存）；
/// - Failed：正文与 `last_known_latest` 完全不动（离线/限流不清空已知信息）。
pub fn apply_network_result(data: &mut UpdateCacheData, result: &CheckResult) {
    match result {
        CheckResult::Update {
            latest,
            url,
            notes_full,
            published,
            setup_url,
            portable_url,
            setup_sha256,
            portable_sha256,
            ..
        } => {
            let version = normalize_ver(latest).unwrap_or_else(|| latest.clone());
            if !notes_full.trim().is_empty() {
                data.notes_by_version.insert(
                    version.clone(),
                    NoteEntry {
                        notes: notes_full.clone(),
                        published: if published.trim().is_empty() {
                            None
                        } else {
                            Some(published.clone())
                        },
                        url: if url.starts_with("https://") {
                            Some(url.clone())
                        } else {
                            None
                        },
                        source: Some("network".into()),
                    },
                );
            }
            data.last_known_latest = Some(KnownLatest {
                version: version.clone(),
                url: url.clone(),
                published: published.clone(),
                setup_url: setup_url.clone(),
                portable_url: portable_url.clone(),
                setup_sha256: setup_sha256.clone(),
                portable_sha256: portable_sha256.clone(),
            });
            prune_notes(&mut data.notes_by_version, CURRENT_VERSION, Some(&version));
        }
        CheckResult::UpToDate => {
            data.last_known_latest = None;
        }
        CheckResult::Failed(msg) => {
            crate::logger::log(&format!(
                "[版本检查] 网络检查失败（{}），保留本地缓存与已知待升级信息",
                msg
            ));
        }
    }
}

/// 从本地数据构造待升级的 `CheckResult::Update`（仅当 `last_known_latest` 确实 > 当前版本且说明非空）。
pub fn cached_update_result(data: &UpdateCacheData, current_version: &str) -> CheckResult {
    if let Some(k) = &data.last_known_latest {
        let newer = matches!((ver_of(&k.version), ver_of(current_version)), (Some(a), Some(b)) if a > b);
        if newer {
            if let Some(entry) = data.notes_by_version.get(&k.version) {
                if !entry.notes.trim().is_empty() {
                    return CheckResult::Update {
                        latest: k.version.clone(),
                        current: current_version.to_string(),
                        url: k.url.clone(),
                        notes: short_notes_of(&entry.notes),
                        notes_full: entry.notes.clone(),
                        published: k.published.clone(),
                        setup_url: k.setup_url.clone(),
                        portable_url: k.portable_url.clone(),
                        setup_sha256: k.setup_sha256.clone(),
                        portable_sha256: k.portable_sha256.clone(),
                    };
                }
            }
        }
    }
    CheckResult::UpToDate
}

/// 供「打开 AU 弹窗 / 前端初始化」读取的纯本地快照（零网络）。
pub fn build_snapshot_for(
    data: &UpdateCacheData,
    current_version: &str,
    is_checking: bool,
) -> Value {
    let entry = data.notes_by_version.get(current_version);
    let current_notes = entry
        .map(|e| e.notes.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| bundled_notes_for(current_version))
        .unwrap_or_default();
    let current_published = entry.and_then(|e| e.published.clone()).unwrap_or_default();
    let current_url = entry
        .and_then(|e| e.url.clone())
        .unwrap_or_else(|| release_page_for_version(current_version));

    let pending_update = match cached_update_result(data, current_version) {
        CheckResult::Update {
            latest,
            current,
            url,
            notes,
            notes_full,
            published,
            setup_url,
            portable_url,
            setup_sha256,
            portable_sha256,
        } => json!({
            "check": "update",
            "latest": latest,
            "current": current,
            "url": url,
            "notes": notes,
            "notesFull": notes_full,
            "published": published,
            "setupUrl": setup_url,
            "portableUrl": portable_url,
            "setupSha256": setup_sha256,
            "portableSha256": portable_sha256,
        }),
        _ => Value::Null,
    };

    json!({
        "currentVersion": current_version,
        "currentNotes": current_notes,
        "currentPublished": current_published,
        "currentUrl": current_url,
        "pendingUpdate": pending_update,
        "lastCheckAt": data.last_check_at,
        "isChecking": is_checking,
    })
}

// ---------------------------------------------------------------- 运行时全局与 IO

struct Runtime {
    path: PathBuf,
    data: RwLock<UpdateCacheData>,
    /// 串行化所有网络检测：后来的调用拿到锁后会重新读 `last_check_at`，
    /// 从而自动命中 20s/24h 节流返回刚才那次的结果 —— 天然实现「在飞去重」。
    check_lock: Mutex<()>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn save_to_path(path: &Path, data: &UpdateCacheData) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(data)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::state::write_json_with_backup(path, &bytes)
}

fn persist(rt: &Runtime, data: &UpdateCacheData) {
    if let Err(e) = save_to_path(&rt.path, data) {
        crate::logger::log(&format!("[版本检查] 写 {} 失败: {e}", rt.path.display()));
    }
}

/// 在 Tauri `setup` 中尽早调用（`app.manage` 之后）：加载磁盘缓存、迁移旧键、本地补内置快照、落盘一次。
/// 纯本地操作，绝不发起网络请求。
pub fn init(dir: PathBuf, legacy_settings: &Value) {
    let path = dir.join(CACHE_FILE_NAME);
    let (loaded, _) = crate::state::read_with_backup(&path, |v| {
        Some(parse_cache_value(v, CURRENT_VERSION))
    });
    let mut data = loaded.unwrap_or_default();
    sanitize_and_prepare(&mut data, CURRENT_VERSION, Some(legacy_settings));
    let _ = RUNTIME.set(Runtime {
        path: path.clone(),
        data: RwLock::new(data.clone()),
        check_lock: Mutex::new(()),
    });
    // 首次建文件、迁移旧键、从 .bak 恢复或内置补桶后落盘一次，之后全部健康读内存
    if let Some(rt) = RUNTIME.get() {
        persist(rt, &data);
    }
}

/// 纯本地快照读取（同步内存读 + 内置快照兜底，零网络、零磁盘 IO）。
pub fn local_snapshot() -> Value {
    if let Some(rt) = RUNTIME.get() {
        let d = rt.data.read().unwrap_or_else(|e| e.into_inner());
        return build_snapshot_for(&d, CURRENT_VERSION, IN_FLIGHT.load(Ordering::Acquire));
    }
    build_snapshot_for(&UpdateCacheData::default(), CURRENT_VERSION, false)
}

struct InFlightGuard;
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// 统一版本检测入口。`force_manual=false` 走 24h 节流（后台启动用）；`force_manual=true` 供手动「检查更新」（20s 防连点）。
/// 调用方必须在阻塞线程或 `spawn_blocking` 中执行（内部含阻塞 HTTP 与文件 fsync）。
pub fn run_update_check(force_manual: bool) -> CheckOutcome {
    let Some(rt) = RUNTIME.get() else {
        return CheckOutcome {
            result: CheckResult::Failed("更新缓存未初始化".into()),
            throttled: false,
            snapshot: local_snapshot(),
        };
    };

    // 锁内重新读取时间戳：排队等在飞请求完成后再判断节流，自动合并重复请求
    let _serial = rt.check_lock.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    let last_at = {
        let d = rt.data.read().unwrap_or_else(|e| e.into_inner());
        d.last_check_at
    };
    let decision = decide_check(now, last_at, force_manual);

    if decision != CheckDecision::RunNetwork {
        let reason = if decision == CheckDecision::SkipManualCooldown {
            format!("距上次检测不足 {} 秒（防连点）", MANUAL_COOLDOWN_MS / 1000)
        } else {
            format!("距上次检测不足 {} 小时（24h 节流）", AUTO_THROTTLE_MS / 3600000)
        };
        crate::logger::log(&format!("[版本检查] 跳过联网：{reason}，直接使用本地缓存"));
        let d = rt.data.read().unwrap_or_else(|e| e.into_inner());
        let result = cached_update_result(&d, CURRENT_VERSION);
        let snapshot = build_snapshot_for(&d, CURRENT_VERSION, IN_FLIGHT.load(Ordering::Acquire));
        return CheckOutcome {
            result,
            throttled: true,
            snapshot,
        };
    }

    // 发起前先记 `last_check_at` 并落盘：成功/失败都计节流，防止断网/限流时每次重启反复轰炸
    {
        let mut d = rt.data.write().unwrap_or_else(|e| e.into_inner());
        d.last_check_at = now;
        persist(rt, &d);
    }

    IN_FLIGHT.store(true, Ordering::Release);
    let _flag = InFlightGuard;
    let result = check_once();
    drop(_flag);
    crate::logger::log(&format!("[版本检查] {}", result.describe()));

    let mut d = rt.data.write().unwrap_or_else(|e| e.into_inner());
    apply_network_result(&mut d, &result);
    persist(rt, &d);
    let snapshot = build_snapshot_for(&d, CURRENT_VERSION, false);
    CheckOutcome {
        result,
        throttled: false,
        snapshot,
    }
}

/// 统一向前端广播缓存快照；若当前存在待升级版本（含节流时从本地缓存恢复的），发 `update-available`。
pub fn emit_outcome(app: &tauri::AppHandle, outcome: &CheckOutcome) {
    let _ = app.emit("update-cache-changed", outcome.snapshot.clone());
    if matches!(outcome.result, CheckResult::Update { .. }) {
        let _ = app.emit(
            "update-available",
            crate::commands::update_result_json(outcome.result.clone()),
        );
    }
}

/// 手动 `update_check` 命令返回给前端的 JSON（带 `throttled` 标记时前端能区分「真已是最新」与「防连点跳过」）。
pub fn manual_result_json(outcome: &CheckOutcome) -> Value {
    let mut j = crate::commands::update_result_json(outcome.result.clone());
    if outcome.throttled {
        j["throttled"] = json!(true);
        if j.get("check").and_then(|x| x.as_str()) == Some("up-to-date") {
            j["message"] = json!("20 秒内已检查过，请稍候再试（防连点保护，当前已是最新或展示本地缓存）");
        }
    }
    j
}

/// 启动后台检测（独立线程，延迟 6s 让规则热更新先跑；内部带 24h 节流，命中节流则零网络直接恢复本地提示）。
pub fn spawn_startup_check(app: tauri::AppHandle) {
    let _ = std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(6));
            let outcome = run_update_check(false);
            emit_outcome(&app, &outcome);
        });
}

// ---------------------------------------------------------------- 单测（纯逻辑 + 临时目录落盘，零网络）

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn update_for(tag: &str, body: &str) -> CheckResult {
        let v = json!({
            "tag_name": tag,
            "html_url": format!("https://github.com/wunian-dev/aurora-music/releases/tag/{tag}"),
            "body": body,
            "published_at": "2026-12-25T00:00:00Z",
            "draft": false,
            "prerelease": false,
            "assets": [
                { "name": "Aurora-Music-Setup.exe", "browser_download_url": "https://github.com/wunian-dev/aurora-music/releases/download/x/setup.exe", "digest": "sha256:abc" },
                { "name": "Aurora-Music-Portable.exe", "browser_download_url": "https://github.com/wunian-dev/aurora-music/releases/download/x/port.exe" }
            ]
        });
        super::super::updatecheck::compare_release(&v, CURRENT_VERSION)
    }

    #[test]
    fn throttle_rules_cover_24h_auto_20s_manual_and_clock_skew() {
        let base = 1_700_000_000_000i64;
        assert_eq!(decide_check(base, 0, false), CheckDecision::RunNetwork);
        assert_eq!(decide_check(base, 0, true), CheckDecision::RunNetwork);
        // 10 秒：手动/自动都跳过
        assert_eq!(decide_check(base + 10_000, base, true), CheckDecision::SkipManualCooldown);
        assert_eq!(decide_check(base + 10_000, base, false), CheckDecision::SkipManualCooldown);
        // 1 小时：手动放行、自动仍被 24h 节流
        assert_eq!(decide_check(base + 3_600_000, base, true), CheckDecision::RunNetwork);
        assert_eq!(decide_check(base + 3_600_000, base, false), CheckDecision::SkipBackgroundThrottled);
        // 25 小时：两者都放行
        assert_eq!(decide_check(base + 25 * 3_600_000, base, false), CheckDecision::RunNetwork);
        // 时钟回拨：按刚查过处理，不轰炸
        assert_eq!(decide_check(base - 50_000, base, false), CheckDecision::SkipManualCooldown);
    }

    #[test]
    fn detected_new_version_caches_full_notes_in_own_bucket_before_emit() {
        let mut data = UpdateCacheData::default();
        sanitize_and_prepare(&mut data, CURRENT_VERSION, None);
        let full = "### 新增\n- 特性1\n".to_string() + &(1..=12).map(|i| format!("- 项{i}")).collect::<Vec<_>>().join("\n");
        let r = update_for("v99.0.0", &full);
        assert!(matches!(r, CheckResult::Update { .. }));
        apply_network_result(&mut data, &r);

        let entry = data.notes_by_version.get("99.0.0").expect("新版本桶必须写入");
        assert_eq!(entry.notes.lines().count(), full.lines().count(), "必须存完整说明而非前 8 行摘要");
        assert_eq!(data.last_known_latest.as_ref().unwrap().version, "99.0.0");

        // 当前运行版本桶不受影响
        let snap = build_snapshot_for(&data, CURRENT_VERSION, false);
        assert_eq!(snap["pendingUpdate"]["check"], json!("update"));
        assert_eq!(snap["pendingUpdate"]["latest"], json!("99.0.0"));
        assert_eq!(snap["pendingUpdate"]["setupUrl"], json!("https://github.com/wunian-dev/aurora-music/releases/download/x/setup.exe"));
        assert_eq!(snap["currentVersion"], json!(CURRENT_VERSION));
        assert!(!snap["currentNotes"].as_str().unwrap().is_empty(), "当前版本说明仍来自本版本桶");
    }

    #[test]
    fn after_upgrade_precached_bucket_serves_current_and_old_pending_disappears() {
        let mut data = UpdateCacheData::default();
        sanitize_and_prepare(&mut data, CURRENT_VERSION, None);
        apply_network_result(&mut data, &update_for("v99.1.0", "### 修复\n- 新版本修好了\n- 第二行"));

        // 模拟尚未重启更新缓存整理：快照层本身也不把 <= current 当待升级
        let snap_after_upgrade = build_snapshot_for(&data, "99.1.0", false);
        assert_eq!(snap_after_upgrade["pendingUpdate"], Value::Null, "已升级到目标版本后不得再显示为待升级");
        assert_eq!(snap_after_upgrade["currentNotes"], json!("### 修复\n- 新版本修好了\n- 第二行"));

        // 启动整理把过期 last_known_latest 清掉并落盘
        let dirty = sanitize_and_prepare(&mut data, "99.1.0", None);
        assert!(dirty && data.last_known_latest.is_none());
        // 原旧版本桶仍保留，互不覆盖
        assert!(data.notes_by_version.contains_key(CURRENT_VERSION));
    }

    #[test]
    fn failed_network_preserves_cache_up_to_date_clears_only_pending_pointer() {
        let mut data = UpdateCacheData::default();
        sanitize_and_prepare(&mut data, CURRENT_VERSION, None);
        apply_network_result(&mut data, &update_for("v99.2.0", "- 新增 A"));

        apply_network_result(&mut data, &CheckResult::Failed("服务器返回 403".into()));
        assert!(data.last_known_latest.is_some(), "网络失败不得清空已知待升级信息");
        assert_eq!(data.notes_by_version.get("99.2.0").unwrap().notes, "- 新增 A");

        apply_network_result(&mut data, &CheckResult::UpToDate);
        assert!(data.last_known_latest.is_none(), "确认最新后才清空待升级指针");
        assert!(data.notes_by_version.contains_key("99.2.0"), "历史正文缓存保留");
    }

    #[test]
    fn bundled_fills_missing_only_and_never_overwrites_network_entry() {
        let mut data = UpdateCacheData::default();
        assert!(sanitize_and_prepare(&mut data, CURRENT_VERSION, None));
        assert_eq!(
            data.notes_by_version.get(CURRENT_VERSION).unwrap().source.as_deref(),
            Some("bundled")
        );

        // 有在线版本后，再次整理不得用 bundled 覆盖它（不抖动）
        data.notes_by_version.insert(
            CURRENT_VERSION.to_string(),
            NoteEntry {
                notes: "### 在线完整版".into(),
                published: Some("2026-12-25T00:00:00Z".into()),
                url: None,
                source: Some("network".into()),
            },
        );
        assert!(!sanitize_and_prepare(&mut data, CURRENT_VERSION, None));
        assert_eq!(data.notes_by_version.get(CURRENT_VERSION).unwrap().notes, "### 在线完整版");
        assert_eq!(data.notes_by_version.get(CURRENT_VERSION).unwrap().published.as_deref(), Some("2026-12-25T00:00:00Z"));
    }

    #[test]
    fn dirty_fields_legacy_migration_cap_and_disk_roundtrip() {
        // 单条脏数据只丢自己
        let raw = json!({
            "lastCheckAt": 12345,
            "notesByVersion": {
                "2.5.1": { "notes": "好条目", "url": "javascript:evil" },
                "2.5.2": { "notes": 12345 },
                "bad-ver": { "notes": "非法版本键" }
            }
        });
        let parsed = parse_cache_value(&raw, CURRENT_VERSION);
        assert_eq!(parsed.last_check_at, 12345);
        assert_eq!(parsed.notes_by_version.len(), 1);
        assert_eq!(parsed.notes_by_version.get("2.5.1").unwrap().url, None, "非 https url 必须丢弃");

        // 旧 settings 迁移不覆盖已有桶
        let legacy = json!({
            "releaseNotesByVersion": { "2.5.1": { "notes": "不该覆盖" }, "2.5.0": { "notes": "旧版补入" } },
            "lastUpdateNotes": { "version": "2.4.9", "notes": "更旧单槽位" }
        });
        let mut d2 = parsed.clone();
        assert!(sanitize_and_prepare(&mut d2, CURRENT_VERSION, Some(&legacy)));
        assert_eq!(d2.notes_by_version.get("2.5.1").unwrap().notes, "好条目");
        assert_eq!(d2.notes_by_version.get("2.5.0").unwrap().notes, "旧版补入");
        assert_eq!(d2.notes_by_version.get("2.4.9").unwrap().notes, "更旧单槽位");

        // 容量上限保护当前版本与待升级版本
        for i in 0..40 {
            d2.notes_by_version.insert(format!("3.0.{i}"), NoteEntry { notes: format!("n{i}"), published: None, url: None, source: None });
        }
        prune_notes(&mut d2.notes_by_version, CURRENT_VERSION, Some("99.9.9"));
        assert!(d2.notes_by_version.len() <= MAX_NOTES_VERSIONS);
        assert!(d2.notes_by_version.contains_key(CURRENT_VERSION));

        // 原子写 + 备份 + 重读往返
        let dir = std::env::temp_dir().join(format!("aurora-updcache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(CACHE_FILE_NAME);
        save_to_path(&p, &d2).unwrap();
        d2.last_check_at = 99999;
        save_to_path(&p, &d2).unwrap();
        let (loaded, _) = crate::state::read_with_backup(&p, |v| Some(parse_cache_value(v, CURRENT_VERSION)));
        assert_eq!(loaded.unwrap().last_check_at, 99999);
        let _ = std::fs::remove_dir_all(dir);
    }
}
