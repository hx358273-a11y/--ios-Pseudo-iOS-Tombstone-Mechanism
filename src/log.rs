//! 環形日誌與事件環（契約 §12）。
//!
//! 兩個獨立但相關的東西：
//! 1. **檔案日誌**：`<ts_ms> <level> <module> <message> [| json]`，單檔超過上限就
//!    輪替（`.1`、`.2`…），最多 `max_files` 份。格式刻意保持「一行一筆」，
//!    `grep`／`tail` 都可用。
//! 2. **事件環**：記憶體中最近 500 筆 [`EventLine`]，供 `events tail` 與 UI 時間軸。
//!    重啟即清空（歷史留在檔案日誌裡）。
//!
//! 設計約束：
//! - 寫入失敗**不得**讓 daemon 崩潰（磁碟滿、權限問題都只記一次錯誤到 stderr）。
//! - 全域 logger 用 `OnceLock`；測試改用 [`Logger::open`] 建實例，避免全域狀態互踩。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::error::{AppError, ErrorCode, Result};
use crate::model::{EventLine, LogLevel};
use crate::util::fs;

/// 事件環容量（契約 §12.2）。
pub const EVENT_RING_CAPACITY: usize = 500;
/// 預設單檔上限（512 KiB）。
pub const DEFAULT_MAX_BYTES: u64 = 512 * 1024;
/// 預設保留份數。
pub const DEFAULT_MAX_FILES: u32 = 3;
/// 模組名稱（只用于文件；寫入時不強制）。
pub const MODULES: [&str; 12] = [
    "daemon", "ipc", "filter", "freezer", "watch", "pkg", "root", "state", "config", "probe",
    "guardian", "stats",
];

fn level_code(level: LogLevel) -> u8 {
    match level {
        LogLevel::Error => 0,
        LogLevel::Warn => 1,
        LogLevel::Info => 2,
        LogLevel::Debug => 3,
    }
}

fn code_level(code: u8) -> LogLevel {
    match code {
        0 => LogLevel::Error,
        1 => LogLevel::Warn,
        2 => LogLevel::Info,
        _ => LogLevel::Debug,
    }
}

/// 單一行程的 logger。
pub struct Logger {
    path: PathBuf,
    max_bytes: u64,
    max_files: u32,
    level: AtomicU8,
    inner: Mutex<Inner>,
}

struct Inner {
    file: Option<File>,
    written: u64,
    events: std::collections::VecDeque<EventLine>,
}

impl Logger {
    /// 建立（或附加）日誌檔；父目錄會自動建立。
    pub fn open(
        path: impl Into<PathBuf>,
        max_bytes: u64,
        max_files: u32,
        level: LogLevel,
    ) -> Result<Logger> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            fs::ensure_dir(parent, 0o700)?;
        }
        let file = open_append(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Logger {
            path,
            // 允許測試用很小的上限；只擋掉 0（會無限輪替）。
            max_bytes: max_bytes.max(64),
            max_files: max_files.max(1),
            level: AtomicU8::new(level_code(level)),
            inner: Mutex::new(Inner {
                file: Some(file),
                written,
                events: std::collections::VecDeque::with_capacity(EVENT_RING_CAPACITY),
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn set_level(&self, level: LogLevel) {
        self.level.store(level_code(level), Ordering::Relaxed);
    }

    pub fn level(&self) -> LogLevel {
        code_level(self.level.load(Ordering::Relaxed))
    }

    /// 是否會記錄這個等級（避免呼叫端白做工）。
    pub fn enabled(&self, level: LogLevel) -> bool {
        level_code(level) <= self.level.load(Ordering::Relaxed)
    }

    /// 寫一行日誌。
    pub fn log(&self, level: LogLevel, module: &str, message: &str, detail: Option<&Value>) {
        if !self.enabled(level) {
            return;
        }
        let line = match detail {
            Some(value) => format!(
                "{} {} {} {} | {}\n",
                crate::util::now_ms(),
                level.as_str().to_uppercase(),
                module,
                message,
                value
            ),
            None => format!(
                "{} {} {} {}\n",
                crate::util::now_ms(),
                level.as_str().to_uppercase(),
                module,
                message
            ),
        };
        let mut guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        if guard.written.saturating_add(line.len() as u64) > self.max_bytes {
            if let Err(err) = self.rotate_locked(&mut guard) {
                // 輪替失敗只記一次到 stderr，絕不 panic。
                eprintln!("itombstoned: 日誌輪替失敗：{err}");
            }
        }
        if let Some(file) = guard.file.as_mut() {
            if file.write_all(line.as_bytes()).is_ok() {
                guard.written = guard.written.saturating_add(line.len() as u64);
            }
        }
    }

    /// 記錄一筆結構化事件（同時寫檔案日誌與事件環）。
    pub fn record_event(&self, event: EventLine) {
        let summary = event.summary();
        let detail = serde_json::to_value(&event).ok();
        self.log(event.level, "daemon", &summary, detail.as_ref());
        if let Ok(mut guard) = self.inner.lock() {
            if guard.events.len() >= EVENT_RING_CAPACITY {
                guard.events.pop_front();
            }
            guard.events.push_back(event);
        }
    }

    /// 最近 `n` 筆事件（**時間順序：舊 → 新**）。
    pub fn events(&self, n: usize) -> Vec<EventLine> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let take = n.min(guard.events.len());
        guard
            .events
            .iter()
            .skip(guard.events.len() - take)
            .cloned()
            .collect()
    }

    /// 目前檔案大小（測試與診斷用）。
    pub fn written_bytes(&self) -> u64 {
        self.inner.lock().map(|guard| guard.written).unwrap_or(0)
    }

    /// 立即輪替（不看大小）。
    pub fn rotate_now(&self) -> Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| AppError::new(ErrorCode::EInternal, "日誌鎖中毒"))?;
        self.rotate_locked(&mut guard)
    }

    fn rotate_locked(&self, guard: &mut Inner) -> Result<()> {
        // 關閉目前檔案 → 由新到舊搬移 → 重開。
        guard.file = None;
        for index in (1..self.max_files).rev() {
            let from = side_path(&self.path, index);
            let to = side_path(&self.path, index + 1);
            if from.exists() {
                // index+1 超過 max_files 時直接刪除。
                if index + 1 > self.max_files {
                    let _ = std::fs::remove_file(&from);
                } else {
                    let _ = std::fs::rename(&from, &to);
                }
            }
        }
        if self.max_files >= 2 && self.path.exists() {
            let _ = std::fs::rename(&self.path, side_path(&self.path, 1));
        }
        let file = open_append(&self.path)?;
        guard.file = Some(file);
        guard.written = 0;
        Ok(())
    }
}

fn side_path(base: &Path, index: u32) -> PathBuf {
    let mut name = base.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

fn open_append(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| AppError::io(ErrorCode::EIo, "open_log", path, &e))
}

// ------------------------------------------------------------------ 全域 ---

static GLOBAL: OnceLock<Logger> = OnceLock::new();

/// 初始化全域 logger（重複呼叫會被忽略，回傳既有實例的結果）。
pub fn init(
    dir: &Path,
    file_name: &str,
    max_bytes: u64,
    max_files: u32,
    level: LogLevel,
) -> Result<()> {
    let logger = Logger::open(dir.join(file_name), max_bytes, max_files, level)?;
    // OnceLock::set 失敗代表已初始化：沿用舊的，不算錯誤。
    let _ = GLOBAL.set(logger);
    Ok(())
}

/// 全域 logger 是否已初始化。
pub fn initialized() -> bool {
    GLOBAL.get().is_some()
}

/// 取得全域 logger（未初始化時回 `None`）。
pub fn global() -> Option<&'static Logger> {
    GLOBAL.get()
}

/// 便利函式：寫入全域 logger；未初始化時什麼都不做（測試友善）。
pub fn log(level: LogLevel, module: &str, message: &str, detail: Option<&Value>) {
    if let Some(logger) = GLOBAL.get() {
        logger.log(level, module, message, detail);
    }
}

pub fn error(module: &str, message: &str) {
    log(LogLevel::Error, module, message, None);
}

pub fn warn(module: &str, message: &str) {
    log(LogLevel::Warn, module, message, None);
}

pub fn info(module: &str, message: &str) {
    log(LogLevel::Info, module, message, None);
}

pub fn debug(module: &str, message: &str) {
    log(LogLevel::Debug, module, message, None);
}

/// 寫入一筆事件到全域 logger。
pub fn record_event(event: EventLine) {
    if let Some(logger) = GLOBAL.get() {
        logger.record_event(event);
    }
}

/// 全域事件環的最近 `n` 筆（未初始化回空）。
pub fn tail_events(n: usize) -> Vec<EventLine> {
    GLOBAL
        .get()
        .map(|logger| logger.events(n))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EventAction, LogLevel};

    fn scratch(tag: &str) -> PathBuf {
        let _ = tag;
        crate::util::scratch_dir("log")
    }

    fn logger(dir: &Path) -> Logger {
        Logger::open(dir.join("itombstoned.log"), 4096, 3, LogLevel::Debug).expect("建立")
    }

    #[test]
    fn writes_formatted_lines() {
        let dir = scratch("write");
        let log = logger(&dir);
        log.log(LogLevel::Info, "freezer", "freeze_ok", None);
        log.log(
            LogLevel::Warn,
            "watch",
            "wake",
            Some(&serde_json::json!({"pid": 1})),
        );
        let text = std::fs::read_to_string(dir.join("itombstoned.log")).expect("讀回");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].contains(" INFO freezer freeze_ok"),
            "{:?}",
            lines[0]
        );
        assert!(lines[1].contains(" WARN watch wake "), "{:?}", lines[1]);
        assert!(lines[1].ends_with("{\"pid\":1}"), "detail 必須是 JSON 尾巴");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_filtering() {
        let dir = scratch("level");
        let log = Logger::open(dir.join("a.log"), 4096, 3, LogLevel::Info).expect("建立");
        assert!(log.enabled(LogLevel::Info));
        assert!(!log.enabled(LogLevel::Debug));
        log.log(LogLevel::Debug, "daemon", "看不到", None);
        log.log(LogLevel::Error, "daemon", "看得到", None);
        let text = std::fs::read_to_string(dir.join("a.log")).expect("讀回");
        assert!(!text.contains("看不到"));
        assert!(text.contains("看得到"));

        log.set_level(LogLevel::Debug);
        assert!(log.enabled(LogLevel::Debug));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_keeps_bounded_files() {
        let dir = scratch("rotate");
        let log = Logger::open(dir.join("r.log"), 200, 3, LogLevel::Info).expect("建立");
        for i in 0..200 {
            log.log(LogLevel::Info, "daemon", &format!("line-{i}"), None);
        }
        let base = dir.join("r.log");
        let r1 = dir.join("r.log.1");
        let r2 = dir.join("r.log.2");
        assert!(base.exists(), "主檔必須存在");
        assert!(r1.exists(), "輪替後必須有 .1");
        assert!(log.written_bytes() <= 200 + 64, "輪替後主檔必須變小");
        // 總量有上限：max_files × max_bytes（容許每行些微超出的裕度）。
        let mut total = 0u64;
        for path in [&base, &r1, &r2] {
            if let Ok(meta) = std::fs::metadata(path) {
                total += meta.len();
            }
        }
        assert!(total <= 200 * 3 + 4 * 128, "日誌總量超出上限：{total}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_ring_caps_and_orders() {
        let dir = scratch("ring");
        let log = logger(&dir);
        for i in 0..(EVENT_RING_CAPACITY + 10) {
            log.record_event(
                EventLine::new(LogLevel::Info, EventAction::Freeze, i as u64)
                    .with_app("com.example.app", 10234),
            );
        }
        let recent = log.events(5);
        assert_eq!(recent.len(), 5);
        // 舊 → 新：最後一筆是最大的 ts。
        let stamps: Vec<u64> = recent.iter().map(|e| e.ts_ms).collect();
        assert!(stamps.windows(2).all(|w| w[0] < w[1]), "{stamps:?}");
        assert_eq!(stamps[4], (EVENT_RING_CAPACITY + 9) as u64);

        // 全部取出也不得超過容量。
        assert_eq!(log.events(usize::MAX).len(), EVENT_RING_CAPACITY);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_is_also_written_to_file() {
        let dir = scratch("eventfile");
        let log = logger(&dir);
        log.record_event(
            EventLine::new(LogLevel::Info, EventAction::Unfreeze, 10)
                .with_app("com.example.app", 10234)
                .with_reason("t1_adj_drop")
                .with_result("ok"),
        );
        let text = std::fs::read_to_string(dir.join("itombstoned.log")).expect("讀回");
        assert!(text.contains("unfreeze package=com.example.app"), "{text}");
        assert!(text.contains("reason=t1_adj_drop"));
        assert!(text.contains("\"action\":\"unfreeze\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_logger_is_optional_and_safe() {
        // 未初始化時所有便利函式都必須是 no-op（不能 panic）。
        info("daemon", "x");
        warn("daemon", "x");
        error("daemon", "x");
        debug("daemon", "x");
        record_event(EventLine::new(LogLevel::Info, EventAction::Scan, 0));
        assert!(tail_events(10).is_empty() || initialized());
    }

    #[test]
    fn rotate_now_works_even_on_fresh_log() {
        let dir = scratch("now");
        let log = logger(&dir);
        log.log(LogLevel::Info, "daemon", "a", None);
        log.rotate_now().expect("輪替");
        assert!(dir.join("itombstoned.log.1").exists());
        assert_eq!(log.written_bytes(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
