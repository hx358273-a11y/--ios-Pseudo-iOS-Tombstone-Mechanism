//! `state/frozen.state` 的載入、驗證與原子落盤（契約 §6.5、D11、I4）。
//!
//! 這個檔案是「可還原」的核心：
//! - daemon 啟動時用它做**啟動自檢解凍**（上次殘留）；
//! - guardian 在父進程死亡後用它救援；
//! - `unfreeze-all --force` 在 daemon 不在時用它救援。
//!
//! 因此本檔的容錯方向很明確：**寧可丟掉可疑資料，也不要拿可疑資料去動別人的進程。**
//! 任何一筆不合法的 entry（pid 不合理、缺 starttime、套件名非法）都會被丟棄並計數，
//! 由呼叫端寫入日誌／UI。

use std::path::{Path, PathBuf};

use crate::error::SCHEMA_VERSION;
use crate::error::{AppError, ErrorCode, Result};
use crate::model::{FrozenEntry, FrozenProc, FrozenStateFile};
use crate::util::fs;
use crate::util::valid_package;

/// 預設目錄（模組根下的 `state/`）。
pub const STATE_DIR: &str = "/data/adb/modules/itombstone_pro/state";
/// 檔名。
pub const FROZEN_STATE_NAME: &str = "frozen.state";
/// 讀取上限（幾十筆 entry 只有幾 KB）。
pub const MAX_BYTES: u64 = 256 * 1024;
/// pid 的合理下限（0/1/2 是內核執行緒，永不處理）。
pub const MIN_PID: i32 = 3;

/// 載入結果。
#[derive(Debug)]
pub struct LoadOutcome {
    /// 可安全使用的狀態（已清除跨開機與不合法資料）。
    pub state: FrozenStateFile,
    /// 是否因為 `boot_id` 不符而丟棄整份 entry（上一次開機的殘留）。
    pub stale_boot: bool,
    /// 被丟棄的不合法 entry 數量。
    pub dropped_entries: usize,
    /// 檔案損壞的說明（`Some` 時呼叫端應記 issue；狀態為空）。
    pub corrupt: Option<String>,
}

impl LoadOutcome {
    /// 是否沒有任何需要救援的項目。
    pub fn is_empty(&self) -> bool {
        self.state.entries.is_empty()
    }

    /// 是否有需要處理的異常（給 `unfreeze-all --force` 判斷退出碼）。
    pub fn is_corrupt(&self) -> bool {
        self.corrupt.is_some()
    }
}

/// `frozen.state` 的存取器。
#[derive(Debug, Clone)]
pub struct StateStore {
    path: PathBuf,
}

impl StateStore {
    /// 指定完整檔案路徑。
    pub fn new(path: impl Into<PathBuf>) -> Self {
        StateStore { path: path.into() }
    }

    /// 生產環境路徑（Android）。
    pub fn android() -> Self {
        StateStore::new(Path::new(STATE_DIR).join(FROZEN_STATE_NAME))
    }

    /// 目前使用的路徑。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 檔案是否存在（不解析）。
    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    /// 讀取並清理。
    ///
    /// 回傳 `Err` 只在「檔案存在但無法讀取」（權限／IO）時發生；**內容損壞**
    /// 會回 `Ok` 並帶 `corrupt`，因為呼叫端（尤其是 `--force` 救援）必須能繼續。
    pub fn load(&self, boot_id: &str, now_ms: u64, daemon_pid: u32) -> Result<LoadOutcome> {
        let bytes = match fs::read_optional(&self.path, MAX_BYTES) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(self.empty_outcome(boot_id, now_ms, daemon_pid)),
            Err(err) if err.code == ErrorCode::EFileTooLarge => {
                // 過大＝不是我們寫的檔案：當成損壞，但不嘗試解析。
                return Ok(LoadOutcome {
                    state: FrozenStateFile::empty(boot_id, now_ms, daemon_pid),
                    stale_boot: false,
                    dropped_entries: 0,
                    corrupt: Some(format!("frozen.state 過大：{}", err.message)),
                });
            }
            Err(err) => return Err(err),
        };
        Ok(parse_state(&bytes, boot_id, now_ms, daemon_pid))
    }

    /// 原子寫入（`0600`、暫存檔 + rename）。
    pub fn save(&self, state: &FrozenStateFile) -> Result<()> {
        let value = crate::util::json::to_value(state)?;
        crate::util::json::write_json_file(&self.path, &value)
    }

    /// 空狀態。
    pub fn empty_outcome(&self, boot_id: &str, now_ms: u64, daemon_pid: u32) -> LoadOutcome {
        LoadOutcome {
            state: FrozenStateFile::empty(boot_id, now_ms, daemon_pid),
            stale_boot: false,
            dropped_entries: 0,
            corrupt: None,
        }
    }
}

/// 解析並清理 `frozen.state` 的位元組（純函式，可測試）。
pub fn parse_state(bytes: &[u8], boot_id: &str, now_ms: u64, daemon_pid: u32) -> LoadOutcome {
    let text = String::from_utf8_lossy(bytes);
    let value: serde_json::Value = match serde_json::from_str(text.trim()) {
        Ok(value) => value,
        Err(err) => {
            return LoadOutcome {
                state: FrozenStateFile::empty(boot_id, now_ms, daemon_pid),
                stale_boot: false,
                dropped_entries: 0,
                corrupt: Some(format!("JSON 解析失敗：{err}")),
            };
        }
    };
    let version_ok = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .map(|v| v == u64::from(SCHEMA_VERSION))
        .unwrap_or(false);
    if !version_ok {
        return LoadOutcome {
            state: FrozenStateFile::empty(boot_id, now_ms, daemon_pid),
            stale_boot: false,
            dropped_entries: 0,
            corrupt: Some("schema_version 不符".to_string()),
        };
    }
    let file: FrozenStateFile = match serde_json::from_value(value) {
        Ok(file) => file,
        Err(err) => {
            return LoadOutcome {
                state: FrozenStateFile::empty(boot_id, now_ms, daemon_pid),
                stale_boot: false,
                dropped_entries: 0,
                corrupt: Some(format!("結構不符：{err}")),
            };
        }
    };

    // 跨開機：進程早已消失，只需要清狀態，不可依 pid 解凍（D11）。
    if file.boot_id != boot_id {
        return LoadOutcome {
            state: FrozenStateFile::empty(boot_id, now_ms, daemon_pid),
            stale_boot: true,
            dropped_entries: file.entries.len(),
            corrupt: None,
        };
    }

    let mut kept: Vec<FrozenEntry> = Vec::new();
    let mut dropped = 0usize;
    let mut seen: Vec<String> = Vec::new();
    for entry in file.entries {
        if let Some(cleaned) = sanitize_entry(entry) {
            if seen.iter().any(|p| p == &cleaned.package) {
                // 同一套件重複（例如舊版寫壞）→ 只留第一筆。
                dropped += 1;
                continue;
            }
            seen.push(cleaned.package.clone());
            kept.push(cleaned);
        } else {
            dropped += 1;
        }
    }

    LoadOutcome {
        state: FrozenStateFile {
            schema_version: SCHEMA_VERSION,
            boot_id: boot_id.to_string(),
            written_ts_ms: file.written_ts_ms,
            daemon_pid,
            entries: kept,
        },
        stale_boot: false,
        dropped_entries: dropped,
        corrupt: None,
    }
}

/// 清理一筆 entry；不合法回 `None`。
pub fn sanitize_entry(mut entry: FrozenEntry) -> Option<FrozenEntry> {
    if !valid_package(&entry.package) || !crate::pkg::uid_map::is_user_app_uid(entry.uid) {
        return None;
    }
    entry.procs.retain(is_valid_proc);
    if entry.procs.is_empty() {
        return None;
    }
    // 指紋字串壞掉不影響解凍（我們用 pid+starttime 校驗），只補成空字串。
    if entry.fingerprint_value().is_none() {
        entry.fingerprint.clear();
    }
    Some(entry)
}

/// 進程記錄是否可能有效。
pub fn is_valid_proc(proc: &FrozenProc) -> bool {
    proc.pid >= MIN_PID && proc.starttime_ticks > 0
}

/// `state/boot_guard`：連續「開機後未穩定」的次數（契約 五-6、§8.4）。
///
/// 檔案格式：`<count>|<last_ts_ms>|<version>`（由 `post-fs-data.sh` 遞增）。
/// daemon 穩定運行 `stable_seconds` 後清零；若計數達到門檻，下次開機進安全模式。
#[derive(Debug, Clone)]
pub struct BootGuard {
    path: PathBuf,
    count: u32,
    last_ts_ms: u64,
}

impl BootGuard {
    /// 讀取（缺檔視為 0 次）。
    pub fn load(path: impl Into<PathBuf>) -> BootGuard {
        let path = path.into();
        let text = fs::read_string_capped(&path, 1024).unwrap_or_default();
        let mut parts = text.trim().split('|');
        let count = parts
            .next()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let last_ts_ms = parts
            .next()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);
        BootGuard {
            path,
            count,
            last_ts_ms,
        }
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    pub fn last_ts_ms(&self) -> u64 {
        self.last_ts_ms
    }

    /// 是否達到「下次開機進安全模式」的門檻。
    pub fn tripped(&self, max_strikes: u32) -> bool {
        self.count >= max_strikes.max(1)
    }

    /// 清零（daemon 穩定後呼叫）。
    pub fn clear(&mut self) -> Result<()> {
        let now = crate::util::now_ms();
        fs::atomic_write_str(
            &self.path,
            &format!("0|{now}|{}", env!("CARGO_PKG_VERSION")),
        )?;
        self.count = 0;
        self.last_ts_ms = now;
        Ok(())
    }
}

/// 安全模式的原因（寫進 `state/safe_mode`，也出現在 `status.safe_mode_reason`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeModeReason {
    BootGuard,
    ConfigInvalid,
    EngineUnavailable,
    Watchdog,
}

impl SafeModeReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            SafeModeReason::BootGuard => "boot_guard",
            SafeModeReason::ConfigInvalid => "config_invalid",
            SafeModeReason::EngineUnavailable => "engine_unavailable",
            SafeModeReason::Watchdog => "watchdog",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "boot_guard" => Some(SafeModeReason::BootGuard),
            "config_invalid" => Some(SafeModeReason::ConfigInvalid),
            "engine_unavailable" => Some(SafeModeReason::EngineUnavailable),
            "watchdog" => Some(SafeModeReason::Watchdog),
            _ => None,
        }
    }
}

/// `state/safe_mode` 標記檔。
#[derive(Debug, Clone)]
pub struct SafeModeMarker {
    path: PathBuf,
}

impl SafeModeMarker {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        SafeModeMarker { path: path.into() }
    }

    /// 讀取原因（沒有標記回 `None`）。
    pub fn read(&self) -> Option<SafeModeReason> {
        let text = fs::read_string_capped(&self.path, 256).ok()?;
        SafeModeReason::parse(&text)
    }

    /// 寫入原因。
    pub fn write(&self, reason: SafeModeReason) -> Result<()> {
        fs::atomic_write_str(&self.path, reason.as_str())
    }

    /// 清除（使用者明確「重新啟用」時）。
    pub fn clear(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(AppError::io(ErrorCode::EIo, "remove", &self.path, &err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{fingerprint_hex, EngineKind};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "itomb_state_{}_{}_{}",
            tag,
            std::process::id(),
            crate::util::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("目錄");
        dir
    }

    fn entry(package: &str, uid: u32, pids: &[(i32, u64)]) -> FrozenEntry {
        FrozenEntry {
            package: package.to_string(),
            uid,
            engine: EngineKind::CgroupV2Binder,
            frozen_ts_ms: 1_000,
            fingerprint: fingerprint_hex(42),
            procs: pids
                .iter()
                .map(|(pid, start)| FrozenProc {
                    pid: *pid,
                    starttime_ticks: *start,
                    binder_frozen: true,
                    cgroup_frozen: true,
                    sigstop: false,
                })
                .collect(),
            rss_kb: 1024,
            cpu_ms_before: 10,
        }
    }

    fn state_with(entries: Vec<FrozenEntry>, boot: &str) -> FrozenStateFile {
        let mut file = FrozenStateFile::empty(boot, 1_000, 1234);
        file.entries = entries;
        file
    }

    #[test]
    fn missing_file_is_empty_and_clean() {
        let dir = scratch("missing");
        let store = StateStore::new(dir.join("frozen.state"));
        let outcome = store.load("boot-a", 5, 1).expect("讀取");
        assert!(outcome.is_empty());
        assert!(!outcome.stale_boot);
        assert!(!outcome.is_corrupt());
        assert_eq!(outcome.state.boot_id, "boot-a");
        assert_eq!(outcome.state.schema_version, SCHEMA_VERSION);
        assert!(!store.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = scratch("roundtrip");
        let store = StateStore::new(dir.join("frozen.state"));
        let file = state_with(
            vec![entry("com.example.app", 10234, &[(12001, 884_422)])],
            "boot-a",
        );
        store.save(&file).expect("寫入");
        assert!(store.exists());

        let outcome = store.load("boot-a", 2_000, 4321).expect("讀取");
        assert!(!outcome.is_corrupt());
        assert_eq!(outcome.state.entries.len(), 1);
        assert_eq!(outcome.state.entries[0].package, "com.example.app");
        assert_eq!(outcome.state.entries[0].procs[0].pid, 12001);
        assert_eq!(outcome.state.daemon_pid, 4321, "載入時更新為當前 pid");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_boot_id_discards_everything() {
        let dir = scratch("stale");
        let store = StateStore::new(dir.join("frozen.state"));
        let file = state_with(
            vec![
                entry("com.example.app", 10234, &[(12001, 1)]),
                entry("com.example.other", 10235, &[(12002, 2)]),
            ],
            "boot-old",
        );
        store.save(&file).expect("寫入");

        let outcome = store.load("boot-new", 2_000, 1).expect("讀取");
        assert!(outcome.stale_boot);
        assert!(outcome.is_empty(), "跨開機不可留下任何 entry");
        assert_eq!(outcome.dropped_entries, 2);
        assert!(!outcome.is_corrupt(), "跨開機是正常情況，不算損壞");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_json_is_reported_not_fatal() {
        let dir = scratch("corrupt");
        let path = dir.join("frozen.state");
        std::fs::write(&path, b"{ this is not json").expect("寫入");
        let store = StateStore::new(&path);
        let outcome = store.load("boot-a", 0, 1).expect("內容損壞不是 IO 錯誤");
        assert!(outcome.is_corrupt());
        assert!(outcome.is_empty());

        // 版本不符也算損壞。
        std::fs::write(&path, br#"{"schema_version":1,"boot_id":"x","entries":[]}"#).expect("寫入");
        let outcome = store.load("boot-a", 0, 1).expect("讀取");
        assert!(outcome.is_corrupt());
        assert!(outcome
            .corrupt
            .unwrap_or_default()
            .contains("schema_version"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_entries_are_dropped() {
        let file = state_with(
            vec![
                entry("com.example.good", 10234, &[(12001, 1)]),
                entry("bad name", 10235, &[(12002, 1)]), // 套件名非法
                entry("com.example.system", 1000, &[(1, 1)]), // 系統 uid
                entry("com.example.nopids", 10236, &[]), // 沒有進程
                entry("com.example.good", 10237, &[(12003, 1)]), // 重複套件
            ],
            "boot-a",
        );
        let bytes = serde_json::to_vec(&file).expect("序列化");
        let outcome = parse_state(&bytes, "boot-a", 0, 1);
        assert_eq!(outcome.state.entries.len(), 1);
        assert_eq!(outcome.state.entries[0].package, "com.example.good");
        assert_eq!(outcome.dropped_entries, 4);
        assert!(!outcome.is_corrupt());
    }

    #[test]
    fn invalid_procs_are_pruned_but_entry_survives() {
        let mut e = entry("com.example.app", 10234, &[(12001, 1), (0, 5), (12002, 0)]);
        e.procs.retain(is_valid_proc);
        assert_eq!(e.procs.len(), 1);
        assert_eq!(e.procs[0].pid, 12001);
        assert!(is_valid_proc(&FrozenProc {
            pid: 3,
            starttime_ticks: 1,
            binder_frozen: false,
            cgroup_frozen: false,
            sigstop: false,
        }));
        assert!(!is_valid_proc(&FrozenProc {
            pid: 2,
            starttime_ticks: 1,
            binder_frozen: false,
            cgroup_frozen: false,
            sigstop: false,
        }));
    }

    #[test]
    fn bad_fingerprint_is_cleared_not_fatal() {
        let mut e = entry("com.example.app", 10234, &[(12001, 1)]);
        e.fingerprint = "zzzz".to_string();
        let cleaned = sanitize_entry(e).expect("entry 保留");
        assert!(cleaned.fingerprint.is_empty());
    }

    #[test]
    fn oversized_file_is_treated_as_corrupt() {
        let dir = scratch("oversize");
        let path = dir.join("frozen.state");
        std::fs::write(&path, vec![b'x'; (MAX_BYTES + 16) as usize]).expect("寫入");
        let store = StateStore::new(&path);
        let outcome = store.load("boot-a", 0, 1).expect("不應回 Err");
        assert!(outcome.is_corrupt());
        assert!(outcome.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn boot_guard_counts_and_clears() {
        let dir = scratch("bootguard");
        let path = dir.join("boot_guard");
        let guard = BootGuard::load(&path);
        assert_eq!(guard.count(), 0);
        assert!(!guard.tripped(3));

        std::fs::write(&path, "2|1700000000000|2.0.0\n").expect("寫入");
        let mut guard = BootGuard::load(&path);
        assert_eq!(guard.count(), 2);
        assert!(!guard.tripped(3));
        std::fs::write(&path, "3|1700000000000|2.0.0\n").expect("寫入");
        assert!(BootGuard::load(&path).tripped(3), "達到門檻要觸發");

        guard.clear().expect("清零");
        assert_eq!(guard.count(), 0);
        let text = std::fs::read_to_string(&path).expect("讀回");
        assert!(text.starts_with("0|"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_mode_marker_roundtrip() {
        let dir = scratch("safemode");
        let marker = SafeModeMarker::new(dir.join("safe_mode"));
        assert!(marker.read().is_none());
        marker.write(SafeModeReason::Watchdog).expect("寫入");
        assert_eq!(marker.read(), Some(SafeModeReason::Watchdog));
        marker.clear().expect("清除");
        assert!(marker.read().is_none());
        // 重複清除不報錯。
        marker.clear().expect("重複清除");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_mode_reason_strings() {
        for reason in [
            SafeModeReason::BootGuard,
            SafeModeReason::ConfigInvalid,
            SafeModeReason::EngineUnavailable,
            SafeModeReason::Watchdog,
        ] {
            assert_eq!(SafeModeReason::parse(reason.as_str()), Some(reason));
        }
        assert_eq!(SafeModeReason::parse("nope"), None);
    }

    #[test]
    fn save_is_atomic_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("atomic");
        let store = StateStore::new(dir.join("frozen.state"));
        store
            .save(&state_with(
                vec![entry("com.example.app", 10234, &[(12001, 1)])],
                "b",
            ))
            .expect("寫入");
        let mode = std::fs::metadata(store.path())
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .expect("readdir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
