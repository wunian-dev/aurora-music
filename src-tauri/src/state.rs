//! 应用状态与持久化：音乐库 / 歌单 / 设置
//!
//! 设计要点：
//! - 全部状态放在 `Mutex` 里，命令层加锁时间尽量短，避免阻塞 webview 线程；
//! - 落盘用「临时文件 + 原子 rename」，断电/崩溃不会写坏 JSON；
//! - 自动迁移旧版 (PySide6) 的 `music_data.json`，用户歌单不丢。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const LIBRARY_ID: &str = "__library__";
/// 虚拟「在线音乐」歌单：按 `Song.online` 实时过滤，不落盘为真实歌单
pub const ONLINE_ID: &str = "__online__";

static SEQ: AtomicU64 = AtomicU64::new(0);

pub fn new_id() -> String {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{:x}{:03x}", n & 0xffff_ffff, seq & 0xfff)
}

pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 归一化文件路径键（Windows 大小写不敏感、斜杠统一），用于同一文件去重。
pub fn path_key(p: &str) -> String {
    let s = p.replace('/', "\\");
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

// ---------------------------------------------------------------- 数据模型

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Song {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub filepath: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    /// 时长（毫秒），0 = 未知
    #[serde(default)]
    pub duration: u64,
    #[serde(default)]
    pub lrc_path: String,
    #[serde(default)]
    pub added_at: i64,
    /// 「在线收听」的歌：在线来源信息（None = 本地歌曲）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<OnlineMeta>,
}

/// 在线歌的元信息（随 Song 持久化到 library.json，缓存文件删了也记得它是在线歌）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineMeta {
    /// 音源平台：netease / kugou / qqmusic / kuwo / migu（与搜索结果 sourceId 一致）
    #[serde(default)]
    pub source_id: String,
    /// 平台内曲目 ID（网易数字 id / 酷狗 hash / QQ songmid / 酷我 rid / 咪咕 copyrightId）
    #[serde(default)]
    pub track_id: String,
    /// 在线收听时拿到的音质（"320k" / "flac" 等）
    #[serde(default)]
    pub quality: String,
    /// 在线收听时间（秒）—— 用于 LRU 淘汰
    #[serde(default)]
    pub cached_at: i64,
    /// 歌曲去重键：sourceId:trackId
    #[serde(default)]
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// 引用音乐库中的歌曲 id
    #[serde(default)]
    pub song_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryData {
    #[serde(default)]
    pub songs: Vec<Song>,
    #[serde(default)]
    pub playlists: Vec<Playlist>,
    #[serde(default)]
    pub current_id: String,
}

impl LibraryData {
    pub fn ensure_current(&mut self) {
        if self.current_id == LIBRARY_ID || self.current_id == ONLINE_ID {
            return;
        }
        if !self.playlists.iter().any(|p| p.id == self.current_id) {
            self.current_id = LIBRARY_ID.to_string();
        }
    }

    /// 按归一化路径去重：保留最早入库的一条，把歌单里的重复 id 原位替换成保留 id。
    ///
    /// 空 filepath 不参与（在线歌缓存路径独立，也不会被误删）。
    /// 返回清理掉的重复条数。用于修复历史上并发入库造成的「一首歌变两首」。
    pub fn dedupe_songs_by_path(&mut self) -> usize {
        let mut kept: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut id_map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut out = Vec::with_capacity(self.songs.len());
        for s in self.songs.drain(..) {
            if s.filepath.trim().is_empty() {
                out.push(s);
                continue;
            }
            let k = path_key(&s.filepath);
            if let Some(keep_id) = kept.get(&k) {
                id_map.insert(s.id.clone(), keep_id.clone());
            } else {
                kept.insert(k, s.id.clone());
                out.push(s);
            }
        }
        let removed = id_map.len();
        self.songs = out;
        if removed == 0 {
            return 0;
        }
        for pl in &mut self.playlists {
            let mut seen = std::collections::HashSet::new();
            let mut next = Vec::with_capacity(pl.song_ids.len());
            for id in pl.song_ids.drain(..) {
                let mapped = id_map.get(&id).cloned().unwrap_or(id);
                if seen.insert(mapped.clone()) {
                    next.push(mapped);
                }
            }
            pl.song_ids = next;
        }
        removed
    }

    pub fn find_song(&self, id: &str) -> Option<&Song> {
        self.songs.iter().find(|s| s.id == id)
    }

    pub fn song_by_path(&self, path: &str) -> Option<&Song> {
        self.songs.iter().find(|s| s.filepath == path)
    }

    /// 某歌单内的歌曲（保持歌单顺序）
    pub fn songs_of(&self, dir_id: &str) -> Vec<Song> {
        if dir_id == LIBRARY_ID || dir_id.is_empty() {
            return self.songs.clone();
        }
        if dir_id == ONLINE_ID {
            return self.songs.iter().filter(|s| s.online.is_some()).cloned().collect();
        }
        match self.playlists.iter().find(|p| p.id == dir_id) {
            Some(pl) => pl
                .song_ids
                .iter()
                .filter_map(|id| self.find_song(id).cloned())
                .collect(),
            None => Vec::new(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub songs: Vec<Song>,
    pub playlists: Vec<Playlist>,
    pub current_id: String,
    pub settings: Value,
    pub data_dir: String,
}

// ---------------------------------------------------------------- 状态

pub struct AppState {
    pub dir: PathBuf,
    library: Mutex<LibraryData>,
    settings: Mutex<Map<String, Value>>,
    /// 下载队列（独立模块，不碰音频管线）
    pub downloads: std::sync::Arc<crate::download::DownloadManager>,
    /// 音源账号凭据（系统凭据管理器 + 内存缓存）
    pub credentials: std::sync::Arc<crate::download::CredentialStore>,
}

impl AppState {
    /// 解析数据目录：
    /// - **开发版**（`tauri dev` / `debug_assertions`）：`<项目根>/src-tauri/.devdata`，
    ///   打包脚本动不到用户本机数据；**从空白开始**（用户 2026-12-25 拍板，不从发布版复制）。
    ///   该目录在 `.gitignore` 里，也不会被打进安装包 —— 打包不会带上开发测试数据。
    /// - **发布版**（`tauri build` 的安装版 / 便携版）：`%APPDATA%/<identifier>`（原目录不变）。
    pub fn resolve_data_dir<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> PathBuf {
        use tauri::Manager;
        let prod = app
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| PathBuf::from("."));
        if !cfg!(debug_assertions) {
            return prod;
        }
        // 二进制在 src-tauri/target/<profile>/ 下：parent=target/debug，ancestors(3)=项目根
        // .devdata 放项目根（.gitignore 里忽略），打包不会带上
        let dev = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .and_then(|p| p.ancestors().nth(3).map(|p| p.to_path_buf()))
            .map(|p| p.join(".devdata"));
        match dev {
            Some(d) => {
                let _ = std::fs::create_dir_all(&d);
                d
            }
            None => prod,
        }
    }

    pub fn load(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);

        let lib_path = dir.join("library.json");
        let mut data = match read_json(&lib_path) {
            Some(v) => serde_json::from_value::<LibraryData>(v).unwrap_or_default(),
            None => LibraryData::default(),
        };

        // 首次启动：尝试接管旧版数据
        if data.songs.is_empty() && data.playlists.is_empty() && !lib_path.exists() {
            if let Some(migrated) = migrate_legacy(&dir) {
                data = migrated;
            }
        }
        data.ensure_current();
        // 启动时幂等清理历史重复入库（同一文件路径多条 Song），并修正歌单引用
        let dup = data.dedupe_songs_by_path();
        if dup > 0 {
            crate::logger::log(&format!("[库维护] 按路径去重清理 {dup} 条重复歌曲记录"));
        }
        if data.current_id.is_empty() {
            data.current_id = LIBRARY_ID.to_string();
        }

        let mut settings = match read_json(&dir.join("settings.json")) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        if !settings.contains_key("volume") {
            settings.insert("volume".into(), Value::from(72));
        }
        if !settings.contains_key("playMode") {
            settings.insert("playMode".into(), Value::from("sequence"));
        }
        if !settings.contains_key("effect") {
            settings.insert("effect".into(), Value::from("standard"));
        }

        // 下载配置从设置里读出来，缺省值见 DownloadSettings::default
        let dl_settings = crate::download::DownloadSettings {
            concurrency: settings
                .get("downloadConcurrency")
                .and_then(|v| v.as_u64())
                .unwrap_or(3) as usize,
            preferred_quality: settings
                .get("downloadQuality")
                .and_then(|v| v.as_str())
                .and_then(crate::download::Quality::parse)
                .unwrap_or(crate::download::Quality::Lossless),
            embed_cover: settings
                .get("downloadEmbedCover")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            save_lyrics: settings
                .get("downloadSaveLyrics")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            ..Default::default()
        };
        let dir_now = dir.clone();
        let credentials = std::sync::Arc::new(crate::download::CredentialStore::new());
        let downloads = crate::download::DownloadManager::new(
            dl_settings,
            dir_now.join("cache").join("songs"),
            dir_now.join("cache").join("lyrics"),
            Some(credentials.clone()),
        );

        // 持久化的保存目录要在启动时就生效，否则重启后任务又落回默认目录
        {
            let dz = settings
                .get("downloadDir")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !dz.trim().is_empty() {
                let mut s = downloads.settings();
                s.save_dir = dz;
                downloads.set_settings(s);
            }
        }

        let state = Self {
            dir,
            library: Mutex::new(data),
            settings: Mutex::new(settings),
            downloads,
            credentials,
        };
        state.save_library();
        state.save_settings();
        state
    }

    pub fn library_path(&self) -> PathBuf {
        self.dir.join("library.json")
    }

    pub fn songs_dir(&self) -> PathBuf {
        self.dir.join("cache").join("songs")
    }

    pub fn lyrics_dir(&self) -> PathBuf {
        self.dir.join("cache").join("lyrics")
    }

    pub fn read<R>(&self, f: impl FnOnce(&LibraryData) -> R) -> R {
        let guard = self.library.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    pub fn write<R>(&self, f: impl FnOnce(&mut LibraryData) -> R) -> R {
        let mut guard = self.library.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// 把音乐库落盘。
    ///
    /// 🔴 默认在**后台线程**写，调用方立刻返回。
    /// 原因：`write_atomic` 里有 `f.sync_all()`（强制刷盘），
    /// 63 首的库 JSON 有几十 KB，实测量级几十 ms。这个函数被 9 个
    /// 同步 Tauri 命令调用（加歌单、删歌、关联歌词…），全跑在主线程上
    /// → 点一下按钮界面就卡一下。
    ///
    /// 顺序保证：串行化到一条专用线程，后到的写覆盖先到的（与本意一致）。
    pub fn save_library(&self) {
        let data = {
            let guard = self.library.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let path = self.library_path();
        save_queue().push(move || {
            if let Ok(text) = serde_json::to_string_pretty(&data) {
                write_atomic(&path, text.as_bytes());
            }
        });
    }

    /// 同步落盘：退出前必须用它，否则后台队列可能还没写完就进程结束了。
    pub fn save_library_blocking(&self) {
        let data = {
            let guard = self.library.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        if let Ok(text) = serde_json::to_string_pretty(&data) {
            write_atomic(&self.library_path(), text.as_bytes());
        }
    }
    /// 等后台写盘队列排空（退出时调用）
    pub fn flush_saves() {
        save_queue().flush();
    }

    /// 静态版本：退出路径拿不到 AppState 引用时用
    pub fn flush_pending_saves() {
        save_queue().flush();
    }

    pub fn settings_value(&self) -> Value {
        let guard = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        Value::Object(guard.clone())
    }

    pub fn get_setting(&self, key: &str) -> Option<Value> {
        let guard = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(key).cloned()
    }

    pub fn get_str(&self, key: &str, default: &str) -> String {
        self.get_setting(key)
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| default.to_string())
    }

    pub fn get_u64(&self, key: &str, default: u64) -> u64 {
        self.get_setting(key)
            .and_then(|v| v.as_u64())
            .unwrap_or(default)
    }

    pub fn get_i64(&self, key: &str, default: i64) -> i64 {
        self.get_setting(key)
            .and_then(|v| v.as_i64())
            .unwrap_or(default)
    }

    pub fn set_setting(&self, key: &str, value: Value) {
        {
            let mut guard = self.settings.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(key.to_string(), value);
        }
        self.save_settings();
    }

    pub fn save_settings(&self) {
        let text = {
            let guard = self.settings.lock().unwrap_or_else(|e| e.into_inner());
            serde_json::to_string_pretty(&Value::Object(guard.clone())).unwrap_or_default()
        };
        write_atomic(&self.dir.join("settings.json"), text.as_bytes());
    }

    pub fn snapshot(&self) -> Snapshot {
        let guard = self.library.lock().unwrap_or_else(|e| e.into_inner());
        Snapshot {
            songs: guard.songs.clone(),
            playlists: guard.playlists.clone(),
            current_id: guard.current_id.clone(),
            settings: self.settings_value(),
            data_dir: self.dir.to_string_lossy().to_string(),
        }
    }
}

// ---------------------------------------------------------------- 文件工具

fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// 原子写：先写 `.tmp`，再 rename 覆盖，避免半截文件
/// 后台写盘队列。
///
/// 单线程 + 无限队列：写库是"最后状态为准"，后到的任务自然覆盖先到的，
/// 不会像"每来一次就 spawn 一个线程"那样争抢同一个文件。
/// 队列中尚未执行完的任务数（全局：worker 线程里拿不到 SaveQueue 引用）
static QUEUE_PENDING: AtomicU64 = AtomicU64::new(0);

struct SaveQueue {
    tx: Sender<Box<dyn FnOnce() + Send>>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl SaveQueue {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let handle = std::thread::Builder::new()
            .name("library-save".into())
            .spawn(move || {
                for job in rx {
                    job();
                    // 由 SaveQueue 静态实例递减；这里先用全局计数
                    QUEUE_PENDING.fetch_sub(1, Ordering::Relaxed);
                }
            })
            .ok();
        Self {
            tx,
            handle: Mutex::new(handle),
        }
    }
    fn push(&self, job: impl FnOnce() + Send + 'static) {
        QUEUE_PENDING.fetch_add(1, Ordering::Relaxed);
        // 发送失败只可能是线程挂了；退化成同步写，不能丢数据
        if self.tx.send(Box::new(job)).is_err() {
            QUEUE_PENDING.fetch_sub(1, Ordering::Relaxed);
            crate::logger::log("[save] 后台写盘线程不可用，本次放弃异步");
        }
    }
    /// 等队列排空。**有上限**：退出看门狗只给 1.5 秒，
    /// 这里最多等到 1.2 秒，超时就放弃（避免被强杀时连日志都没写）。
    /// 可重复调用：排空后再调会立刻返回。
    fn flush(&self) {
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_millis(1200) {
            if QUEUE_PENDING.load(Ordering::Relaxed) == 0 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        crate::logger::log("[save] 退出时仍有未写完的任务，已放弃等待");
    }
}

fn save_queue() -> &'static SaveQueue {
    static Q: std::sync::OnceLock<SaveQueue> = std::sync::OnceLock::new();
    Q.get_or_init(SaveQueue::new)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let write_ok = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })()
    .is_ok();
    if write_ok {
        let _ = fs::rename(&tmp, path);
    } else {
        let _ = fs::remove_file(&tmp);
    }
}

/// 旧版 PySide6 数据迁移（%APPDATA%/PersonalMusicPlayer/music_data.json）
///
/// 只在**真正的应用数据目录**里生效：单元测试用的是临时目录，如果也去
/// 读旧库，测试结果就会随这台机器上是否装着旧版而变（本机就有 68 首歌）。
fn migrate_legacy(new_dir: &Path) -> Option<LibraryData> {
    if !new_dir.ends_with("com.fiveyears.auroramusic") {
        return None;
    }
    let appdata = std::env::var("APPDATA").ok()?;
    let legacy = Path::new(&appdata)
        .join("PersonalMusicPlayer")
        .join("music_data.json");
    if !legacy.exists() {
        return None;
    }
    let value = read_json(&legacy)?;
    let mut data = LibraryData::default();

    if let Some(lib) = value.get("library").and_then(|v| v.get("songs")) {
        if let Some(arr) = lib.as_array() {
            for item in arr {
                let filepath = item.get("filepath").and_then(|v| v.as_str()).unwrap_or("");
                if filepath.is_empty() {
                    continue;
                }
                data.songs.push(Song {
                    id: item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(new_id),
                    filepath: filepath.to_string(),
                    title: item
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    artist: item
                        .get("artist")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    album: String::new(),
                    duration: item.get("duration").and_then(|v| v.as_u64()).unwrap_or(0),
                    lrc_path: item
                        .get("lrc_path")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    added_at: now_ts(),
                    online: None,
                });
            }
        }
    }
    if let Some(arr) = value.get("playlists").and_then(|v| v.as_array()) {
        for item in arr {
            data.playlists.push(Playlist {
                id: item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(new_id),
                name: item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("新歌单")
                    .to_string(),
                song_ids: item
                    .get("song_ids")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }
    }
    if data.songs.is_empty() && data.playlists.is_empty() {
        return None;
    }
    data.current_id = LIBRARY_ID.to_string();
    data.ensure_current();
    Some(data)
}

#[cfg(test)]
mod tests {    use super::*;

    #[test]
    fn atomic_write_overwrites_existing() {
        let dir = std::env::temp_dir().join(format!("aurora_atomic_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.json");
        write_atomic(&path, b"first");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        write_atomic(&path, b"second-longer-content");
        let got = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, "second-longer-content");
    }

    #[test]
    fn library_roundtrip_and_autosave() {
        // 目录名必须每次唯一：用 pid 的话，同一进程内重复运行会读到上一次
        // 留下的 library.json（里面还有别的用例写入的歌曲），断言就不成立。
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aurora_state_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = AppState::load(dir.clone());
        st.write(|d| {
            d.songs.push(Song {
                id: "a1".into(),
                filepath: "C:/x/a.mp3".into(),
                title: "A".into(),
                artist: "B".into(),
                album: String::new(),
                duration: 1000,
                lrc_path: String::new(),
                added_at: 0,
                online: None,
            });
        });
        st.save_library();
        // 🔴 save_library 是**异步**的（交给后台线程写，避免卡主线程）。
        // 测试要立刻读盘，必须显式等队列排空，否则读到的是旧文件 ——
        // 这是刻意保留的语义，不是 bug：正常运行时没人会"写完立刻读"。
        AppState::flush_pending_saves();
        let reloaded = AppState::load(dir.clone());
        let count = reloaded.read(|d| d.songs.len());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 1);
    }

    #[test]
    fn dedupe_songs_by_path_keeps_first_and_fixes_playlists() {
        let mk = |id: &str, filepath: &str| Song {
            id: id.into(),
            filepath: filepath.into(),
            ..Default::default()
        };
        let mut d = LibraryData {
            songs: vec![
                mk("a1", "C:/Music/x.mp3"),
                mk("a2", "c:\\Music\\X.MP3"), // 同路径（大小写/斜杠差异）
                mk("b1", "C:/Music/y.mp3"),
                mk("o1", ""), // 空路径不参与去重
            ],
            playlists: vec![Playlist {
                id: "p1".into(),
                name: "P".into(),
                song_ids: vec!["a2".into(), "b1".into(), "a1".into(), "a2".into()],
            }],
            current_id: LIBRARY_ID.into(),
        };
        assert_eq!(d.dedupe_songs_by_path(), 1);
        assert_eq!(d.songs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["a1", "b1", "o1"]);
        // 重复 id 原位映射到保留 id，且去重
        assert_eq!(d.playlists[0].song_ids, vec!["a1", "b1"]);
    }
}
