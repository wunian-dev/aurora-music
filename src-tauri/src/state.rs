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
    /// 本地歌曲软失效标记（2026-12-30 无效索引分层拍板）：文件暂不在原位置时置 true，
    /// 保留原 id 与所有歌单引用不物理删除；文件放回原路径或重定位成功后恢复 false。
    /// 在线歌（online.is_some()）恒为 false（缓存缺失走按需重新下载）。
    #[serde(default)]
    pub missing: bool,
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

    /// 清理歌单中指向已不在曲库里的歌曲的悬空 id，以及同一歌单内的重复 id。
    ///
    /// 保持剩余条目的相对顺序不变；只清理歌单引用，绝不删除 `songs` 中的歌曲记录。
    /// 返回清理掉的引用个数（供启动/扫描判断是否需要落盘）。
    pub fn compact_playlist_ids(&mut self) -> usize {
        let alive: std::collections::HashSet<String> =
            self.songs.iter().map(|s| s.id.clone()).collect();
        let mut removed = 0usize;
        for pl in &mut self.playlists {
            let before = pl.song_ids.len();
            let mut seen = std::collections::HashSet::new();
            pl.song_ids
                .retain(|id| alive.contains(id.as_str()) && seen.insert(id.clone()));
            removed += before - pl.song_ids.len();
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
    /// 串行化「读-改-写 settings」全流程，防止并发 set_setting 用旧快照覆盖新值
    settings_io: Mutex<()>,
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
        let lib_existed = lib_path.exists();
        let (lib_opt, lib_corrupt_unrecovered) =
            read_with_backup::<LibraryData>(&lib_path, |v| {
                serde_json::from_value::<LibraryData>(v.clone()).ok()
            });
        let mut data = lib_opt.unwrap_or_default();

        // 首次启动：尝试接管旧版数据（主文件损坏且未恢复时绝不把迁移/空库盖回去）
        if data.songs.is_empty() && data.playlists.is_empty() && !lib_existed && !lib_corrupt_unrecovered
        {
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
        // 清理历史遗留的歌单悬空引用（例如 online_remove 只删了 songs 未清歌单）与重复 id
        let dangling = data.compact_playlist_ids();
        if dangling > 0 {
            crate::logger::log(&format!("[库维护] 清理歌单悬空/重复引用 {dangling} 处"));
        }
        if data.current_id.is_empty() {
            data.current_id = LIBRARY_ID.to_string();
        }

        let settings_path = dir.join("settings.json");
        let (settings_opt, settings_corrupt_unrecovered) =
            read_with_backup::<Map<String, Value>>(&settings_path, |v| v.as_object().cloned());
        let mut settings = settings_opt.unwrap_or_default();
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
        let credentials = std::sync::Arc::new(crate::download::CredentialStore::new_with_dir(Some(dir.join("vault"))));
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
        // 第三批：下载队列持久化（放在 save_dir 应用之后，确保孤儿 .part 扫描目录正确）
        downloads.enable_persistence(dir_now.join("downloads.json"));

        let state = Self {
            dir,
            library: Mutex::new(data),
            settings: Mutex::new(settings),
            settings_io: Mutex::new(()),
            downloads,
            credentials,
        };
        // 🔴 主文件损坏且 .bak 也救不回来时，绝不在启动时把「默认空库/默认设置」写回去。
        if !lib_corrupt_unrecovered {
            state.save_library();
        } else {
            crate::logger::log("[持久化] library.json 与 .bak 均损坏，已保留原文件且跳过启动覆盖");
        }
        if !settings_corrupt_unrecovered {
            state.save_settings();
        } else {
            crate::logger::log("[持久化] settings.json 与 .bak 均损坏，已保留原文件且跳过启动覆盖");
        }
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
                if let Err(e) = write_json_with_backup(&path, text.as_bytes()) {
                    crate::logger::log(&format!("[save] library.json 写盘失败: {e}"));
                }
            }
        });
    }

    /// 同步落盘：交给同一个写盘队列执行并等它完成，
    /// 避免与后台 worker 并发写同一目标文件造成版本回退。
    pub fn save_library_blocking(&self) {
        let data = {
            let guard = self.library.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let path = self.library_path();
        save_queue().run_and_wait(
            move || {
                if let Ok(text) = serde_json::to_string_pretty(&data) {
                    if let Err(e) = write_json_with_backup(&path, text.as_bytes()) {
                        crate::logger::log(&format!("[save] 同步写 library.json 失败: {e}"));
                    }
                }
            },
            std::time::Duration::from_secs(15),
        );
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
        if let Err(e) = self.set_setting_checked(key, value) {
            crate::logger::log(&format!("[save] set_setting({key}) 失败: {e}"));
        }
    }

    pub fn set_setting_checked(&self, key: &str, value: Value) -> Result<(), String> {
        let _io_guard = self.settings_io.lock().unwrap_or_else(|e| e.into_inner());
        let text = {
            let mut guard = self.settings.lock().unwrap_or_else(|e| e.into_inner());
            if guard.get(key) == Some(&value) {
                // 同值不写盘（省去主线程/后台无意义的 fsync）
                return Ok(());
            }
            guard.insert(key.to_string(), value);
            serde_json::to_string_pretty(&Value::Object(guard.clone()))
                .map_err(|e| format!("序列化失败: {e}"))?
        };
        write_json_with_backup(&self.dir.join("settings.json"), text.as_bytes())
            .map_err(|e| format!("写入 settings.json 失败: {e}"))
    }

    /// 批量删除已废弃的设置键（一次性落盘，用于旧缓存键迁移后的清理）。
    pub fn remove_settings(&self, keys: &[&str]) {
        let _io_guard = self.settings_io.lock().unwrap_or_else(|e| e.into_inner());
        let text = {
            let mut guard = self.settings.lock().unwrap_or_else(|e| e.into_inner());
            let mut removed = false;
            for k in keys {
                if guard.remove(*k).is_some() {
                    removed = true;
                }
            }
            if !removed {
                return;
            }
            serde_json::to_string_pretty(&Value::Object(guard.clone())).unwrap_or_default()
        };
        if let Err(e) = write_json_with_backup(&self.dir.join("settings.json"), text.as_bytes()) {
            crate::logger::log(&format!("[save] 清理废弃设置键失败: {e}"));
        }
    }

    pub fn save_settings(&self) {
        let _io_guard = self.settings_io.lock().unwrap_or_else(|e| e.into_inner());
        let text = {
            let guard = self.settings.lock().unwrap_or_else(|e| e.into_inner());
            serde_json::to_string_pretty(&Value::Object(guard.clone())).unwrap_or_default()
        };
        if let Err(e) = write_json_with_backup(&self.dir.join("settings.json"), text.as_bytes()) {
            crate::logger::log(&format!("[save] settings.json 写盘失败: {e}"));
        }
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
    _handle: Option<std::thread::JoinHandle<()>>,
}

impl SaveQueue {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let handle = std::thread::Builder::new()
            .name("library-save".into())
            .spawn(move || {
                for job in rx {
                    job();
                    // 在 job() **执行完之后**递减：QUEUE_PENDING > 0 即代表还有未完成的写盘
                    QUEUE_PENDING.fetch_sub(1, Ordering::SeqCst);
                }
            })
            .ok();
        Self {
            tx,
            _handle: handle,
        }
    }
    fn push(&self, job: impl FnOnce() + Send + 'static) {
        QUEUE_PENDING.fetch_add(1, Ordering::SeqCst);
        if let Err(mpsc::SendError(b)) = self.tx.send(Box::new(job)) {
            // 兑现「退化成同步写」的承诺：绝不把任务直接丢掉
            crate::logger::log("[save] 后台写盘线程不可用，退化为同步写");
            b();
            QUEUE_PENDING.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// 把任务排到队列尾部并等它真正执行完（FIFO 屏障）。
    fn run_and_wait(&self, job: impl FnOnce() + Send + 'static, timeout: std::time::Duration) {
        let (tx_done, rx_done) = mpsc::channel();
        QUEUE_PENDING.fetch_add(1, Ordering::SeqCst);
        let wrapped: Box<dyn FnOnce() + Send> = Box::new(move || {
            job();
            let _ = tx_done.send(());
        });
        if let Err(mpsc::SendError(b)) = self.tx.send(wrapped) {
            crate::logger::log("[save] 队列不可用，run_and_wait 退化为同步执行");
            b();
            QUEUE_PENDING.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        if rx_done.recv_timeout(timeout).is_err() {
            crate::logger::log("[save] 等待写盘完成超时");
        }
    }

    /// 屏障等待：排在所有已入队写盘任务之后执行，收到应答即代表此前任务全部落盘。
    fn flush(&self) {
        let (tx_done, rx_done) = mpsc::channel();
        let barrier: Box<dyn FnOnce() + Send> = Box::new(move || {
            let _ = tx_done.send(());
        });
        if let Err(mpsc::SendError(b)) = self.tx.send(barrier) {
            crate::logger::log("[save] 退出 flush 时队列不可用，同步排空剩余写盘");
            b();
            return;
        }
        if rx_done
            .recv_timeout(std::time::Duration::from_secs(20))
            .is_err()
        {
            crate::logger::log("[save] 退出等待写盘队列超时（20s）");
        }
    }
}

fn save_queue() -> &'static SaveQueue {
    static Q: std::sync::OnceLock<SaveQueue> = std::sync::OnceLock::new();
    Q.get_or_init(SaveQueue::new)
}

/// 当前是否还有已入队但尚未执行完的写盘任务（退出强杀看门狗据此避让写盘窗口）。
pub fn save_queue_busy() -> bool {
    QUEUE_PENDING.load(Ordering::SeqCst) > 0
}

/// 写前 `.bak`：只有旧主文件存在且**是合法 JSON** 时才更新 `.bak`，
/// 绝不用损坏文件覆盖最后一份好备份。
pub fn write_json_with_backup(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let old_bytes = fs::read(path).ok().filter(|b| {
        serde_json::from_slice::<Value>(b).is_ok()
    });
    if let Some(ob) = old_bytes {
        if let Err(e) = write_atomic(&bak_path(path), &ob) {
            crate::logger::log(&format!(
                "[save] 更新备份 {} 失败（继续写主文件）: {e}",
                bak_path(path).display()
            ));
        }
    }
    write_atomic(path, bytes)
}

fn bak_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".into());
    path.with_file_name(format!("{name}.bak"))
}

fn preserve_corrupt_file(path: &Path) {
    if !path.is_file() {
        return;
    }
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".into());
    let dest = path.with_file_name(format!("{name}.corrupt-{}", now_ts()));
    match fs::copy(path, &dest) {
        Ok(_) => crate::logger::log(&format!(
            "[持久化] 已把损坏原文件另存为 {}（未删除）",
            dest.display()
        )),
        Err(e) => crate::logger::log(&format!("[持久化] 另存损坏文件失败 {}: {e}", path.display())),
    }
}

/// 读 JSON：主文件损坏/结构不符 → 尝试 `.bak`；两者都不行 → 保留损坏副本并标记未恢复。
pub(crate) fn read_with_backup<T>(
    path: &Path,
    parse: impl Fn(&Value) -> Option<T>,
) -> (Option<T>, bool) {
    if let Some(v) = read_json(path).and_then(|v| parse(&v)) {
        return (Some(v), false);
    }
    if !path.exists() {
        return (None, false);
    }
    crate::logger::log(&format!("[持久化] 主文件损坏: {}", path.display()));
    let bak = bak_path(path);
    if let Some(bv) = read_json(&bak).and_then(|v| parse(&v)) {
        crate::logger::log(&format!(
            "[持久化] 已从备份 {} 恢复 {}",
            bak.display(),
            path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
        ));
        preserve_corrupt_file(path);
        return (Some(bv), false);
    }
    preserve_corrupt_file(path);
    (None, true)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 原子写：写独立命名的 `.tmp`（同目录）→ fsync → rename 覆盖。
///
/// - 返回 `Result`：create/write/sync/rename 任一步失败都如实返回 Err，
///   绝不吞掉 rename 失败报假成功；
/// - tmp 名带进程内自增序号：多线程并发写同一路径不会互相截断同一 tmp。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".into());
    let tmp = dir.join(format!(
        ".{fname}.{}.{}.tmp",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    // Windows 上杀毒/索引器短暂占用目标文件会导致 rename 暂时失败：做有界重试
    let mut last_err = None;
    for attempt in 0..6u64 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(15 * (attempt + 1)));
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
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
                    missing: false,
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
        write_atomic(&path, b"first").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        write_atomic(&path, b"second-longer-content").unwrap();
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
                missing: false,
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

    #[test]
    fn compact_playlist_ids_removes_dangling_and_duplicates_only() {
        let mk = |id: &str| Song { id: id.into(), ..Default::default() };
        let mut d = LibraryData {
            songs: vec![mk("a1"), mk("a2"), mk("online1")],
            playlists: vec![Playlist {
                id: "p1".into(),
                name: "P".into(),
                song_ids: vec!["gone".into(), "a2".into(), "online1".into(), "a2".into(), "lost2".into()],
            }],
            current_id: LIBRARY_ID.into(),
        };
        assert_eq!(d.compact_playlist_ids(), 3);
        assert_eq!(d.playlists[0].song_ids, vec!["a2", "online1"], "在线歌等有效引用保留且去重");
        assert_eq!(d.songs.len(), 3, "绝不删除曲库歌曲记录");
        assert_eq!(d.compact_playlist_ids(), 0, "第二次幂等为 0");
    }

    #[test]
    fn concurrent_atomic_writes_never_corrupt_or_leave_tmp() {
        let dir = std::env::temp_dir().join(format!("aurora_conc_atomic_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shared.json");
        std::thread::scope(|s| {
            for i in 0..8u32 {
                let p = path.clone();
                s.spawn(move || {
                    for j in 0..10u32 {
                        let payload = format!("{{\"w\":{i},\"n\":{j}}}");
                        write_atomic(&p, payload.as_bytes()).unwrap();
                    }
                });
            }
        });
        let final_text = std::fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<Value>(&final_text).is_ok());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "不应残留 tmp 文件: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_library_without_bak_is_never_overwritten_on_startup() {
        let dir = std::env::temp_dir().join(format!("aurora_corrupt_nobak_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("library.json"), b"{broken-json").unwrap();
        std::fs::write(dir.join("settings.json"), b"{also-broken").unwrap();

        let st = AppState::load(dir.clone());
        assert_eq!(st.read(|d| d.songs.len()), 0);
        assert_eq!(
            std::fs::read_to_string(dir.join("library.json")).unwrap(),
            "{broken-json",
            "主文件损坏且无备份时，启动不得用默认空库覆盖原文件"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("settings.json")).unwrap(),
            "{also-broken"
        );
        // 另存的损坏副本应存在，便于人工恢复
        let has_corrupt_copy = std::fs::read_dir(&dir).unwrap().any(|e| {
            e.ok().map(|e| e.file_name().to_string_lossy().contains(".corrupt-")).unwrap_or(false)
        });
        assert!(has_corrupt_copy, "应另存 .corrupt-<时间戳> 副本");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_library_recovers_from_valid_bak() {
        let dir = std::env::temp_dir().join(format!("aurora_corrupt_bak_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = AppState::load(dir.clone());
        // 第一次写入 1 首歌，再写第 2 次触发 .bak 更新
        st.save_library_blocking();
        st.write(|d| {
            d.songs.push(Song {
                id: "keep1".into(),
                filepath: "C:/music/keep.mp3".into(),
                title: "Keep".into(),
                ..Default::default()
            });
        });
        st.save_library_blocking();
        st.write(|d| {
            d.songs.push(Song {
                id: "newer".into(),
                filepath: "C:/music/newer.mp3".into(),
                title: "Newer".into(),
                ..Default::default()
            });
        });
        st.save_library_blocking();
        assert_eq!(std::fs::read_to_string(dir.join("library.json.bak")).unwrap().matches("keep1").count(), 1);

        // 手动写坏主文件 → 重新 load 应从 .bak 恢复到 1 首（keep1）并修复主文件
        std::fs::write(dir.join("library.json"), b"TRUNCATED").unwrap();
        let st2 = AppState::load(dir.clone());
        assert_eq!(st2.read(|d| d.songs.len()), 1);
        st2.save_library_blocking();
        let restored_on_disk = std::fs::read_to_string(dir.join("library.json")).unwrap();
        assert!(restored_on_disk.contains("keep1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
