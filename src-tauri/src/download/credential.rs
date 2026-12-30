//! 音源账号凭据：存进**系统凭据管理器**，不落明文 JSON。
//!
//! 为什么不用 `settings.json`：
//! Cookie / authst 等同于账号密码，写在明文 JSON 里能被任何进程读走；
//! 系统凭据管理器（Windows Credential Manager / macOS Keychain /
//! libsecret）有系统级加密和访问控制，是这类数据的正确归属。
//!
//! 设计取舍：
//! - **内存里保留一份**（`CredentialStore`），adapter 每次请求直接读，
//!   不用每首歌都去系统凭据库里查一次（那是有系统调用的，慢）。
//! - 前端永远拿不到凭据原文 —— `status()` 只回「有没有 / 多大 / 何时设置」。
//! - 拿不到凭据不是错误：未登录照样能下免费曲目。

use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// 凭据服务名（在系统凭据管理器里的分组）
const SERVICE: &str = "com.fiveyears.auroramusic.music-source";

/// 一个平台的登录凭据。
///
/// 不同平台需要的字段不一样，但统一用「一堆键值对」承载：
/// - 网易云：`cookie`（`MUSIC_U=...` 整串）
/// - 酷狗：`token` / `userid`（或整串 `cookie`）
/// - QQ 音乐：`uin` + `authst`（拼成 Cookie 用）
///
/// 这样加平台不用改结构体，也不用改凭据库的键。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformCredential {
    pub platform: String,
    /// 显示用的账号名（QQ 号 / 昵称），仅用于 UI 回显，不是机密
    #[serde(default)]
    pub account: String,
    /// 机密字段：cookie / token / authst 等
    #[serde(default)]
    pub fields: HashMap<String, String>,
}

impl PlatformCredential {
    #[allow(dead_code)]
    pub fn new(platform: &str) -> Self {
        Self {
            platform: platform.to_string(),
            account: String::new(),
            fields: HashMap::new(),
        }
    }

    #[allow(dead_code)]
    pub fn with(mut self, key: &str, value: impl Into<String>) -> Self {
        let v = value.into();
        if !v.trim().is_empty() {
            self.fields.insert(key.to_string(), v);
        }
        self
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(|s| s.as_str()).filter(|s| !s.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// 拼成 HTTP `Cookie` 头。缺字段返回 None（= 未登录）。
    pub fn cookie_header(&self) -> Option<String> {
        match self.platform.as_str() {
            // 网易云：用户可能整串粘贴，也可能只给 MUSIC_U
            "netease" => {
                if let Some(c) = self.get("cookie") {
                    return Some(c.to_string());
                }
                // 用户可能只复制值，也可能整行复制成 `MUSIC_U=xxx`，两种都接受
                self.get("MUSIC_U")
                    .map(|u| {
                        if u.contains('=') {
                            format!("{}; os=pc", u.trim_end_matches(';'))
                        } else {
                            format!("MUSIC_U={u}; os=pc")
                        }
                    })
                    .or_else(|| {
                        self.get("MUSIC_U".to_lowercase().as_str())
                            .map(|u| format!("MUSIC_U={u}; os=pc"))
                    })
            }
            // 酷狗：token + userid
            "kugou" => {
                if let Some(c) = self.get("cookie") {
                    return Some(c.to_string());
                }
                match (self.get("token"), self.get("userid")) {
                    (Some(t), Some(u)) => Some(format!("token={t}; userid={u}; KugooID={u}")),
                    (Some(t), None) => Some(format!("token={t}")),
                    _ => None,
                }
            }
            // QQ：uin + authst 直接当 Cookie
            "qqmusic" => {
                if let Some(c) = self.get("cookie") {
                    return Some(c.to_string());
                }
                match (self.get("uin"), self.get("authst")) {
                    (Some(u), Some(a)) => Some(format!("uin={u}; qm_keyst={a}")),
                    _ => None,
                }
            }
            _ => self.get("cookie").map(|s| s.to_string()),
        }
    }

    /// UI 回显用：不暴露任何机密
    pub fn masked_summary(&self) -> String {
        if self.is_empty() {
            return "未登录".into();
        }
        let who = if self.account.is_empty() {
            "已登录".to_string()
        } else {
            // 账号只露头尾，中间打码。🔴 必须按 Unicode 字符切分，绝不能按字节切片
            // （2026-12-30 事故：网易 account 用中文昵称，字节切片 &a[..2] 切在汉字中间直接 panic，
            //  导致后台登录线程在写库前暴毙、不关窗不发事件）。
            let chars: Vec<char> = self.account.chars().collect();
            if chars.len() <= 4 {
                self.account.clone()
            } else {
                let head: String = chars.iter().take(2).collect();
                let tail: String = chars[chars.len() - 2..].iter().collect();
                format!("{head}***{tail}")
            }
        };
        format!("{who} · {} 项凭据", self.fields.len())
    }
}

/// 凭据状态（给前端看，脱敏）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialStatus {
    pub platform: String,
    pub logged_in: bool,
    /// 已脱敏的账号回显
    pub summary: String,
    /// 需要填哪些字段（前端据此渲染输入框）
    pub required_fields: Vec<CredentialField>,
    /// 登录后能解锁什么
    pub unlock_hint: String,
    /// 手动获取凭据的步骤（前端逐步展示，不硬编码在 UI 里）
    pub steps: Vec<CredentialStep>,
    /// 需要打开的平台网页（前端提供「打开登录页」按钮）
    pub login_url: String,
    /// 补充说明（提醒、注意事项）
    pub note: String,
    /// 系统凭据库不可用时的原因（此时只能本次会话内有效）
    #[serde(default)]
    pub vault_error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialField {
    pub key: String,
    pub label: String,
    pub placeholder: String,
    pub secret: bool,
}

/// 每个平台要求哪些字段（前端渲染 + 服务端校验共用一份定义）
pub fn field_spec(platform: &str) -> Vec<CredentialField> {
    let f = |k: &str, l: &str, p: &str, secret: bool| CredentialField {
        key: k.into(),
        label: l.into(),
        placeholder: p.into(),
        secret,
    };
    match platform {
        "netease" => vec![f(
            "cookie",
            "Cookie",
            "MUSIC_U=xxxx（浏览器 F12 → Application → Cookies 里复制）",
            true,
        )],
        "kugou" => vec![
            f("token", "Token", "从酷狗网页 Cookie 里的 token", true),
            f("userid", "用户 ID", "Cookie 里的 userid", false),
        ],
        "qqmusic" => vec![
            f("uin", "QQ 号", "例如 123456789", false),
            f("authst", "authst", "Cookie 里的 qm_keyst", true),
        ],
        _ => vec![f("cookie", "Cookie", "整串 Cookie", true)],
    }
}

/// 一条获取步骤。前端按序号渲染成清单。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialStep {
    /// 主文案
    pub text: String,
    /// 需要用户照抄的键名（高亮显示，如 `MUSIC_U`），没有则空
    #[serde(default)]
    pub key: String,
}

fn step(text: &str) -> CredentialStep {
    CredentialStep {
        text: text.to_string(),
        key: String::new(),
    }
}

fn step_key(text: &str, key: &str) -> CredentialStep {
    CredentialStep {
        text: text.to_string(),
        key: key.to_string(),
    }
}

/// 各平台的登录页地址（前端「打开登录页」按钮用系统浏览器打开）
pub fn login_url(platform: &str) -> &'static str {
    match platform {
        "netease" => "https://music.163.com/#/login",
        "kugou" => "https://www.kugou.com/",
        "qqmusic" => "https://y.qq.com/",
        _ => "",
    }
}

fn note_of(platform: &str) -> &'static str {
    match platform {
        "netease" => "Cookie 有效期通常几个月。若之后拿不到会员音质，重新复制一次即可。",
        "kugou" => "只需要 token 和 userid 两项，其余 Cookie 不必复制。",
        "qqmusic" => "authst 等同密码，切勿截图或分享。uin 是你的 QQ 号。",
        _ => "",
    }
}

/// 手动获取凭据的步骤。
///
/// 写成数据而不是前端硬编码：平台页面结构会变，改这里一处就够，
/// 不用动 UI 组件。
pub fn steps_spec(platform: &str) -> Vec<CredentialStep> {
    match platform {
        "netease" => vec![
            step("用系统浏览器打开网易云音乐网页版，扫码或输入账号登录"),
            step("登录成功后，按 F12 打开开发者工具"),
            step("切到 Application（应用）标签 → 左侧 Cookies → https://music.163.com"),
            step_key("在列表里找到名为 MUSIC_U 的那一行，双击 Value 全选并复制", "MUSIC_U"),
            step("回到这里粘贴到下方 Cookie 输入框（只填值即可，写成 MUSIC_U=值 也行）"),
        ],
        "kugou" => vec![
            step("用系统浏览器打开酷狗音乐网页版并登录"),
            step("按 F12 打开开发者工具 → Application（应用）→ Cookies"),
            step_key("找到 token 这一行，复制它的 Value", "token"),
            step_key("再找到 userid 这一行，复制它的 Value", "userid"),
            step("把两个值分别粘贴到下方对应输入框"),
        ],
        "qqmusic" => vec![
            step("用系统浏览器打开 QQ 音乐网页版，用 QQ 或微信扫码登录"),
            step("登录成功后，按 F12 打开开发者工具"),
            step("切到 Application（应用）标签 → 左侧 Cookies → https://y.qq.com"),
            step_key("找到 qm_keyst 这一行，复制它的 Value（这是一长串字符）", "qm_keyst"),
            step("回到这里，authst 填刚才复制的值；uin 填你的 QQ 号（也可以从名为 uin 的 Cookie 里复制）"),
        ],
        _ => vec![
            step("在该平台网页版登录"),
            step("按 F12 → Application → Cookies，复制登录态 Cookie"),
        ],
    }
}

pub fn unlock_hint(platform: &str) -> String {
    match platform {
        "netease" => "登录后可获取会员曲目的无损音质".into(),
        "kugou" => "登录后可下载需付费/VIP 的曲目".into(),
        "qqmusic" => "登录后才能拿到音频直链（否则仅歌词）".into(),
        _ => "登录后可获取更高音质".into(),
    }
}

// ---------------------------------------------------------------- 存储

/// 凭据存储：内存缓存 + 系统凭据管理器持久化。
pub struct CredentialStore {
    cache: Mutex<HashMap<String, PlatformCredential>>,
    /// 当凭据 JSON 超过 Windows 凭据管理器 2560 UTF-16 长度上限（或凭据库写入失败）时，
    /// 回退写入用 Windows DPAPI 按当前用户加密的本地文件（持久跨重启，不弹窗）。
    fallback_dir: Option<std::path::PathBuf>,
    /// 系统凭据库不可用时记下原因（例如 Linux 无 libsecret）
    vault_error: Mutex<String>,
    /// 是否允许读写操作系统凭据管理器。
    /// 🔴 单元测试必须为 false：2026-12-30 事故实证，测试用真实平台名 "netease" 调 save/clear，
    /// 会把用户刚扫码写入的真实网易凭据从 Windows 凭据管理器里删掉，造成「重启后网易登录丢失」。
    keyring_enabled: bool,
    /// `load_all()` 在 `AppState::load` 中执行，早于 `logger::init`（此时直接 log 会被静默丢弃）。
    /// 先把非敏感加载诊断缓存到这里，待 `logger::init` 完成后由 `flush_load_logs()` 统一落盘。
    load_notes: Mutex<Vec<String>>,
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::new()
    }
}


/// Windows DPAPI 用户级加密（CryptProtectData / CryptUnprotectData，UI_FORBIDDEN 绝不弹交互框）。
/// 用于凭据超过系统凭据管理器 2560 字符上限时的本地持久加密兜底：仅当前 Windows 用户可解密。
#[cfg(target_os = "windows")]
mod dpapi {
    use core::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            descr: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *const c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            descr: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    const ENTROPY: &[u8] = b"aurora-music-credential-dpapi-v1";

    fn to_hex(bytes: &[u8]) -> String {
        const HEX: &[u8] = b"0123456789abcdef";
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 0xf) as usize] as char);
        }
        s
    }

    fn from_hex(s: &str) -> Option<Vec<u8>> {
        let b = s.trim().as_bytes();
        if b.len() % 2 != 0 { return None; }
        let val = |c: u8| -> Option<u8> {
            match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            }
        };
        let mut out = Vec::with_capacity(b.len() / 2);
        for pair in b.chunks_exact(2) {
            out.push((val(pair[0])? << 4) | val(pair[1])?);
        }
        Some(out)
    }

    pub fn protect_hex(plain: &str) -> Option<String> {
        let in_bytes = plain.as_bytes();
        let in_blob = DataBlob { cb_data: in_bytes.len() as u32, pb_data: in_bytes.as_ptr() as *mut u8 };
        let ent_blob = DataBlob { cb_data: ENTROPY.len() as u32, pb_data: ENTROPY.as_ptr() as *mut u8 };
        let mut out_blob = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
        let ok = unsafe {
            CryptProtectData(
                &in_blob, std::ptr::null(), &ent_blob, std::ptr::null_mut(),
                std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() || out_blob.cb_data == 0 {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize) }.to_vec();
        unsafe { LocalFree(out_blob.pb_data as *mut c_void); }
        Some(to_hex(&bytes))
    }

    pub fn unprotect_hex(hex_str: &str) -> Option<String> {
        let raw = from_hex(hex_str)?;
        if raw.is_empty() { return None; }
        let in_blob = DataBlob { cb_data: raw.len() as u32, pb_data: raw.as_ptr() as *mut u8 };
        let ent_blob = DataBlob { cb_data: ENTROPY.len() as u32, pb_data: ENTROPY.as_ptr() as *mut u8 };
        let mut out_blob = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
        let ok = unsafe {
            CryptUnprotectData(
                &in_blob, std::ptr::null_mut(), &ent_blob, std::ptr::null_mut(),
                std::ptr::null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize) }.to_vec();
        unsafe { LocalFree(out_blob.pb_data as *mut c_void); }
        String::from_utf8(bytes).ok()
    }
}

impl CredentialStore {
    pub fn new() -> Self {
        Self::new_with_dir(None)
    }

    pub fn new_with_dir(fallback_dir: Option<std::path::PathBuf>) -> Self {
        Self::new_with_keyring(fallback_dir, true)
    }

    /// 显式指定是否启用系统凭据管理器。测试必须传 `false`（只走内存 + 临时目录 DPAPI 文件），绝不碰真实用户凭据。
    pub fn new_with_keyring(fallback_dir: Option<std::path::PathBuf>, keyring_enabled: bool) -> Self {
        let store = Self {
            cache: Mutex::new(HashMap::new()),
            vault_error: Mutex::new(String::new()),
            fallback_dir,
            keyring_enabled,
            load_notes: Mutex::new(Vec::new()),
        };
        store.load_all();
        store
    }

    fn note_load(&self, msg: String) {
        self.load_notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(msg);
    }

    /// 日志初始化完成后调用：把启动阶段缓存的凭据恢复记录写入 aurora.log（只含平台名/项数/来源，绝不含 Cookie 值）。
    pub fn flush_load_logs(&self) {
        let notes: Vec<String> = std::mem::take(
            &mut *self.load_notes.lock().unwrap_or_else(|e| e.into_inner()),
        );
        for n in notes {
            crate::logger::log(&format!("[cred] {n}"));
        }
        let summary = ["netease", "kugou", "qqmusic"]
            .iter()
            .map(|p| format!("{p}={}", if self.get(p).is_some() { "已恢复" } else { "未登录" }))
            .collect::<Vec<_>>()
            .join(", ");
        crate::logger::log(&format!("[cred] 启动凭据恢复汇总：{summary}"));
    }

    fn entry(&self, platform: &str) -> Option<keyring::Entry> {
        if !self.keyring_enabled {
            return None;
        }
        match keyring::Entry::new(SERVICE, platform) {
            Ok(e) => Some(e),
            Err(e) => {
                crate::logger::log(&format!("[cred] 打开凭据库失败 {platform}: {e}"));
                None
            }
        }
    }

    fn dpapi_path(&self, platform: &str) -> Option<std::path::PathBuf> {
        self.fallback_dir.as_ref().map(|d| d.join(format!("{platform}.dpapi")))
    }

    fn write_dpapi_file(&self, platform: &str, json: &str) -> bool {
        #[cfg(target_os = "windows")]
        if let Some(path) = self.dpapi_path(platform) {
            match dpapi::protect_hex(json) {
                Some(hex) => {
                    if let Err(e) = crate::state::write_atomic(&path, hex.as_bytes()) {
                        crate::logger::log(&format!("[cred] {platform} 写入 DPAPI 文件失败 {}: {e}", path.display()));
                        return false;
                    }
                    return true;
                }
                None => {
                    crate::logger::log(&format!("[cred] {platform} DPAPI 加密失败（CryptProtectData 返回错误）"));
                    return false;
                }
            }
        }
        false
    }

    /// 返回 Some(json) 表示读到了文件文本；文件不存在返回 None；文件存在但解密失败记录诊断到 `notes`。
    fn read_dpapi_file(&self, platform: &str) -> Option<String> {
        #[cfg(target_os = "windows")]
        if let Some(path) = self.dpapi_path(platform) {
            match std::fs::read_to_string(&path) {
                Ok(txt) => {
                    if let Some(json) = dpapi::unprotect_hex(&txt) {
                        return Some(json);
                    }
                    self.note_load(format!("{platform} DPAPI 文件存在但解密失败（可能被其它用户/机器加密）：{}", path.display()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    self.note_load(format!("{platform} 读取 DPAPI 文件失败：{e}"));
                }
            }
        }
        None
    }

    fn delete_dpapi_file(&self, platform: &str) {
        if let Some(path) = self.dpapi_path(platform) {
            if let Err(e) = std::fs::remove_file(&path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    crate::logger::log(&format!("[cred] 删除 {platform} 旧 DPAPI 文件失败 {}: {e}", path.display()));
                }
            }
        }
    }

    /// 启动时把已保存的凭据读进内存（诊断写入 `load_notes`，待 `logger::init` 后由 `flush_load_logs` 落盘）
    fn load_all(&self) {
        for platform in ["netease", "kugou", "qqmusic"] {
            let mut loaded = false;
            if let Some(entry) = self.entry(platform) {
                match entry.get_password() {
                    Ok(json) => match serde_json::from_str::<PlatformCredential>(&json) {
                        Ok(cred) if !cred.is_empty() => {
                            self.note_load(format!(
                                "已载入 {platform} 凭据（{} 项，来源：系统凭据库）",
                                cred.fields.len()
                            ));
                            self.cache
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(platform.to_string(), cred);
                            loaded = true;
                        }
                        Ok(_) => {
                            self.note_load(format!("{platform} 系统凭据库中的凭据为空，忽略并尝试 DPAPI 兜底"));
                        }
                        Err(e) => {
                            self.note_load(format!("{platform} 系统凭据库 JSON 解析失败（{e}），尝试 DPAPI 兜底"));
                        }
                    },
                    Err(keyring::Error::NoEntry) => {}
                    Err(e) => {
                        self.note_load(format!("{platform} 读取系统凭据库失败（{e}），尝试 DPAPI 兜底"));
                    }
                }
            }
            if !loaded {
                // 回退读取 DPAPI 加密文件（凭据超长或系统凭据库不可写时保存的那一份）
                if let Some(json) = self.read_dpapi_file(platform) {
                    match serde_json::from_str::<PlatformCredential>(&json) {
                        Ok(cred) if !cred.is_empty() => {
                            self.note_load(format!(
                                "已载入 {platform} 凭据（{} 项，来源：DPAPI 加密文件）",
                                cred.fields.len()
                            ));
                            self.cache
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(platform.to_string(), cred);
                            loaded = true;
                        }
                        Ok(_) => self.note_load(format!("{platform} DPAPI 文件内凭据为空")),
                        Err(e) => self.note_load(format!("{platform} DPAPI 文件 JSON 解析失败：{e}")),
                    }
                }
            }
            if !loaded {
                self.note_load(format!("{platform} 无已保存凭据（系统凭据库与 DPAPI 均无有效记录）"));
            }
        }
    }

    /// 保存并缓存：优先系统凭据管理器；若超过 2560 字符上限或凭据库不可写，回退 DPAPI 加密文件（同样持久跨重启）。
    /// 两侧互斥：本次写哪一侧成功，就清掉另一侧旧副本，防止启动时先读到旧数据。
    pub fn save(&self, cred: PlatformCredential) -> Result<(), String> {
        if cred.platform.trim().is_empty() {
            return Err("平台不能为空".into());
        }
        let platform = cred.platform.clone();
        let json = serde_json::to_string(&cred).map_err(|e| e.to_string())?;
        let utf16_len = json.encode_utf16().count();
        let fits_keyring = utf16_len <= 2400;

        let mut keyring_ok = false;
        if fits_keyring {
            if let Some(entry) = self.entry(&platform) {
                match entry.set_password(&json) {
                    Ok(()) => keyring_ok = true,
                    Err(e) => crate::logger::log(&format!("[cred] 写入系统凭据库失败 {platform}: {e}")),
                }
            }
        } else {
            crate::logger::log(&format!("[cred] {platform} 凭据长度 {utf16_len} 字符超过系统凭据库 2560 上限，转用 DPAPI 加密文件持久保存"));
        }

        if keyring_ok {
            self.delete_dpapi_file(&platform);
            crate::logger::log(&format!(
                "[cred] {platform} 凭据已持久化到系统凭据管理器（JSON {utf16_len} 字符，{} 项字段）",
                cred.fields.len()
            ));
        } else {
            // 清掉可能存在的旧 keyring 短凭据，避免下次启动读旧值
            if let Some(entry) = self.entry(&platform) {
                let _ = entry.delete_credential();
            }
        }
        let file_ok = if keyring_ok { false } else { self.write_dpapi_file(&platform, &json) };
        if file_ok {
            crate::logger::log(&format!(
                "[cred] {platform} 凭据已持久化到 DPAPI 加密文件（JSON {utf16_len} 字符，{} 项字段）",
                cred.fields.len()
            ));
        }
        let persisted = keyring_ok || file_ok;

        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(platform.clone(), cred);

        if persisted {
            *self.vault_error.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
            Ok(())
        } else {
            crate::logger::log(&format!(
                "[cred] ⚠ {platform} 凭据持久化失败（keyring_ok={keyring_ok}, dpapi_ok={file_ok}），仅当前运行内存有效，重启后需重新登录"
            ));
            *self.vault_error.lock().unwrap_or_else(|e| e.into_inner()) =
                "系统凭据管理器不可用，本次登录仅当前运行有效".into();
            Ok(())
        }
    }

    pub fn clear(&self, platform: &str) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(platform);
        self.delete_dpapi_file(platform);
        if let Some(entry) = self.entry(platform) {
            match entry.delete_credential() {
                Ok(_) | Err(keyring::Error::NoEntry) => {}
                Err(e) => crate::logger::log(&format!("[cred] 删除 {platform} 凭据失败: {e}")),
            }
        }
        crate::logger::log(&format!("[cred] 已清除 {platform} 已保存凭据"));
    }

    pub fn get(&self, platform: &str) -> Option<PlatformCredential> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(platform)
            .cloned()
            .filter(|c| !c.is_empty())
    }

    /// 全部已登录的凭据（给搜索/解析用；未登录的平台不出现）
    pub fn all(&self) -> Vec<PlatformCredential> {
        ["netease", "kugou", "qqmusic"]
            .into_iter()
            .filter_map(|p| self.get(p))
            .collect()
    }

    pub fn status(&self, platform: &str) -> CredentialStatus {
        let cred = self.get(platform);
        let logged_in = cred.as_ref().map(|c| !c.is_empty()).unwrap_or(false);
        CredentialStatus {
            platform: platform.to_string(),
            logged_in,
            summary: cred
                .as_ref()
                .map(|c| c.masked_summary())
                .unwrap_or_else(|| "未登录".into()),
            required_fields: field_spec(platform),
            unlock_hint: unlock_hint(platform),
            steps: steps_spec(platform),
            login_url: login_url(platform).to_string(),
            note: note_of(platform).to_string(),
            vault_error: self
                .vault_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    pub fn all_status(&self) -> Vec<CredentialStatus> {
        ["netease", "kugou", "qqmusic"]
            .into_iter()
            .map(|p| self.status(p))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_header_per_platform() {
        let n = PlatformCredential::new("netease").with("MUSIC_U", "abc");
        assert_eq!(n.cookie_header().as_deref(), Some("MUSIC_U=abc; os=pc"));

        let q = PlatformCredential::new("qqmusic")
            .with("uin", "123")
            .with("authst", "xyz");
        assert_eq!(q.cookie_header().as_deref(), Some("uin=123; qm_keyst=xyz"));

        let k = PlatformCredential::new("kugou")
            .with("token", "t")
            .with("userid", "9");
        assert_eq!(k.cookie_header().as_deref(), Some("token=t; userid=9; KugooID=9"));
    }

    #[test]
    fn empty_credential_has_no_header() {
        assert!(PlatformCredential::new("qqmusic").cookie_header().is_none());
        assert!(PlatformCredential::new("qqmusic").with("uin", "  ").is_empty());
    }

    #[test]
    fn summary_masks_account() {
        let mut c = PlatformCredential::new("qqmusic").with("uin", "1");
        c.account = "123456789".into();
        // 中文/emoji 昵称脱敏按字符切分绝不 panic（2026-12-30 回归测试）
        let base = PlatformCredential::new("netease").with("MUSIC_U", "tokenvalue123");
        let mut cn = base.clone();
        cn.account = "小明同学呀".to_string();
        assert!(cn.masked_summary().starts_with("小明***学呀"), "got: {}", cn.masked_summary());
        let mut short = base.clone();
        short.account = "阿乐".to_string();
        assert!(short.masked_summary().starts_with("阿乐 ·"), "got: {}", short.masked_summary());
        let mut emoji = base.clone();
        emoji.account = "🎵音乐爱好者🎵".to_string();
        assert!(emoji.masked_summary().starts_with("🎵音***者🎵"), "got: {}", emoji.masked_summary());
        assert!(c.masked_summary().contains("12"));
        assert!(!c.masked_summary().contains("3456789"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn oversized_credential_persists_via_dpapi_fallback_and_clears_cleanly() {
        let dir = std::env::temp_dir().join(format!("aurora_dpapi_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 🔴 必须 keyring_enabled=false：严禁测试触碰真实 Windows 凭据管理器里的用户网易凭据！
        let store = CredentialStore::new_with_keyring(Some(dir.clone()), false);
        assert!(!store.keyring_enabled, "测试凭据库必须禁用系统凭据管理器");
        assert!(store.entry("netease").is_none(), "测试模式下 entry() 不得返回真实 keyring 句柄");
        let big_val = "x".repeat(4000);
        let mut cred = PlatformCredential::new("netease").with("cookie", format!("MUSIC_U={big_val}"));
        cred.account = "长凭据测试".into();
        store.save(cred.clone()).unwrap();

        assert_eq!(store.get("netease").map(|c| c.get("cookie").unwrap().to_string()), Some(format!("MUSIC_U={big_val}")));
        assert!(store.vault_error.lock().unwrap().is_empty(), "DPAPI 持久化成功不应报「仅当前运行有效」黄条");
        assert!(dir.join("netease.dpapi").is_file(), "应写入 DPAPI 加密文件");
        let raw_file = std::fs::read_to_string(dir.join("netease.dpapi")).unwrap();
        assert!(!raw_file.contains("MUSIC_U="), "落盘文件必须是密文，不得明文包含 Cookie");

        // 模拟重启新建实例读回
        let store2 = CredentialStore::new_with_keyring(Some(dir.clone()), false);
        assert_eq!(store2.get("netease").and_then(|c| c.get("cookie").map(|s| s.len())), Some(format!("MUSIC_U={big_val}").len()));

        store2.clear("netease");
        assert!(!dir.join("netease.dpapi").exists(), "退出登录必须清理 DPAPI 文件");
        assert!(store2.get("netease").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_store_never_reads_or_writes_os_keyring() {
        // 隔离模式下即使内存保存/清除真实平台名，也绝不触碰操作系统凭据库，也不报 vault_error 之外的假持久化。
        let store = CredentialStore::new_with_keyring(None, false);
        for p in ["netease", "kugou", "qqmusic"] {
            assert!(store.entry(p).is_none());
        }
        // 无 keyring 且无 fallback_dir 时：如实标 vault_error（仅内存有效），不谎称已持久化
        store.save(PlatformCredential::new("netease").with("MUSIC_U", "unit-test-only-not-saved")).unwrap();
        assert_eq!(store.get("netease").and_then(|c| c.get("MUSIC_U").map(str::to_string)).as_deref(), Some("unit-test-only-not-saved"));
        assert!(!store.vault_error.lock().unwrap().is_empty());
        store.clear("netease");
        assert!(store.get("netease").is_none());
    }

    #[test]
    fn field_spec_covers_platforms() {
        for p in ["netease", "kugou", "qqmusic"] {
            assert!(!field_spec(p).is_empty(), "{p} 应有字段定义");
        }
    }
}

#[cfg(test)]
mod step_tests {
    use super::*;

    #[test]
    fn every_platform_has_steps_and_url() {
        for p in ["netease", "kugou", "qqmusic"] {
            let steps = steps_spec(p);
            assert!(steps.len() >= 3, "{p} 应有完整步骤");
            assert!(!login_url(p).is_empty(), "{p} 应有登录页地址");
            assert!(!note_of(p).is_empty(), "{p} 应有提醒");
            // 必须至少有一条指引用户复制具体键名
            assert!(
                steps.iter().any(|s| !s.key.is_empty()),
                "{p} 应指明要复制哪个键"
            );
        }
    }

    #[test]
    fn netease_accepts_bare_value_or_full_pair() {
        let bare = PlatformCredential::new("netease").with("MUSIC_U", "abc123");
        assert_eq!(bare.cookie_header().as_deref(), Some("MUSIC_U=abc123; os=pc"));

        let full = PlatformCredential::new("netease").with("MUSIC_U", "MUSIC_U=xyz789");
        assert_eq!(full.cookie_header().as_deref(), Some("MUSIC_U=xyz789; os=pc"));
    }
}
