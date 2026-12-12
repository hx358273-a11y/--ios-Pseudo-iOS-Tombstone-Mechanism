//! Guardian（守護的守護）：daemon 以任何方式死亡時，把凍結中的進程解開。
//!
//! 契約對照：五-2、D7、D27、I4。
//!
//! 運作方式：
//! ```text
//! daemon ──fork──▶ guardian（同一 binary 的 --guardian 模式）
//!    │                  │
//!    │  ── pipe ────────┘   guardian 阻塞讀這個管道
//!    │
//!    └─ 被 SIGKILL（無法攔截）→ 管道寫端被核心關閉 → guardian 讀到 EOF
//! ```
//!
//! 三個關鍵決定：
//! 1. **父端永不寫入管道**：管道只用於 EOF 偵測（D27）。
//! 2. **guardian 只信 `frozen.state`**：不接收父進程的任何記憶體內容。
//! 3. **逐 pid 驗證 `starttime`**：pid 可能被重用；starttime 不符就略過（不碰別人）。
//!
//! 測試只覆蓋 [`rescue`]（純邏輯 + 注入 I/O）；`fork`／管道是 OS 機制，
//! 在實機才驗證得到。

use std::os::unix::io::RawFd;

use crate::error::{ErrorCode, Result};
use crate::freezer::binder::Binder;
use crate::freezer::cgroup_v2::CgroupV2;
use crate::model::FrozenStateFile;
use crate::scan::{parse_stat, ProcFs};

/// 單次救援的結果（寫入 guardian 的日誌，也方便測試斷言）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RescueReport {
    /// 嘗試處理的 App 數。
    pub entries: usize,
    /// 成功解凍的 pid。
    pub thawed: Vec<i32>,
    /// 因進程已消失或 starttime 不符而略過的 pid。
    pub skipped: Vec<i32>,
    /// 送出 `SIGCONT` 的 pid（SIGSTOP 模式）。
    pub continued: Vec<i32>,
    /// 失敗的 `(pid, 原因)`。
    pub failed: Vec<(i32, String)>,
}

impl RescueReport {
    /// 是否完全沒有需要處理的項目。
    pub fn is_empty(&self) -> bool {
        self.thawed.is_empty() && self.continued.is_empty() && self.failed.is_empty()
    }

    /// 一行摘要（寫入 logcat／stderr）。
    pub fn summary(&self) -> String {
        format!(
            "guardian rescue: entries={} thawed={} continued={} skipped={} failed={}",
            self.entries,
            self.thawed.len(),
            self.continued.len(),
            self.skipped.len(),
            self.failed.len()
        )
    }
}

/// 解凍一個 App 的所有進程（guardian 版本：寧可多做，不可漏做）。
///
/// 對每個 pid：
/// 1. 讀 `/proc/<pid>/stat` 驗證 starttime；不符／不存在 → 略過（pid 重用）。
/// 2. `sigstop` 的 pid 送 `SIGCONT`。
/// 3. 有 binder 就先 `BINDER_FREEZE(enable=0)`（best-effort）。
/// 4. 寫 `cgroup.freeze=0`（真正的解凍），再以短等待驗證。
pub fn rescue(
    state: &FrozenStateFile,
    cgroup: &CgroupV2,
    binder: Option<&Binder>,
    procfs: &dyn ProcFs,
) -> RescueReport {
    let mut report = RescueReport {
        entries: state.entries.len(),
        ..RescueReport::default()
    };

    for entry in &state.entries {
        for proc in &entry.procs {
            // 1. 驗證是「同一個進程實例」。
            let stat_path = std::path::Path::new("/proc")
                .join(proc.pid.to_string())
                .join("stat");
            let starttime = match procfs.read_string(&stat_path, 8 * 1024) {
                Ok(text) => parse_stat(&text).map(|info| info.starttime_ticks),
                Err(_) => None,
            };
            match starttime {
                Some(actual) if actual == proc.starttime_ticks => {}
                _ => {
                    report.skipped.push(proc.pid);
                    continue;
                }
            }

            // 2. SIGSTOP 模式要送 SIGCONT（binder/cgroup 都幫不上）。
            if proc.sigstop {
                // SAFETY: kill 只影響指定 pid；pid 已驗證 starttime。
                if unsafe { libc::kill(proc.pid, libc::SIGCONT) } == 0 {
                    report.continued.push(proc.pid);
                }
            }

            // 3. binder unfreeze（best-effort；失敗不中斷）。
            if let Some(binder) = binder {
                if proc.binder_frozen {
                    match binder.freeze(proc.pid, false, 0) {
                        Ok(()) => {}
                        Err(err) if err.code == ErrorCode::EBinderNoProc => {}
                        Err(err) => report
                            .failed
                            .push((proc.pid, format!("binder: {}", err.message))),
                    }
                }
            }

            // 4. cgroup thaw + 短驗證。
            match cgroup.set_frozen(entry.uid, proc.pid, false) {
                Ok(()) => {
                    let thawed = cgroup
                        .wait_frozen(entry.uid, proc.pid, false, 300)
                        .unwrap_or(false)
                        || cgroup
                            .is_frozen(entry.uid, proc.pid)
                            .ok()
                            .flatten()
                            .is_none();
                    if thawed {
                        report.thawed.push(proc.pid);
                    } else {
                        report
                            .failed
                            .push((proc.pid, "cgroup: 仍是 frozen".to_string()));
                    }
                }
                Err(err) if err.code == ErrorCode::ECgroupNotFound => {
                    report.skipped.push(proc.pid);
                }
                Err(err) => report
                    .failed
                    .push((proc.pid, format!("cgroup: {}", err.message))),
            }
        }
    }
    report
}

/// 父端持有的 guardian 控制代。
///
/// drop（或 daemon 正常結束）時關閉寫端 → guardian 讀到 EOF。
/// **正常關閉順序**：daemon 自己 `unfreeze_all` 之後再 drop，guardian 看到的
/// 是空狀態，因此不會重複動作。
pub struct GuardianHandle {
    write_fd: RawFd,
}

impl GuardianHandle {
    /// 主動關閉（會觸發 guardian 救援）。
    pub fn close(&mut self) {
        if self.write_fd >= 0 {
            // SAFETY: fd 由本物件持有。
            unsafe {
                libc::close(self.write_fd);
            }
            self.write_fd = -1;
        }
    }

    /// 是否仍開著。
    pub fn is_open(&self) -> bool {
        self.write_fd >= 0
    }

    /// 原始 fd（診斷用）。
    pub fn raw_fd(&self) -> RawFd {
        self.write_fd
    }
}

impl Drop for GuardianHandle {
    fn drop(&mut self) {
        self.close();
    }
}

/// fork 出 guardian；父端拿回 [`GuardianHandle`]（只保留寫端）。
///
/// **必須在建立任何執行緒之前呼叫**（fork 多執行緒進程只會複製呼叫執行緒）。
pub fn spawn() -> Result<GuardianHandle> {
    let mut fds = [0i32; 2];
    // SAFETY: pipe 寫入兩個 fd；失敗回非 0。
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(crate::error::AppError::from_errno(
            ErrorCode::EIo,
            std::io::Error::last_os_error().raw_os_error().unwrap_or(-1),
            "pipe(guardian)",
        ));
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);

    // SAFETY: fork 在單執行緒階段呼叫（契約 D7）；失敗回 -1。
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        // SAFETY: 這兩個 fd 是我們剛建立的。
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        return Err(crate::error::AppError::from_errno(
            ErrorCode::EIo,
            std::io::Error::last_os_error().raw_os_error().unwrap_or(-1),
            "fork(guardian)",
        ));
    }
    if pid == 0 {
        // === 子進程：關掉寫端、調整 OOM 分數，進入阻塞讀。 ===
        // SAFETY: 子進程只保留 read_fd。
        unsafe {
            libc::close(write_fd);
        }
        let _ = crate::util::fs::atomic_write_str(
            std::path::Path::new("/proc/self/oom_score_adj"),
            "-1000",
        );
        // `run` 的型別是 `!`（永遠不返回），因此不需要後續處理。
        run(read_fd);
    }

    // === 父進程 ===
    // SAFETY: 父進程關掉讀端，只保留寫端。
    unsafe {
        libc::close(read_fd);
    }
    Ok(GuardianHandle { write_fd })
}

/// guardian 主體：阻塞讀直到 EOF，然後救援一次。
///
/// 回傳型別是 `!`（永遠不返回）。
pub fn run(pipe_fd: RawFd) -> ! {
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: buf 是可寫緩衝；n<=0 代表 EOF 或錯誤。
        let n = unsafe { libc::read(pipe_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n > 0 {
            // 父端「承諾」不寫資料；若真的寫了，忽略（只看 EOF）。
            continue;
        }
        break;
    }
    let _ = rescue_with_real_io();
    // SAFETY: 立即結束，不跑父進程的 destructor。
    unsafe { libc::_exit(0) };
}

/// 用真實 I/O 做一次救援（guardian 的生產路徑）。
///
/// 失敗一律吞掉（守護進程最後一步不能 panic，也不能卡住）。
pub fn rescue_with_real_io() -> RescueReport {
    let store = crate::state::StateStore::android();
    let boot_id = crate::util::fs::read_boot_id().unwrap_or_default();
    let outcome = match store.load(&boot_id, crate::util::now_ms(), std::process::id()) {
        Ok(outcome) => outcome,
        // 讀不到就沒東西可救（不猜）。
        Err(_) => return RescueReport::default(),
    };
    if outcome.state.entries.is_empty() {
        return RescueReport::default();
    }
    let cgroup = CgroupV2::android();
    let binder = Binder::open_default().ok();
    let procfs = crate::scan::RealProcFs;
    rescue(&outcome.state, &cgroup, binder.as_ref(), &procfs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freezer::binder::{FakeBinder, FREEZE_PRIMARY, INFO_PRIMARY};
    use crate::freezer::cgroup_v2::FakeCgroupIo;
    use crate::model::{EngineKind, FrozenEntry, FrozenProc};
    use crate::scan::tests::FakeProcFs;

    const UID: u32 = 10234;

    fn stat_text(starttime: u64) -> String {
        // `)` 之後：state、ppid，接著 17 個欄位，第 20 個（索引 19）才是 starttime。
        let mut fields = vec!["S".to_string(), "1".to_string()];
        for _ in 0..17 {
            fields.push("0".to_string());
        }
        fields.push(starttime.to_string());
        format!("12345 (com.example.app) {}", fields.join(" "))
    }

    fn frozen_state(procs: &[(i32, u64, bool)]) -> FrozenStateFile {
        FrozenStateFile {
            schema_version: 2,
            boot_id: "boot".into(),
            written_ts_ms: 0,
            daemon_pid: 1,
            entries: vec![FrozenEntry {
                package: "com.example.app".into(),
                uid: UID,
                engine: EngineKind::CgroupV2Binder,
                frozen_ts_ms: 0,
                fingerprint: String::new(),
                procs: procs
                    .iter()
                    .map(|(pid, start, sigstop)| FrozenProc {
                        pid: *pid,
                        starttime_ticks: *start,
                        binder_frozen: true,
                        cgroup_frozen: true,
                        sigstop: *sigstop,
                    })
                    .collect(),
                rss_kb: 0,
                cpu_ms_before: 0,
            }],
        }
    }

    #[test]
    fn thaws_matching_processes() {
        let fake = FakeCgroupIo::new()
            .with_pid_dir(UID, 12001)
            .with_pid_dir(UID, 12002);
        let cgroup = CgroupV2::new("/sys/fs/cgroup", Box::new(fake));
        cgroup.set_frozen(UID, 12001, true).expect("freeze");
        cgroup.set_frozen(UID, 12002, true).expect("freeze");

        let procfs = FakeProcFs::new()
            .file("/proc/12001/stat", &stat_text(100))
            .file("/proc/12002/stat", &stat_text(200));
        let fake_binder = FakeBinder::new();
        let binder = Binder::new(
            Box::new(fake_binder.clone()),
            FREEZE_PRIMARY,
            INFO_PRIMARY,
            "/dev/binder",
        );

        let state = frozen_state(&[(12001, 100, false), (12002, 200, false)]);
        let report = rescue(&state, &cgroup, Some(&binder), &procfs);

        assert_eq!(report.entries, 1);
        assert_eq!(report.thawed, vec![12001, 12002]);
        assert!(report.failed.is_empty());
        assert!(report.skipped.is_empty());
        assert_eq!(cgroup.is_frozen(UID, 12001).expect("read"), Some(false));
        assert_eq!(fake_binder.pids_with_enable(false).len(), 2);
        assert!(report.summary().contains("thawed=2"));
    }

    #[test]
    fn skips_reused_and_vanished_pids() {
        let fake = FakeCgroupIo::new()
            .with_pid_dir(UID, 12001)
            .with_pid_dir(UID, 12002);
        let cgroup = CgroupV2::new("/sys/fs/cgroup", Box::new(fake));
        cgroup.set_frozen(UID, 12001, true).expect("freeze");
        cgroup.set_frozen(UID, 12002, true).expect("freeze");

        // 12001 的 starttime 與記錄不符（pid 重用）；12002 完全不存在。
        let procfs = FakeProcFs::new().file("/proc/12001/stat", &stat_text(999));
        let state = frozen_state(&[(12001, 100, false), (12002, 200, false)]);
        let report = rescue(&state, &cgroup, None, &procfs);

        assert_eq!(report.skipped, vec![12001, 12002]);
        assert!(report.thawed.is_empty());
        // 別人的進程沒有被動到。
        assert_eq!(cgroup.is_frozen(UID, 12001).expect("read"), Some(true));
    }

    #[test]
    fn sigstop_entries_receive_sigcont() {
        // 用本進程的 pid（一定存在）；SIGCONT 對自己無害。
        let pid = std::process::id() as i32;
        let cgroup = CgroupV2::new(
            "/sys/fs/cgroup",
            Box::new(FakeCgroupIo::new().with_pid_dir(UID, pid)),
        );
        let procfs = FakeProcFs::new().file(&format!("/proc/{pid}/stat"), &stat_text(100));
        let state = frozen_state(&[(pid, 100, true)]);
        let report = rescue(&state, &cgroup, None, &procfs);
        assert_eq!(report.continued, vec![pid]);
    }

    #[test]
    fn missing_pid_dir_is_skipped_not_failed() {
        // 目錄不存在但進程還在（cgroup 重建）→ 略過，不列失敗。
        let cgroup = CgroupV2::new("/sys/fs/cgroup", Box::new(FakeCgroupIo::new()));
        let procfs = FakeProcFs::new().file("/proc/12001/stat", &stat_text(100));
        let state = frozen_state(&[(12001, 100, false)]);
        let report = rescue(&state, &cgroup, None, &procfs);
        assert_eq!(report.skipped, vec![12001]);
        assert!(report.failed.is_empty());
    }

    #[test]
    fn continues_after_cgroup_failure() {
        let fake = FakeCgroupIo::new()
            .with_pid_dir(UID, 12001)
            .with_pid_dir(UID, 12002);
        let cgroup = CgroupV2::new("/sys/fs/cgroup", Box::new(fake));
        cgroup.set_frozen(UID, 12001, true).expect("freeze");
        cgroup.set_frozen(UID, 12002, true).expect("freeze");
        cgroup.deny_freeze_write(UID, 12001);
        cgroup.set_stuck_frozen(true);

        let procfs = FakeProcFs::new()
            .file("/proc/12001/stat", &stat_text(100))
            .file("/proc/12002/stat", &stat_text(200));
        let state = frozen_state(&[(12001, 100, false), (12002, 200, false)]);
        let report = rescue(&state, &cgroup, None, &procfs);
        assert_eq!(report.failed.len(), 2, "兩個都失敗但都要被記錄");
        assert!(report.thawed.is_empty());
    }

    #[test]
    fn report_helpers() {
        let empty = RescueReport::default();
        assert!(empty.is_empty());
        let mut report = RescueReport::default();
        report.thawed.push(1);
        assert!(!report.is_empty());
        assert!(report.summary().contains("thawed=1"));
    }

    #[test]
    fn handle_closes_fd_once() {
        let mut handle = GuardianHandle { write_fd: -1 };
        handle.close();
        assert!(!handle.is_open());
        // 重複 close 不可 panic（fd 已標記 -1）。
        handle.close();
        assert_eq!(handle.raw_fd(), -1);
    }
}
