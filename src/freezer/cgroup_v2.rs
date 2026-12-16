//! cgroup v2 freezer：逐 pid 寫 `cgroup.freeze`、以 `cgroup.events` 驗證。
//!
//! 路徑樣式來自 `platform_system_core/libprocessgroup/processgroup.cpp`
//! （`ConvertUidPidToPath` = `%s/uid_%d/pid_%d`），掛載點由 `probe` 決定：
//!
//! ```text
//! /sys/fs/cgroup/uid_10234/pid_12001/cgroup.freeze   ← 寫 "1" / "0"
//! /sys/fs/cgroup/uid_10234/pid_12001/cgroup.events   ← 讀 "frozen 1"
//! ```
//!
//! 三個實作重點：
//! 1. **只寫 pid 層級**，絕不寫 `uid_<uid>/cgroup.freeze`（會波及同 UID 的其他 App，D8）。
//! 2. 凍結是**非同步**的：寫完要輪詢 `cgroup.events` 直到 `frozen 1`（上限
//!    `verify_timeout_ms`），否則視為失敗並回滾（契約 §9.2 步驟 6）。
//! 3. 進程隨時可能消失：`ENOENT` 一律視為「正常消失」，由呼叫端決定要不要放棄整個 App。
//!
//! 測試：以 [`FakeCgroupIo`] 模擬檔案系統（含「寫入不生效」的假內核）。

use std::path::{Path, PathBuf};

use crate::error::{AppError, ErrorCode, Result};
use crate::util::fs;

/// 凍結檔名。
pub const FREEZE_FILE: &str = "cgroup.freeze";
/// 事件檔名。
pub const EVENTS_FILE: &str = "cgroup.events";
/// 驗證輪詢間隔（毫秒）。
pub const VERIFY_POLL_MS: u64 = 10;

/// cgroup 檔案存取抽象（測試注入點）。
pub trait CgroupIo: Send + Sync {
    fn read_to_string(&self, path: &Path, max: u64) -> Result<String>;
    fn write_string(&self, path: &Path, value: &str) -> Result<()>;
    fn exists(&self, path: &Path) -> bool;
    fn list_dir(&self, path: &Path) -> Result<Vec<String>>;

    /// 測試專用：讓指定路徑的寫入失敗。實際檔案系統為 no-op。
    fn deny_write(&self, _path: &Path) {}

    /// 測試專用：模擬「寫入成功但 `cgroup.events` 不變」。實際檔案系統為 no-op。
    fn set_ignore_freeze(&self, _ignore: bool) {}

    /// 測試專用：模擬「無論怎麼寫都回 frozen 1」。實際檔案系統為 no-op。
    fn set_stuck_frozen(&self, _stuck: bool) {}
}

/// 真實的 cgroup 檔案系統。
#[derive(Debug, Default, Clone, Copy)]
pub struct RealCgroupIo;

impl CgroupIo for RealCgroupIo {
    fn read_to_string(&self, path: &Path, max: u64) -> Result<String> {
        fs::read_string_capped(path, max)
    }

    fn write_string(&self, path: &Path, value: &str) -> Result<()> {
        std::fs::write(path, value).map_err(|e| {
            let code = match e.kind() {
                std::io::ErrorKind::NotFound => ErrorCode::ECgroupNotFound,
                std::io::ErrorKind::PermissionDenied => ErrorCode::ECgroupWrite,
                _ => ErrorCode::ECgroupWrite,
            };
            AppError::io(code, "write", path, &e)
        })
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<String>> {
        let entries = std::fs::read_dir(path)
            .map_err(|e| AppError::io(ErrorCode::EIo, "readdir", path, &e))?;
        Ok(entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect())
    }
}

/// cgroup v2 存取器。
pub struct CgroupV2 {
    root: PathBuf,
    io: Box<dyn CgroupIo>,
}

impl CgroupV2 {
    pub fn new(root: impl Into<PathBuf>, io: Box<dyn CgroupIo>) -> Self {
        CgroupV2 {
            root: root.into(),
            io,
        }
    }

    /// 預設掛載點 `/sys/fs/cgroup`。
    /// Android 的 cgroup v2 佈局（會自動探索 `uid_*/pid_*` 的真正落點）。
    ///
    /// Android 14+（含 HyperOS/Android 16）把 per-uid cgroup 放在
    /// `/sys/fs/cgroup/apps/uid_<uid>/pid_<pid>`，而不是 `/sys/fs/cgroup/uid_*`。
    pub fn android() -> Self {
        // 不能假設 cgroup2 一定掛在 `/sys/fs/cgroup`：Android 11 的裝置（例如
        // Redmi 10C）可能掛在別的路徑，導致 probe 找得到、這裡卻找不到（實機回報）。
        // 先用 /proc/self/mountinfo 的真實 cgroup2 掛載點，再退回常見路徑。
        for root in android_roots() {
            if let Some(base) = discover_base(&root) {
                return CgroupV2::new(base, Box::new(RealCgroupIo));
            }
        }
        CgroupV2::new("/sys/fs/cgroup", Box::new(RealCgroupIo))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// pid 的目錄。
    pub fn pid_dir(&self, uid: u32, pid: i32) -> PathBuf {
        self.root
            .join(format!("uid_{uid}"))
            .join(format!("pid_{pid}"))
    }

    /// `cgroup.freeze` 的完整路徑。
    pub fn freeze_path(&self, uid: u32, pid: i32) -> PathBuf {
        self.pid_dir(uid, pid).join(FREEZE_FILE)
    }

    /// `cgroup.events` 的完整路徑。
    pub fn events_path(&self, uid: u32, pid: i32) -> PathBuf {
        self.pid_dir(uid, pid).join(EVENTS_FILE)
    }

    /// pid 目錄是否存在（用來區分「進程已死」與「cgroup 結構異常」）。
    pub fn has_pid_dir(&self, uid: u32, pid: i32) -> bool {
        self.io.exists(&self.pid_dir(uid, pid))
    }

    /// 寫入凍結旗標。
    pub fn set_frozen(&self, uid: u32, pid: i32, on: bool) -> Result<()> {
        let path = self.freeze_path(uid, pid);
        self.io.write_string(&path, if on { "1" } else { "0" })
    }

    /// 讀取目前的凍結狀態；pid 目錄不存在回 `Ok(None)`。
    pub fn is_frozen(&self, uid: u32, pid: i32) -> Result<Option<bool>> {
        let path = self.events_path(uid, pid);
        match self.io.read_to_string(&path, 4 * 1024) {
            Ok(text) => Ok(parse_events(&text)),
            Err(err) if err.code == ErrorCode::ENotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// 等待凍結狀態變成 `want`；逾時回 `Ok(false)`。
    pub fn wait_frozen(&self, uid: u32, pid: i32, want: bool, timeout_ms: u64) -> Result<bool> {
        let started = crate::util::mono_ms();
        loop {
            match self.is_frozen(uid, pid)? {
                Some(state) if state == want => return Ok(true),
                // 目錄消失：進程已死，交給呼叫端處理。
                None => return Ok(false),
                _ => {}
            }
            if crate::util::mono_ms().saturating_sub(started) >= timeout_ms {
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(VERIFY_POLL_MS));
        }
    }

    /// 列出某個 uid 目錄下所有 `pid_*`。
    pub fn pids_of_uid(&self, uid: u32) -> Result<Vec<i32>> {
        let dir = self.root.join(format!("uid_{uid}"));
        let entries = self.io.list_dir(&dir)?;
        Ok(entries
            .iter()
            .filter_map(|name| crate::scan::parse_pid_entry(name))
            .collect())
    }

    /// 讀取 `cgroup.freeze` 的原始內容（診斷／測試用）。
    pub fn freeze_raw(&self, uid: u32, pid: i32) -> Result<Option<String>> {
        let path = self.freeze_path(uid, pid);
        match self.io.read_to_string(&path, 64) {
            Ok(text) => Ok(Some(text.trim().to_string())),
            Err(err) if err.code == ErrorCode::ENotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// 測試用：讓某個 pid 的 `cgroup.freeze` 寫入失敗。
    pub fn deny_freeze_write(&self, uid: u32, pid: i32) {
        self.io.deny_write(&self.freeze_path(uid, pid));
    }

    /// 測試用：模擬非同步凍結尚未生效的內核。
    pub fn set_ignore_freeze(&self, ignore: bool) {
        self.io.set_ignore_freeze(ignore);
    }

    /// 測試用：模擬「怎麼寫都還是 frozen 1」的內核。
    pub fn set_stuck_frozen(&self, stuck: bool) {
        self.io.set_stuck_frozen(stuck);
    }
}

/// 解析 `cgroup.events`：找 `frozen <n>`。
pub fn parse_events(text: &str) -> Option<bool> {
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some("frozen") {
            return fields
                .next()
                .and_then(|v| v.parse::<u8>().ok())
                .map(|v| v != 0);
        }
    }
    None
}

/// 測試用 cgroup：以記憶體模擬 `cgroup.freeze` / `cgroup.events`。
#[derive(Default)]
pub struct FakeCgroupIo {
    files: std::sync::Mutex<std::collections::HashMap<PathBuf, String>>,
    dirs: std::sync::Mutex<std::collections::HashSet<PathBuf>>,
    fail_writes: std::sync::Mutex<std::collections::HashSet<PathBuf>>,
    /// `true` 時「寫入成功但 events 永遠是 frozen 0」（模擬非同步未生效）。
    ignore_freeze: std::sync::atomic::AtomicBool,
    /// `true` 時 events 永遠是 frozen 1（模擬解凍不生效）。
    stuck_frozen: std::sync::atomic::AtomicBool,
}

impl FakeCgroupIo {
    pub fn new() -> Self {
        FakeCgroupIo::default()
    }

    /// 建立 `uid_X/pid_Y` 目錄。
    pub fn with_pid_dir(self, uid: u32, pid: i32) -> Self {
        if let Ok(mut dirs) = self.dirs.lock() {
            dirs.insert(PathBuf::from(format!("/sys/fs/cgroup/uid_{uid}/pid_{pid}")));
        }
        self
    }

    /// 讓指定路徑的寫入失敗。
    pub fn fail_on(&self, path: &Path) {
        if let Ok(mut set) = self.fail_writes.lock() {
            set.insert(path.to_path_buf());
        }
    }

    /// 模擬「寫入不生效」的內核。
    pub fn ignore_freeze(&self, ignore: bool) -> &Self {
        self.ignore_freeze
            .store(ignore, std::sync::atomic::Ordering::SeqCst);
        self
    }

    /// 目前的凍結值（測試斷言用）。
    pub fn freeze_value(&self, uid: u32, pid: i32) -> Option<String> {
        let path = PathBuf::from(format!("/sys/fs/cgroup/uid_{uid}/pid_{pid}/cgroup.freeze"));
        self.files.lock().ok()?.get(&path).cloned()
    }

    fn freeze_path_of(events: &Path) -> PathBuf {
        events.with_file_name(FREEZE_FILE)
    }
}

impl CgroupIo for FakeCgroupIo {
    fn read_to_string(&self, path: &Path, _max: u64) -> Result<String> {
        if path.file_name().and_then(|n| n.to_str()) == Some(EVENTS_FILE) {
            // 目錄不存在 → 視同檔案不存在（進程已死）。
            let exists = path
                .parent()
                .map(|dir| {
                    self.dirs
                        .lock()
                        .map(|dirs| dirs.contains(dir))
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if !exists {
                return Err(AppError::new(ErrorCode::ENotFound, "fake: no pid dir"));
            }
            if self.stuck_frozen.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok("frozen 1\npopulated 1\n".to_string());
            }
            let freeze_path = Self::freeze_path_of(path);
            let ignore = self.ignore_freeze.load(std::sync::atomic::Ordering::SeqCst);
            let value = if ignore {
                "0".to_string()
            } else {
                self.files
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&freeze_path).cloned())
                    .unwrap_or_else(|| "0".to_string())
            };
            return Ok(format!("frozen {value}\npopulated 1\n"));
        }
        self.files
            .lock()
            .ok()
            .and_then(|map| map.get(path).cloned())
            .ok_or_else(|| AppError::new(ErrorCode::ENotFound, "fake: not found"))
    }

    fn write_string(&self, path: &Path, value: &str) -> Result<()> {
        if self
            .fail_writes
            .lock()
            .map(|set| set.contains(path))
            .unwrap_or(false)
        {
            return Err(AppError::new(ErrorCode::ECgroupWrite, "fake: write denied")
                .with_detail("path", serde_json::json!(path.to_string_lossy())));
        }
        if let Some(parent) = path.parent() {
            if !self
                .dirs
                .lock()
                .map(|dirs| dirs.contains(parent))
                .unwrap_or(false)
            {
                return Err(
                    AppError::new(ErrorCode::ECgroupNotFound, "fake: no pid dir")
                        .with_detail("path", serde_json::json!(parent.to_string_lossy())),
                );
            }
        }
        if let Ok(mut map) = self.files.lock() {
            map.insert(path.to_path_buf(), value.to_string());
        }
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.dirs
            .lock()
            .map(|dirs| dirs.contains(path))
            .unwrap_or(false)
    }

    fn deny_write(&self, path: &Path) {
        self.fail_on(path);
    }

    fn set_ignore_freeze(&self, ignore: bool) {
        self.ignore_freeze
            .store(ignore, std::sync::atomic::Ordering::SeqCst);
    }

    fn set_stuck_frozen(&self, stuck: bool) {
        self.stuck_frozen
            .store(stuck, std::sync::atomic::Ordering::SeqCst);
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<String>> {
        let prefix = format!("{}/", path.display());
        let mut out: Vec<String> = self
            .dirs
            .lock()
            .map(|dirs| {
                dirs.iter()
                    .filter_map(|dir| {
                        let text = dir.to_string_lossy().into_owned();
                        text.strip_prefix(&prefix).map(|rest| rest.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out.dedup();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cgroup(fake: FakeCgroupIo) -> CgroupV2 {
        CgroupV2::new("/sys/fs/cgroup", Box::new(fake))
    }

    #[test]
    fn paths_match_libprocessgroup_layout() {
        let cg = cgroup(FakeCgroupIo::new());
        assert_eq!(
            cg.pid_dir(10234, 12001),
            PathBuf::from("/sys/fs/cgroup/uid_10234/pid_12001")
        );
        assert_eq!(
            cg.freeze_path(10234, 12001),
            PathBuf::from("/sys/fs/cgroup/uid_10234/pid_12001/cgroup.freeze")
        );
        assert_eq!(
            cg.events_path(10234, 12001),
            PathBuf::from("/sys/fs/cgroup/uid_10234/pid_12001/cgroup.events")
        );
    }

    #[test]
    fn writes_and_reads_freeze_state() {
        let fake = FakeCgroupIo::new().with_pid_dir(10234, 12001);
        let cg = cgroup(fake);
        assert_eq!(cg.is_frozen(10234, 12001).expect("read"), Some(false));

        cg.set_frozen(10234, 12001, true).expect("freeze");
        assert_eq!(cg.is_frozen(10234, 12001).expect("read"), Some(true));

        cg.set_frozen(10234, 12001, false).expect("thaw");
        assert_eq!(cg.is_frozen(10234, 12001).expect("read"), Some(false));
    }

    #[test]
    fn missing_pid_dir_is_reported_as_not_found() {
        let cg = cgroup(FakeCgroupIo::new());
        assert!(!cg.has_pid_dir(10234, 12001));
        let err = cg.set_frozen(10234, 12001, true).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ECgroupNotFound);
        assert_eq!(cg.is_frozen(10234, 12001).expect("read"), None);
    }

    #[test]
    fn write_denied_maps_to_cgroup_write() {
        let fake = FakeCgroupIo::new().with_pid_dir(10234, 12001);
        fake.fail_on(Path::new(
            "/sys/fs/cgroup/uid_10234/pid_12001/cgroup.freeze",
        ));
        let cg = cgroup(fake);
        let err = cg.set_frozen(10234, 12001, true).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ECgroupWrite);
    }

    #[test]
    fn wait_frozen_succeeds_and_times_out() {
        let fake = FakeCgroupIo::new().with_pid_dir(10234, 12001);
        let cg = cgroup(fake);
        cg.set_frozen(10234, 12001, true).expect("freeze");
        assert!(cg.wait_frozen(10234, 12001, true, 200).expect("wait"));

        // 寫入不生效 → 等不到 frozen 1，必須回 false 而不是無限等待。
        let fake = FakeCgroupIo::new().with_pid_dir(10234, 12001);
        fake.ignore_freeze(true);
        let cg = cgroup(fake);
        cg.set_frozen(10234, 12001, true).expect("write ok");
        let started = crate::util::mono_ms();
        assert!(!cg.wait_frozen(10234, 12001, true, 80).expect("timeout"));
        assert!(crate::util::mono_ms() - started >= 80, "必須等滿逾時");
    }

    #[test]
    fn wait_returns_false_when_dir_disappears() {
        let cg = cgroup(FakeCgroupIo::new());
        assert!(!cg.wait_frozen(10234, 12001, true, 200).expect("wait"));
    }

    #[test]
    fn parses_events_text() {
        assert_eq!(parse_events("frozen 1\npopulated 1\n"), Some(true));
        assert_eq!(parse_events("frozen 0\npopulated 0\n"), Some(false));
        assert_eq!(parse_events("populated 1\n"), None);
        assert_eq!(parse_events("frozen x\n"), None);
        assert_eq!(parse_events(""), None);
    }

    #[test]
    fn lists_pids_of_uid() {
        let fake = FakeCgroupIo::new()
            .with_pid_dir(10234, 12001)
            .with_pid_dir(10234, 12002);
        let cg = cgroup(fake);
        let mut pids = cg.pids_of_uid(10234).expect("list");
        pids.sort_unstable();
        assert_eq!(pids, vec![12001, 12002]);
        // 不存在的 uid 回空清單（fake 的 list_dir 不報錯）。
        assert!(cg.pids_of_uid(10300).expect("list").is_empty());
    }
}

/// 可能的 cgroup2 根目錄：mountinfo 的真實掛載點優先，其次常見路徑。
pub fn android_roots() -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(text) = std::fs::read_to_string("/proc/self/mountinfo") {
        if let Some(root) = crate::probe::parse_mountinfo(&text).cgroup2_root {
            roots.push(std::path::PathBuf::from(root));
        }
    }
    for fallback in [
        "/sys/fs/cgroup",
        "/sys/fs/cgroup/apps",
        "/sys/fs/cgroup/system",
    ] {
        let path = std::path::PathBuf::from(fallback);
        if !roots.contains(&path) {
            roots.push(path);
        }
    }
    roots
}

/// 在多個候選根目錄中挑出第一個可用的 base（可測試）。
pub fn pick_base(roots: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    roots.iter().find_map(|root| discover_base(root))
}

/// 找出真正包含 `uid_*/pid_*/cgroup.freeze` 的目錄。
///
/// 依序檢查：`<root>`、`<root>/apps`、`<root>/system`。任何一個目錄底下
/// 有 `uid_*` → 其內有 `pid_*` → 內含 `cgroup.freeze`，即為 base。
pub fn discover_base(root: &std::path::Path) -> Option<std::path::PathBuf> {
    let candidates = [root.to_path_buf(), root.join("apps"), root.join("system")];
    for base in candidates {
        let entries = match std::fs::read_dir(&base) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("uid_") {
                continue;
            }
            let pids = match std::fs::read_dir(entry.path()) {
                Ok(pids) => pids,
                Err(_) => continue,
            };
            for pid in pids.flatten() {
                if pid.path().join(FREEZE_FILE).exists() {
                    return Some(base);
                }
            }
        }
    }
    None
}

/// 在 base 底下找一個具體的 `cgroup.freeze` 樣本（probe 回報用）。
pub fn discover_sample(base: &std::path::Path) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(base).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("uid_") {
            continue;
        }
        for pid in std::fs::read_dir(entry.path()).ok()?.flatten() {
            let freeze = pid.path().join(FREEZE_FILE);
            if freeze.exists() {
                return Some(freeze);
            }
        }
    }
    None
}

#[cfg(test)]
mod discover_tests {
    use super::*;

    fn touch_freeze(base: &std::path::Path, uid: u32, pid: i32) {
        let dir = base.join(format!("uid_{uid}")).join(format!("pid_{pid}"));
        std::fs::create_dir_all(&dir).expect("目錄");
        std::fs::write(dir.join(FREEZE_FILE), "0").expect("檔案");
    }

    #[test]
    fn discovers_flat_layout() {
        let root = crate::util::scratch_dir("cgroup_flat");
        touch_freeze(&root, 10234, 12001);
        assert_eq!(discover_base(&root), Some(root.clone()));
        let cg = CgroupV2::new(&root, Box::new(RealCgroupIo));
        assert_eq!(
            cg.freeze_path(10234, 12001),
            root.join("uid_10234").join("pid_12001").join(FREEZE_FILE)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_apps_layout() {
        // 實機（Android 16）的形狀：/sys/fs/cgroup/apps/uid_*/pid_*
        let root = crate::util::scratch_dir("cgroup_apps");
        let apps = root.join("apps");
        std::fs::create_dir_all(&apps).expect("apps");
        touch_freeze(&apps, 10360, 5555);
        assert_eq!(discover_base(&root), Some(apps.clone()));
        let cg = CgroupV2::new(discover_base(&root).expect("base"), Box::new(RealCgroupIo));
        assert_eq!(
            cg.freeze_path(10360, 5555),
            apps.join("uid_10360").join("pid_5555").join(FREEZE_FILE)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn picks_first_root_with_freeze() {
        // 第一個 root 是空的 cgroup2 掛載點 → 必須繼續找第二個（實機 Redmi 10C 的情境）。
        let empty = crate::util::scratch_dir("cg_empty_root");
        let real = crate::util::scratch_dir("cg_real_root");
        touch_freeze(&real, 10234, 12001);
        let picked = pick_base(&[empty.clone(), real.clone()]).expect("要挑到第二個");
        assert_eq!(picked, real);
        let _ = std::fs::remove_dir_all(&empty);
        let _ = std::fs::remove_dir_all(&real);
    }

    #[test]
    fn returns_none_without_freeze_file() {
        let root = crate::util::scratch_dir("cgroup_empty");
        std::fs::create_dir_all(root.join("apps").join("uid_1000")).expect("dirs");
        assert_eq!(discover_base(&root), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
