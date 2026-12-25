//! 极简日志：追加写入 `logs/aurora.log`，超 1MB 自动轮转（启动时与运行中都检查）。
//!
//! 复用文件句柄（避免每条日志都在全局锁里重新 open/write/close），
//! 轮转时先删旧 `.1` 再 rename（Windows 上目标存在时 rename 会失败）。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const ROTATE_BYTES: u64 = 1024 * 1024;

struct LogState {
    path: PathBuf,
    file: Option<File>,
    start: Instant,
    size: u64,
}

static SINK: OnceLock<Mutex<LogState>> = OnceLock::new();

fn rotate(path: &Path) {
    if let Some(dir) = path.parent() {
        let bak = dir.join("aurora.log.1");
        let _ = std::fs::remove_file(&bak);
        let _ = std::fs::rename(path, bak);
    }
}

fn open_append(path: &Path) -> (Option<File>, u64) {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let f = OpenOptions::new().create(true).append(true).open(path).ok();
    (f, size)
}

pub fn init(dir: &Path) {
    let logs = dir.join("logs");
    let _ = std::fs::create_dir_all(&logs);
    let path = logs.join("aurora.log");
    if std::fs::metadata(&path).map(|m| m.len() > ROTATE_BYTES).unwrap_or(false) {
        rotate(&path);
    }
    let (file, size) = open_append(&path);
    let _ = SINK.set(Mutex::new(LogState { path, file, start: Instant::now(), size }));
    log("---- Aurora Music 启动 ----");
}

pub fn log(msg: &str) {
    let Some(lock) = SINK.get() else {
        return;
    };
    let Ok(mut guard) = lock.lock() else {
        return;
    };
    if guard.size > ROTATE_BYTES {
        guard.file = None;
        rotate(&guard.path);
        let (f, size) = open_append(&guard.path);
        guard.file = f;
        guard.size = size;
    }
    if guard.file.is_none() {
        let (f, size) = open_append(&guard.path);
        guard.file = f;
        guard.size = size;
    }
    let line = format!("[{:>9.3}s] {}\n", guard.start.elapsed().as_secs_f64(), msg);
    if let Some(f) = guard.file.as_mut() {
        if f.write_all(line.as_bytes()).is_ok() {
            guard.size += line.len() as u64;
        } else {
            guard.file = None;
        }
    }
}
