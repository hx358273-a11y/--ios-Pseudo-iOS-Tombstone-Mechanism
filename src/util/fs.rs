//! 檔案系統工具：有上限的讀取、原子寫入、inotify 監視。
//!
//! 為什麼不用 `std::fs::read_to_string`：
//! 1. `/proc`、`/data/system` 下的檔案可能突然變成 0 byte 或爆量（例如
//!    `dumpsys` 的暫存輸出），無上限讀取會讓 daemon 被 OOM 殺掉。
//! 2. 設定檔與 `frozen.state` 必須「原子替換」：Android 上檔案常被 rename
//!    覆蓋，若直接 `truncate + write`，守護進程在斷電/被殺時會讀到半截檔案。
//!
//! 所有函式都回傳 [`Result`]；`NotFound` 由呼叫端決定是忽略（`/proc`）還是
//! 失敗（`frozen.state`）。

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};

use crate::error::{AppError, ErrorCode, Result};

/// 小型文字檔上限（`frozen.state`、`boot_guard`、`packages.list` 之類）。
pub const MAX_SMALL: u64 = 64 * 1024;
/// 中型文字檔上限（`whitelist.json`、`settings.json`、`packages.list`）。
pub const MAX_MEDIUM: u64 = 1024 * 1024;
/// 大型輸出上限（`dumpsys` 轉存、probe 報告）。
pub const MAX_LARGE: u64 = 4 * 1024 * 1024;

/// 檔案指紋：用 `(mtime_ms, size)` 判斷是否需要重新解析。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint {
    pub mtime_ms: i64,
    pub size: u64,
}

/// 讀寫錯誤轉換：`ENOENT` 一律映射成 [`ErrorCode::ENotFound`]，讓「目標已消失」
/// 與「真正的 I/O 故障」在呼叫端可以分開處理（契約 I2 / D20）。
fn open_error(stage: &str, path: &Path, err: &io::Error) -> AppError {
    let code = match err.kind() {
        io::ErrorKind::NotFound => ErrorCode::ENotFound,
        _ => ErrorCode::EIo,
    };
    AppError::io(code, stage, path, err)
}

/// 有上限的二進位讀取。超過上限回 [`ErrorCode::EFileTooLarge`]，不會先吃光記憶體。
pub fn read_bytes_capped(path: &Path, max: u64) -> Result<Vec<u8>> {
    let file = File::open(path).map_err(|e| open_error("open", path, &e))?;
    let mut buf: Vec<u8> = Vec::new();
    // 多讀 1 byte 以便判斷「剛好等於上限」與「超過上限」。
    let mut limited = file.take(max.saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .map_err(|e| open_error("read", path, &e))?;
    if buf.len() as u64 > max {
        return Err(AppError::new(
            ErrorCode::EFileTooLarge,
            format!("{} 超過讀取上限 {max} bytes", path.display()),
        )
        .with_detail("path", serde_json::json!(path.to_string_lossy()))
        .with_detail("limit", serde_json::json!(max)));
    }
    Ok(buf)
}

/// 有上限的文字讀取；非 UTF-8 位元組以 `U+FFFD` 取代（`/proc` 偶有髒資料）。
pub fn read_string_capped(path: &Path, max: u64) -> Result<String> {
    let bytes = read_bytes_capped(path, max)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 讀取；檔案不存在時回 `Ok(None)`（`/proc/<pid>` 消失是正常情況）。
pub fn read_optional(path: &Path, max: u64) -> Result<Option<Vec<u8>>> {
    match read_bytes_capped(path, max) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.code == ErrorCode::ENotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 是否為 `ENOENT`／`ESRCH` 之類「目標已消失」的錯誤（呼叫端可視為正常）。
pub fn is_gone(err: &AppError) -> bool {
    matches!(err.code, ErrorCode::ENotFound | ErrorCode::EProcGone)
}

/// 原子寫入：同目錄 temp → `fsync` → `rename` → `fsync(dir)`。
///
/// 檔案權限固定 0600（root 專用）；若父目錄不存在會以 0700 建立。
/// 任何一步失敗都會清掉 temp 檔並回 [`ErrorCode::EStateWrite`] 或 [`ErrorCode::EIo`]。
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    ensure_dir(&parent, 0o700)?;

    let file_name = match path.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => {
            return Err(AppError::new(
                ErrorCode::EUsage,
                format!("{} 不是合法的檔案路徑", path.display()),
            ))
        }
    };
    let tmp = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));

    let write_result = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        // 目錄 fsync：確保 rename 本身落地（rename 只保證原子，不保證持久）。
        if let Ok(dir) = File::open(&parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if let Err(e) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::io(
            ErrorCode::EStateWrite,
            "atomic_write",
            path,
            &e,
        ));
    }
    Ok(())
}

/// 文字版 [`atomic_write`]。
pub fn atomic_write_str(path: &Path, data: &str) -> Result<()> {
    atomic_write(path, data.as_bytes())
}

/// 建立目錄（含父目錄）並設定權限；已存在時只補權限，不報錯。
pub fn ensure_dir(path: &Path, mode: u32) -> Result<()> {
    if !path.is_dir() {
        fs::create_dir_all(path).map_err(|e| AppError::io(ErrorCode::EIo, "mkdir", path, &e))?;
    }
    set_mode(path, mode)
}

/// 設定檔案／目錄權限（例如 socket 0600、run 目錄 0700）。
pub fn set_mode(path: &Path, mode: u32) -> Result<()> {
    let meta = fs::metadata(path).map_err(|e| AppError::io(ErrorCode::EIo, "stat", path, &e))?;
    if meta.mode() & 0o7777 == mode {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| AppError::io(ErrorCode::EIo, "chmod", path, &e))
}

/// 取檔案指紋；不存在回 `None`（不視為錯誤，用於「有變才重讀」）。
pub fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = fs::metadata(path).ok()?;
    Some(Fingerprint {
        mtime_ms: meta.mtime().saturating_mul(1000) + (meta.mtime_nsec() / 1_000_000),
        size: meta.len(),
    })
}

/// 檔案是否存在（不區分檔案／目錄）。
pub fn exists(path: &Path) -> bool {
    path.exists()
}

/// 是否為一般檔案。
pub fn is_file(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

/// 讀取符號連結目標（`/proc/<pid>/exe`）；失敗回 `None`。
pub fn read_link(path: &Path) -> Option<String> {
    fs::read_link(path)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// 讀取 `/proc/sys/kernel/random/boot_id`（每次開機不同的 UUID）。
///
/// 用於判斷 `frozen.state` 是否為「上一次開機」的殘留：跨開機的 pid 一定
/// 已经失效，只需清狀態、不可依 pid 解凍（防 PID 重用誤傷，契約 D11）。
pub fn read_boot_id() -> Result<String> {
    let path = Path::new("/proc/sys/kernel/random/boot_id");
    let raw = read_string_capped(path, 128)?;
    let id = raw.trim();
    if id.is_empty() {
        return Err(AppError::new(ErrorCode::EIo, "boot_id 為空"));
    }
    if id.len() > 64 || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err(AppError::new(ErrorCode::EIo, "boot_id 格式不合法")
            .with_detail("value", serde_json::json!(id)));
    }
    Ok(id.to_string())
}

/// `inotify` 目錄監視器。
///
/// **監視父目錄而不是檔案**：Android 更新設定檔的方式是「寫 tmp → rename」，
/// 對檔案本身的 watch 會在第一次 rename 後失效（舊作已踩過這個坑）。
/// 事件只比對檔名，命中 `names` 才回報「有變」。
pub struct DirWatcher {
    fd: RawFd,
    dirs: Vec<PathBuf>,
    names: Vec<String>,
}

impl DirWatcher {
    /// 建立監視器；`dirs` 中不存在的目錄會被跳過。
    ///
    /// 失敗（例如內核缺 inotify）回 `Err`，呼叫端應降級為 `stat` 輪詢。
    pub fn new(dirs: &[&Path], names: &[&str]) -> Result<DirWatcher> {
        // SAFETY: inotify_init1 只回傳新的 fd（或 -1）；旗標是合法 bitmask。
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(AppError::from_errno(
                ErrorCode::EIo,
                last_errno(),
                "inotify_init1",
            ));
        }
        let mut watcher = DirWatcher {
            fd,
            dirs: Vec::new(),
            names: names.iter().map(|s| (*s).to_string()).collect(),
        };
        let mask = libc::IN_CLOSE_WRITE
            | libc::IN_MOVED_TO
            | libc::IN_MOVED_FROM
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_ATTRIB;
        for dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            let Ok(c_path) = CString::new(dir.to_string_lossy().as_bytes().to_vec()) else {
                continue;
            };
            // SAFETY: fd 有效、c_path 是 NUL 結尾字串、mask 合法。
            let wd = unsafe { libc::inotify_add_watch(watcher.fd, c_path.as_ptr(), mask) };
            if wd >= 0 {
                watcher.dirs.push((*dir).to_path_buf());
            }
        }
        Ok(watcher)
    }

    /// 盡力而為版本：不支援 inotify 時回 `None`（由呼叫端降級）。
    pub fn try_new(dirs: &[&Path], names: &[&str]) -> Option<DirWatcher> {
        DirWatcher::new(dirs, names).ok()
    }

    /// 目前成功掛上 watch 的目錄（測試與診斷用）。
    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// 原始 fd，供主迴圈用 `poll()` 同時等待 inotify 與計時器。
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd
    }

    /// 等待事件最多 `timeout_ms`（0 = 立即返回，-1 = 無限）。
    ///
    /// 回傳 `true` 表示「有我們關心的檔名變動」，呼叫端應重新載入設定。
    /// `EINTR`（被訊號打斷）回 `Ok(false)`，主迴圈會自行檢查停止旗標。
    pub fn wait(&self, timeout_ms: i32) -> Result<bool> {
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd 是有效的單一 pollfd；nfds=1。
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc < 0 {
            let errno = last_errno();
            if errno == libc::EINTR {
                return Ok(false);
            }
            return Err(AppError::from_errno(ErrorCode::EIo, errno, "poll(inotify)"));
        }
        if rc == 0 || (pfd.revents & libc::POLLIN) == 0 {
            return Ok(false);
        }
        self.drain()
    }

    /// 清空事件佇列並回報是否有關心的檔名。
    fn drain(&self) -> Result<bool> {
        let mut changed = false;
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: buf 是可寫的 4096 bytes；回傳值 <= buf.len()。
            let n =
                unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n < 0 {
                let errno = last_errno();
                if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK {
                    break;
                }
                if errno == libc::EINTR {
                    continue;
                }
                return Err(AppError::from_errno(ErrorCode::EIo, errno, "read(inotify)"));
            }
            if n == 0 {
                break;
            }
            if self.consume_events(&buf[..n as usize]) {
                changed = true;
            }
        }
        Ok(changed)
    }

    /// 解析一段 `inotify_event` 串流。格式（Linux）：
    /// `i32 wd; u32 mask; u32 cookie; u32 len; char name[len]`。
    fn consume_events(&self, buf: &[u8]) -> bool {
        let mut changed = false;
        let mut off = 0usize;
        while off + 16 <= buf.len() {
            let mask = u32::from_ne_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
            let len =
                u32::from_ne_bytes([buf[off + 12], buf[off + 13], buf[off + 14], buf[off + 15]])
                    as usize;
            let name_end = off + 16 + len;
            if name_end > buf.len() {
                break;
            }
            if mask & libc::IN_Q_OVERFLOW != 0 {
                // 佇列溢出代表「一定漏了事件」→ 直接要求重載（保守）。
                return true;
            }
            let raw = &buf[off + 16..name_end];
            let name_len = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
            if let Ok(name) = std::str::from_utf8(&raw[..name_len]) {
                if self.names.iter().any(|n| n == name) {
                    changed = true;
                }
            }
            off = name_end;
        }
        changed
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        if self.fd >= 0 {
            // SAFETY: fd 由本物件持有，未被其他物件關閉。
            unsafe {
                libc::close(self.fd);
            }
        }
    }
}

/// `libc` 呼叫後的 errno（取不到時回 -1）。
fn last_errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static SEQ: AtomicU32 = AtomicU32::new(0);

    /// 每個測試用獨立目錄，避免平行測試互踩。
    fn temp_dir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "itombstone_test_{}_{}_{n}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("建立測試目錄");
        dir
    }

    #[test]
    fn atomic_write_roundtrip_and_mode() {
        let dir = temp_dir("atomic");
        let path = dir.join("frozen.state");
        atomic_write(&path, b"hello").expect("寫入");
        assert_eq!(fs::read(&path).expect("讀回"), b"hello");
        // 覆蓋寫入不得留下前半段內容。
        atomic_write_str(&path, "hello world").expect("覆寫");
        assert_eq!(fs::read_to_string(&path).expect("讀回"), "hello world");
        let mode = fs::metadata(&path).expect("metadata").mode() & 0o777;
        assert_eq!(mode, 0o600, "設定/狀態檔必須 0600");
        // 目錄內不得殘留 temp 檔。
        let leftovers: Vec<String> = fs::read_dir(&dir)
            .expect("readdir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "殘留 temp：{leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_creates_missing_parent() {
        let dir = temp_dir("mkdir");
        let nested = dir.join("a/b/c/file.json");
        atomic_write(&nested, b"{}").expect("建立父目錄並寫入");
        assert!(nested.is_file());
        assert_eq!(fs::metadata(&nested).expect("meta").mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn capped_reads_reject_oversize_and_missing() {
        let dir = temp_dir("capped");
        let path = dir.join("big.txt");
        fs::write(&path, vec![b'x'; 2048]).expect("寫入 2KB");
        assert!(read_bytes_capped(&path, 4096).is_ok());
        let err = read_bytes_capped(&path, 1024).expect_err("應超過上限");
        assert_eq!(err.code, ErrorCode::EFileTooLarge);
        assert_eq!(err.detail["limit"], serde_json::json!(1024));

        let missing = dir.join("nope");
        let err = read_bytes_capped(&missing, 16).expect_err("應不存在");
        // ENOENT 必須映射成 E_NOT_FOUND（呼叫端才可視為「正常消失」）。
        assert_eq!(err.code, ErrorCode::ENotFound);
        assert!(is_gone(&err));
        // read_optional 把 NotFound 轉成 None。
        assert!(read_optional(&missing, 16).expect("optional").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fingerprint_changes_with_content() {
        let dir = temp_dir("fp");
        let path = dir.join("x");
        assert!(fingerprint(&path).is_none());
        fs::write(&path, b"a").expect("寫入");
        let f1 = fingerprint(&path).expect("指紋");
        assert_eq!(f1.size, 1);
        fs::write(&path, b"abcdef").expect("覆寫");
        let f2 = fingerprint(&path).expect("指紋");
        assert_eq!(f2.size, 6);
        assert_ne!(f1, f2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watcher_reports_matching_name_only() {
        let dir = temp_dir("watch");
        let watcher = match DirWatcher::try_new(&[dir.as_path()], &["whitelist.json"]) {
            Some(w) => w,
            None => return, // 環境不支援 inotify：跳過（不是失敗）
        };
        assert_eq!(watcher.dirs().len(), 1);

        // 不相關的檔名不應觸發。
        fs::write(dir.join("other.txt"), b"x").expect("寫入");
        let hit = watcher.wait(200).expect("wait");
        assert!(!hit, "不相關檔名不應回報變動");

        // 目標檔名（模擬 Android 的 rename 更新）應觸發。
        let tmp = dir.join(".whitelist.json.tmp");
        fs::write(&tmp, b"{}").expect("寫入 tmp");
        fs::rename(&tmp, dir.join("whitelist.json")).expect("rename");
        let hit = watcher.wait(500).expect("wait");
        assert!(hit, "rename 到目標檔名應回報變動");

        // 清空後再 wait 不應再觸發。
        assert!(!watcher.wait(100).expect("wait"), "事件應已被清空");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watcher_skips_missing_dirs() {
        let dir = temp_dir("watch2");
        let missing = dir.join("missing");
        let w = DirWatcher::try_new(&[missing.as_path(), dir.as_path()], &["a"]).expect("建立");
        assert_eq!(w.dirs().len(), 1);
        assert!(w.wait(0).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_link_on_self_proc() {
        // /proc/self/exe 在任何 Linux 上都存在。
        let exe = read_link(Path::new("/proc/self/exe"));
        assert!(exe.is_some(), "應可讀取 /proc/self/exe");
        assert!(read_link(Path::new("/proc/self/definitely_missing")).is_none());
    }

    #[test]
    fn boot_id_shape_when_available() {
        match read_boot_id() {
            Ok(id) => {
                assert!(!id.is_empty());
                assert!(id.len() <= 64);
                assert!(id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
            }
            // 極端的容器環境可能沒有 /proc/sys/kernel/random/boot_id：不視為失敗。
            Err(e) => assert!(matches!(e.code, ErrorCode::EIo | ErrorCode::ENotFound)),
        }
    }
}
