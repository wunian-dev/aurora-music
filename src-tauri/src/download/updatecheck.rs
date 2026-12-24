//! L2 版本检查：查 GitHub Release，有新版本就提示用户。
//!
//! ## 为什么只「检查 + 提示」，不自动安装
//!
//! 项目的硬口径是「**稳定 > 本地播放 > 网络下载**」。自动静默升级（L3）
//! 要承担：私钥泄露致命风险、升级中断导致软件打不开、独占模式播放中
//! 被杀进程、用户无法回滚。而它换来的只是「省掉下载 + 双击」两步。
//!
//! L2 换来的是「**不用自己去 GitHub 找**」这个真实痛点，且**零风险**：
//!
//! - 不下载安装包（只读一个 JSON）
//! - 不替换任何文件
//! - 不重启进程
//! - 失败只是「没弹提示」，播放和下载完全不受影响
//!
//! ## 为什么不复用 `tauri-plugin-updater`
//!
//! 那个插件自带下载/安装/签名校验整套逻辑，但它的签名机制是给
//! **安装包**用的，配置成本高（密钥、`latest.json`、NSIS 改造）。
//! L2 只需要「版本号对比 + 打开一个链接」，用 `reqwest` 20 行就够，
//! 不引入一整个插件和它带来的维护面。
//!
//! ## 隐私
//!
//! 请求 GitHub 的公开 API 会带上 User-Agent 和你的 IP。**不发送任何
//! 用户标识、不发送安装 ID、不发送使用数据**。GitHub 未认证 API
//! 每小时 60 次/IP，本项目每天最多查一次，远低于限制。

use serde_json::Value;

/// 版本检查地址（GitHub Releases latest）
const LATEST_URL: &str =
    "https://api.github.com/repos/wunian-dev/aurora-music/releases/latest";

/// 项目主页（用户手点「查看更新」以外的兜底入口）
const RELEASES_PAGE: &str = "https://github.com/wunian-dev/aurora-music/releases/latest";

/// 当前编译进去的版本号（与 Cargo.toml / tauri.conf.json 同源）
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");


// ---------------------------------------------------------------- 版本比较

/// 语义化版本号（只取 major.minor.patch，忽略预发布后缀）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Ver {
    /// 解析 `v2.0.0` / `2.0.0` / `2.1` / `2.1.0-beta.1` 这类写法。
    ///
    /// 宽松解析的原因：tag 命名习惯因人而异（有人写 `v`，有人不写）。
    /// 解析不出来返回 `None` —— 调用方据此跳过比较，而不是当成 0.0.0
    /// 然后误报「有新版本」。
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        // 去掉前缀 v / V
        let s = s.strip_prefix(['v', 'V']).unwrap_or(s);

        // 🔴 先按完整形态校验，再切预发布后缀。
        //
        // 顺序不能反：`2026-12-14` 如果先切 `-` 会得到 `2026`，
        // 被解析成 `2026.0.0` —— 一个日期被当成「未来的大版本」，
        // 于是误报「有新版本」。这类误报比漏报更烦人。
        //
        // 规则：主版本段必须是「数字(.数字)*」，且不能为空。
        //      预发布/构建元数据只在「主段合法」时才允许剥离。
        let core = match s.find(['-', '+']) {
            Some(i) => {
                let head = &s[..i];
                let tail = &s[i + 1..];
                // 头部必须自身就是合法的点分段（至少 1 段纯数字）
                if head.is_empty()
                    || !head
                        .split('.')
                        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                {
                    return None;
                }
                // 🔴 后缀不能是「纯数字点分段」——那说明这是日期（`2026-12-14`）
                //    而不是预发布标识（`2.1.0-beta.1`）。预发布必然含字母或
                //    至少不是纯数字日期形态；把日期当版本会导致误报大版本。
                if tail
                    .split(['.', '-'])
                    .all(|p| p.is_empty() || p.chars().all(|c| c.is_ascii_digit()))
                {
                    return None;
                }
                head
            }
            None => s,
        };

        let parts: Vec<&str> = core.split('.').collect();
        // 1~3 段（`2` / `2.1` / `2.1.0`）；超过三段不是版本号
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        let mut nums = Vec::with_capacity(3);
        for p in &parts {
            if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            nums.push(p.parse::<u64>().ok()?);
        }
        Some(Ver {
            major: nums[0],
            minor: nums.get(1).copied().unwrap_or(0),
            patch: nums.get(2).copied().unwrap_or(0),
        })
    }
}

// ---------------------------------------------------------------- 结果

/// 检查结果。**所有失败都在这里表达，不 panic、不抛错。**
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckResult {
    /// 有新版本可用
    Update {
        /// 最新版本号（已规整成 `2.1.0` 形式）
        latest: String,
        /// 当前版本
        current: String,
        /// Release 页面地址（点「查看更新」跳这里）
        url: String,
        /// Release 说明（前 N 行，用于提示里显示要点）
        notes: String,
        /// Release 完整说明（上限 200 行，用于「关于」弹窗的版本更新内容区）
        notes_full: String,
        /// 发布时间（ISO8601）
        published: String,
        /// 安装版安装包直链（Release 资产 `*-Setup.exe`，没有则为空）
        setup_url: String,
        /// 便携版直链（Release 资产 `*-Portable.exe`，没有则为空）
        portable_url: String,
        /// 安装版资产 SHA-256（GitHub asset digest，格式 `sha256:...`，没有则为空）
        setup_sha256: String,
    },
    /// 已是最新
    UpToDate,
    /// 网络/接口失败（静默，不打扰用户）
    Failed(String),
}

impl CheckResult {
    pub fn describe(&self) -> String {
        match self {
            CheckResult::Update { latest, .. } => format!("发现新版本 {latest}"),
            CheckResult::UpToDate => "已是最新版本".into(),
            CheckResult::Failed(e) => format!("版本检查失败: {e}"),
        }
    }
}

// ---------------------------------------------------------------- 主流程

/// 解析 GitHub Release JSON，与当前版本比较。
///
/// 抽成独立函数是为了**能单测**（不需要真的联网）。
pub fn compare_release(release: &Value, current: &str) -> CheckResult {
    let tag = match release.get("tag_name").and_then(|x| x.as_str()) {
        Some(t) if !t.trim().is_empty() => t.trim(),
        _ => return CheckResult::Failed("Release 缺少 tag_name".into()),
    };

    // 草稿 / 预发布不该推给普通用户
    if release.get("draft").and_then(|x| x.as_bool()).unwrap_or(false) {
        return CheckResult::UpToDate;
    }
    if release
        .get("prerelease")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
    {
        return CheckResult::UpToDate;
    }

    let (Some(latest), Some(cur)) = (Ver::parse(tag), Ver::parse(current)) else {
        return CheckResult::Failed(format!("版本号无法解析（tag={tag}, current={current}）"));
    };

    if latest <= cur {
        return CheckResult::UpToDate;
    }

    let url = release
        .get("html_url")
        .and_then(|x| x.as_str())
        .filter(|s| s.starts_with("https://"))
        .unwrap_or(RELEASES_PAGE)
        .to_string();

    // Release 说明只取前 8 行，避免提示条过长
    let notes = release
        .get("body")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .lines()
        .take(8)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    // 完整说明（上限 200 行）：给「关于 Aurora Music」的版本更新内容区用。
    // 提示条仍用上面 8 行版本，保持简洁。
    let notes_full = release
        .get("body")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .lines()
        .take(200)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();

    // 从 release.assets 里挑出安装版 / 便携版直链（browser_download_url）
    let mut setup_url = String::new();
    let mut portable_url = String::new();
    let mut setup_sha256 = String::new();
    if let Some(assets) = release.get("assets").and_then(|x| x.as_array()) {
        for a in assets {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let dl = a
                .get("browser_download_url")
                .and_then(|x| x.as_str())
                .filter(|u| u.starts_with("https://"))
                .unwrap_or("");
            if dl.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if lower.ends_with("-setup.exe") {
                setup_url = dl.to_string();
                setup_sha256 = a
                    .get("digest")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim_start_matches("sha256:")
                    .to_ascii_lowercase();
            } else if lower.ends_with("-portable.exe") {
                portable_url = dl.to_string();
            }
        }
    }

    CheckResult::Update {
        latest: format!("{}.{}.{}", latest.major, latest.minor, latest.patch),
        current: format!("{}.{}.{}", cur.major, cur.minor, cur.patch),
        url,
        notes,
        notes_full,
        published: release
            .get("published_at")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        setup_url,
        portable_url,
        setup_sha256,
    }
}

/// 联网检查一次。**失败返回 `Failed`，不 panic。**
pub fn check_once() -> CheckResult {
    let Ok(client) = crate::download::http::client() else {
        return CheckResult::Failed("网络客户端初始化失败".into());
    };

    let body = match crate::download::http::fetch_bytes(&client, LATEST_URL, "", 512 * 1024) {
        Ok(b) => b,
        Err(e) => return CheckResult::Failed(e.message()),
    };

    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return CheckResult::Failed(format!("返回内容不是 JSON: {e}")),
    };

    // GitHub 限流时返回 403 + message 字段
    if let Some(msg) = v.get("message").and_then(|x| x.as_str()) {
        return CheckResult::Failed(format!("GitHub 接口拒绝: {msg}"));
    }

    compare_release(&v, CURRENT_VERSION)
}

/// 后台检查（启动时调一次）。结果通过回调交给上层（写日志 / 发事件）。
///
/// 用独立线程：`check_once` 是阻塞 IO，不能占 async executor。
pub fn spawn_background_check<F>(on_done: F)
where
    F: FnOnce(CheckResult) + Send + 'static,
{
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            // 延迟 6 秒：让规则同步（3 秒）先跑完，避免两个请求撞在一起
            std::thread::sleep(std::time::Duration::from_secs(6));
            let r = check_once();
            if !matches!(r, CheckResult::UpToDate) {
                crate::logger::log(&format!("[版本检查] {}", r.describe()));
            }
            on_done(r);
        })
        .ok();
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ---- 版本解析

    #[test]
    fn parses_common_shapes() {
        assert_eq!(
            Ver::parse("v2.0.0"),
            Some(Ver { major: 2, minor: 0, patch: 0 })
        );
        assert_eq!(
            Ver::parse("2.1.3"),
            Some(Ver { major: 2, minor: 1, patch: 3 })
        );
        // 缺段按 0
        assert_eq!(Ver::parse("2.1"), Some(Ver { major: 2, minor: 1, patch: 0 }));
        assert_eq!(Ver::parse("3"), Some(Ver { major: 3, minor: 0, patch: 0 }));
        // 预发布 / 构建元数据
        assert_eq!(
            Ver::parse("2.1.0-beta.1"),
            Some(Ver { major: 2, minor: 1, patch: 0 })
        );
        assert_eq!(
            Ver::parse("2.1.0+build5"),
            Some(Ver { major: 2, minor: 1, patch: 0 })
        );
        // 空白
        assert_eq!(Ver::parse("  v2.0.0  "), Ver::parse("2.0.0"));
    }

    #[test]
    fn rejects_garbage_versions() {
        assert_eq!(Ver::parse(""), None);
        assert_eq!(Ver::parse("abc"), None);
        assert_eq!(Ver::parse("1.2.3.4"), None, "四段不是版本号");
        assert_eq!(Ver::parse("2026-12-14"), None, "日期不该被当版本");
        assert_eq!(Ver::parse("v"), None);
    }

    #[test]
    fn version_ordering_is_numeric_not_lexical() {
        // 「10 > 9」必须成立（字符串比较会得出相反结论）
        assert!(Ver::parse("2.10.0") > Ver::parse("2.9.0"));
        assert!(Ver::parse("10.0.0") > Ver::parse("9.9.9"));
        assert!(Ver::parse("2.0.1") > Ver::parse("2.0.0"));
        assert_eq!(Ver::parse("2.0.0"), Ver::parse("v2.0.0"));
    }

    // ---- Release 比较

    fn release(tag: &str, extra: Value) -> Value {
        let mut v = json!({
            "tag_name": tag,
            "html_url": "https://github.com/wunian-dev/aurora-music/releases/tag/x",
            "body": "### 更新\n- 修了个问题",
            "published_at": "2026-12-14T00:00:00Z",
            "draft": false,
            "prerelease": false,
        });
        if let Value::Object(m) = extra {
            for (k, val) in m {
                v[k] = val;
            }
        }
        v
    }

    #[test]
    fn detects_newer_version() {
        let r = compare_release(&release("v2.1.0", json!({})), "2.0.0");
        match r {
            CheckResult::Update { latest, current, url, .. } => {
                assert_eq!(latest, "2.1.0");
                assert_eq!(current, "2.0.0");
                assert!(url.starts_with("https://"));
            }
            other => panic!("应检测到更新，实际: {other:?}"),
        }
    }

    #[test]
    fn same_version_is_up_to_date() {
        assert_eq!(
            compare_release(&release("v2.0.0", json!({})), "2.0.0"),
            CheckResult::UpToDate
        );
    }

    #[test]
    fn older_release_is_up_to_date() {
        // 用户装了更新的版本（比如自己编译的），不该提示降级
        assert_eq!(
            compare_release(&release("v1.9.0", json!({})), "2.0.0"),
            CheckResult::UpToDate
        );
    }

    #[test]
    fn draft_and_prerelease_ignored() {
        assert_eq!(
            compare_release(&release("v9.0.0", json!({ "draft": true })), "2.0.0"),
            CheckResult::UpToDate,
            "草稿不该提示"
        );
        assert_eq!(
            compare_release(&release("v9.0.0", json!({ "prerelease": true })), "2.0.0"),
            CheckResult::UpToDate,
            "预发布不该提示给普通用户"
        );
    }

    #[test]
    fn missing_tag_fails_gracefully() {
        let r = compare_release(&json!({ "body": "x" }), "2.0.0");
        assert!(matches!(r, CheckResult::Failed(_)));
    }

    #[test]
    fn malformed_tag_fails_gracefully() {
        // tag 不是版本号 → Failed（而不是误报有更新）
        let r = compare_release(&release("rules", json!({})), "2.0.0");
        assert!(matches!(r, CheckResult::Failed(_)), "实际: {r:?}");
    }

    #[test]
    fn notes_truncated_to_8_lines() {
        let long_body = (1..=20).map(|i| format!("line{i}")).collect::<Vec<_>>().join("\n");
        let r = compare_release(&release("v2.1.0", json!({ "body": long_body })), "2.0.0");
        match r {
            CheckResult::Update { notes, .. } => {
                assert_eq!(notes.lines().count(), 8, "说明应截到 8 行");
            }
            other => panic!("应检测到更新: {other:?}"),
        }
    }

    #[test]
    fn notes_full_keeps_all_lines_up_to_200() {
        let long_body = (1..=20).map(|i| format!("line{i}")).collect::<Vec<_>>().join("\n");
        let r = compare_release(&release("v2.1.0", json!({ "body": long_body })), "2.0.0");
        match r {
            CheckResult::Update { notes_full, .. } => {
                assert_eq!(notes_full.lines().count(), 20, "完整说明不应被截成 8 行");
                // 上限 200 行
                let huge = (1..=300).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n");
                let r2 = compare_release(&release("v2.1.0", json!({ "body": huge })), "2.0.0");
                match r2 {
                    CheckResult::Update { notes_full, .. } => {
                        assert_eq!(notes_full.lines().count(), 200);
                    }
                    other => panic!("应检测到更新: {other:?}"),
                }
            }
            other => panic!("应检测到更新: {other:?}"),
        }
    }

    #[test]
    fn unsafe_url_falls_back_to_releases_page() {
        let r = compare_release(
            &release("v2.1.0", json!({ "html_url": "javascript:alert(1)" })),
            "2.0.0",
        );
        match r {
            CheckResult::Update { url, .. } => {
                assert!(url.starts_with("https://"), "非 https 必须回退: {url}");
            }
            other => panic!("应检测到更新: {other:?}"),
        }
    }

    #[test]
    fn current_version_is_valid() {
        // 编译时常量必须能被解析，否则每次检查都会 Failed
        assert!(
            Ver::parse(CURRENT_VERSION).is_some(),
            "CURRENT_VERSION={CURRENT_VERSION} 无法解析"
        );
    }
}
