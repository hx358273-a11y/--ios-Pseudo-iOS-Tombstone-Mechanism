//! Binder 凍結介面（`BINDER_FREEZE` / `BINDER_GET_FROZEN_INFO`）。
//!
//! 依據 `include/uapi/linux/android/binder.h`（android12-5.10 / android13-5.15 /
//! android14-6.1 / mainline 四處一致）：
//!
//! ```c
//! struct binder_freeze_info { __u32 pid; __u32 enable; __u32 timeout_ms; };   // 12 bytes
//! struct binder_frozen_status_info { __u32 pid; __u32 sync_recv; __u32 async_recv; };
//! #define BINDER_FREEZE          _IOW('b', 14, struct binder_freeze_info)    // 0x400c620e
//! #define BINDER_GET_FROZEN_INFO _IOWR('b', 15, struct binder_frozen_status_info) // 0xc00c620f
//! ```
//!
//! 三個實作重點（契約 §9.4、D21、D22、D23）：
//! 1. `_IOC_SIZE` 參與 cmd 數值，所以 struct 大小必須是 12；用 4 會落到
//!    驅動的 `default: EINVAL`。
//! 2. `EAGAIN` = 有未完成同步交易（不是「不支援」）；`EINVAL` = 找不到該 pid 的
//!    binder_proc（正常情況：純 native 進程）。
//! 3. 個別 OEM 內核可能保留 `__u32`（size=4）的舊常數，因此提供 legacy 變體，
//!    由 `probe` 自檢決定要用哪一組。
//!
//! 測試：以 [`FakeBinder`] 注入 errno，驗證**每一個**錯誤碼的映射與呼叫參數，
//! 不需要真的 root 或 `/dev/binder`。

use std::ffi::CString;
use std::os::unix::io::RawFd;
use std::path::Path;

use crate::error::{AppError, ErrorCode, Result};
use crate::model::FrozenInfo;

/// `BINDER_FREEZE`（size = 12）。
pub const FREEZE_PRIMARY: u32 = 0x400c_620e;
/// `BINDER_FREEZE` 的舊變體（size = 4，個別 OEM）。
pub const FREEZE_LEGACY: u32 = 0x4004_620e;
/// `BINDER_GET_FROZEN_INFO`（size = 12）。
pub const INFO_PRIMARY: u32 = 0xc00c_620f;
/// `BINDER_GET_FROZEN_INFO` 的舊變體（size = 4）。
pub const INFO_LEGACY: u32 = 0xc004_620f;

/// 預設候選裝置節點。
pub const DEVICE_CANDIDATES: [&str; 2] = ["/dev/binder", "/dev/binderfs/binder"];

/// `struct binder_freeze_info`。
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct FreezeInfo {
    pub pid: u32,
    pub enable: u32,
    pub timeout_ms: u32,
}

/// `struct binder_frozen_status_info`。
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct FrozenStatus {
    pub pid: u32,
    pub sync_recv: u32,
    pub async_recv: u32,
}

/// 底層 ioctl 抽象（測試注入點）。
pub trait BinderBackend: Send + Sync {
    /// 對 `pid` 發 `BINDER_FREEZE`。
    fn freeze(&self, cmd: u32, info: &FreezeInfo) -> std::io::Result<()>;
    /// 對 `pid` 發 `BINDER_GET_FROZEN_INFO`。
    fn frozen_status(&self, cmd: u32, pid: i32) -> std::io::Result<FrozenStatus>;
}

/// 真實的 `/dev/binder`（常駐 fd，只發 ioctl，不 mmap）。
#[derive(Debug)]
pub struct RealBinder {
    fd: RawFd,
}

impl RealBinder {
    /// 開啟裝置節點。
    pub fn open(path: &Path) -> Result<RealBinder> {
        let c_path = CString::new(path.to_string_lossy().as_bytes().to_vec()).map_err(|_| {
            AppError::new(ErrorCode::EBinderOpen, "裝置路徑含 NUL 字元")
                .with_detail("path", serde_json::json!(path.to_string_lossy()))
        })?;
        // SAFETY: open 只回傳 fd 或 -1；旗標為合法常數。
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            let errno = last_errno();
            return Err(
                AppError::from_errno(ErrorCode::EBinderOpen, errno, "open(binder)")
                    .with_detail("path", serde_json::json!(path.to_string_lossy())),
            );
        }
        Ok(RealBinder { fd })
    }

    /// 目前使用的 fd。
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd
    }
}

impl Drop for RealBinder {
    fn drop(&mut self) {
        if self.fd >= 0 {
            // SAFETY: fd 由本物件持有。
            unsafe {
                libc::close(self.fd);
            }
        }
    }
}

impl BinderBackend for RealBinder {
    fn freeze(&self, cmd: u32, info: &FreezeInfo) -> std::io::Result<()> {
        let mut data = *info;
        // SAFETY: cmd 是合法的 ioctl 編號；指標指向 12 bytes 的 repr(C) 結構，
        // 生命週期涵蓋整個呼叫。
        let rc = unsafe {
            // 注意：ioctl 的 request 參數型別在 glibc 是 `c_ulong`、在 musl 是 `c_int`，
            // 因此用 `as _` 讓編譯器依平台推斷（硬寫 c_ulong 會在 musl 編譯失敗）。
            libc::ioctl(
                self.fd,
                cmd as _,
                &mut data as *mut FreezeInfo as *mut libc::c_void,
            )
        };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn frozen_status(&self, cmd: u32, pid: i32) -> std::io::Result<FrozenStatus> {
        let mut data = FrozenStatus {
            pid: pid as u32,
            ..FrozenStatus::default()
        };
        // SAFETY: 同上；`BINDER_GET_FROZEN_INFO` 會寫回 sync_recv/async_recv。
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                cmd as _,
                &mut data as *mut FrozenStatus as *mut libc::c_void,
            )
        };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(data)
    }
}

/// 高階 Binder 介面：把 ioctl 錯誤碼映射成契約錯誤碼。
pub struct Binder {
    backend: Box<dyn BinderBackend>,
    freeze_cmd: u32,
    info_cmd: u32,
    device: String,
}

impl Binder {
    /// 由 backend 建立（測試或 probe 自檢後指定常數）。
    pub fn new(
        backend: Box<dyn BinderBackend>,
        freeze_cmd: u32,
        info_cmd: u32,
        device: impl Into<String>,
    ) -> Self {
        Binder {
            backend,
            freeze_cmd,
            info_cmd,
            device: device.into(),
        }
    }

    /// 依序嘗試候選裝置節點（預設常數）。
    pub fn open_default() -> Result<Binder> {
        let mut last: Option<AppError> = None;
        for device in DEVICE_CANDIDATES {
            match RealBinder::open(Path::new(device)) {
                Ok(real) => {
                    return Ok(Binder::new(
                        Box::new(real),
                        FREEZE_PRIMARY,
                        INFO_PRIMARY,
                        device,
                    ));
                }
                Err(err) => last = Some(err),
            }
        }
        Err(last.unwrap_or_else(|| AppError::new(ErrorCode::EBinderOpen, "找不到 binder 裝置")))
    }

    /// 目前使用的裝置與常數（寫入 `probe`）。
    pub fn device(&self) -> &str {
        &self.device
    }

    pub fn freeze_cmd(&self) -> u32 {
        self.freeze_cmd
    }

    pub fn info_cmd(&self) -> u32 {
        self.info_cmd
    }

    /// 切換常數（probe 自檢用）。
    pub fn set_commands(&mut self, freeze_cmd: u32, info_cmd: u32) {
        self.freeze_cmd = freeze_cmd;
        self.info_cmd = info_cmd;
    }

    /// 凍結／解凍單一 pid。
    ///
    /// 回傳的錯誤碼語意（呼叫端據此決定重試或跳過）：
    /// - [`ErrorCode::EBinderPendingTxn`]：有未完成同步交易 → 回滾並退避。
    /// - [`ErrorCode::EBinderNoProc`]：該 pid 沒有 binder_proc（純 native 進程）。
    /// - [`ErrorCode::EEngineUnavailable`]：`ENOTTY`／`ENOSYS`，代表此核心不支援。
    pub fn freeze(&self, pid: i32, enable: bool, timeout_ms: u32) -> Result<()> {
        if pid <= 0 {
            return Err(AppError::new(ErrorCode::EUsage, "pid 必須為正數")
                .with_detail("pid", serde_json::json!(pid)));
        }
        let info = FreezeInfo {
            pid: pid as u32,
            enable: u32::from(enable),
            timeout_ms,
        };
        self.backend
            .freeze(self.freeze_cmd, &info)
            .map_err(|err| map_ioctl_error(&err, pid, if enable { "freeze" } else { "unfreeze" }))
    }

    /// 讀取凍結統計（`sync_recv`／`async_recv`）。
    pub fn frozen_info(&self, pid: i32) -> Result<FrozenInfo> {
        if pid <= 0 {
            return Err(AppError::new(ErrorCode::EUsage, "pid 必須為正數")
                .with_detail("pid", serde_json::json!(pid)));
        }
        let status = self
            .backend
            .frozen_status(self.info_cmd, pid)
            .map_err(|err| map_ioctl_error(&err, pid, "get_frozen_info"))?;
        Ok(FrozenInfo {
            pid,
            sync_recv: status.sync_recv,
            async_recv: status.async_recv,
        })
    }
}

/// ioctl 錯誤 → 契約錯誤碼。
pub fn map_ioctl_error(err: &std::io::Error, pid: i32, stage: &str) -> AppError {
    let errno = err.raw_os_error().unwrap_or(-1);
    let code = match errno {
        // EAGAIN：有未完成的同步交易（binder.c: binder_ioctl_freeze）。
        libc::EAGAIN => ErrorCode::EBinderPendingTxn,
        // EINVAL：找不到 binder_proc（pid 不存在或無 binder 上下文）。
        libc::EINVAL => ErrorCode::EBinderNoProc,
        // ENOTTY／ENOSYS：不支援此 ioctl。
        libc::ENOTTY | libc::ENOSYS => ErrorCode::EEngineUnavailable,
        _ => ErrorCode::EBinderIoctl,
    };
    AppError::new(
        code,
        format!("binder {stage} 失敗（pid {pid}，errno {errno}）"),
    )
    .with_detail("pid", serde_json::json!(pid))
    .with_detail("errno", serde_json::json!(errno))
    .with_detail("stage", serde_json::json!(stage))
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(-1)
}

/// 測試用 backend：`Arc` 共用，測試可保留 handle 檢查呼叫記錄。
#[derive(Clone, Default)]
pub struct FakeBinder {
    inner: std::sync::Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    calls: std::sync::Mutex<Vec<(u32, i32, bool, u32)>>,
    failures: std::sync::Mutex<std::collections::HashMap<i32, i32>>,
    statuses: std::sync::Mutex<std::collections::HashMap<i32, (u32, u32)>>,
}

impl FakeBinder {
    pub fn new() -> Self {
        FakeBinder::default()
    }

    /// 讓某個 pid 的呼叫回傳指定 errno（0 = 成功）。
    pub fn fail_pid(&self, pid: i32, errno: i32) {
        if let Ok(mut map) = self.inner.failures.lock() {
            map.insert(pid, errno);
        }
    }

    /// 指定某個 pid 的凍結統計。
    pub fn set_status(&self, pid: i32, sync_recv: u32, async_recv: u32) {
        if let Ok(mut map) = self.inner.statuses.lock() {
            map.insert(pid, (sync_recv, async_recv));
        }
    }

    /// `(cmd, pid, enable, timeout_ms)` 呼叫記錄。
    pub fn calls(&self) -> Vec<(u32, i32, bool, u32)> {
        self.inner
            .calls
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    /// 只取「凍結」或「解凍」的 pid 清單。
    pub fn pids_with_enable(&self, enable: bool) -> Vec<i32> {
        self.calls()
            .into_iter()
            .filter(|(_, _, e, _)| *e == enable)
            .map(|(_, pid, _, _)| pid)
            .collect()
    }
}

impl BinderBackend for FakeBinder {
    fn freeze(&self, cmd: u32, info: &FreezeInfo) -> std::io::Result<()> {
        if let Ok(mut calls) = self.inner.calls.lock() {
            calls.push((cmd, info.pid as i32, info.enable == 1, info.timeout_ms));
        }
        let pid = info.pid as i32;
        let errno = self
            .inner
            .failures
            .lock()
            .ok()
            .and_then(|map| map.get(&pid).copied())
            .unwrap_or(0);
        if errno != 0 {
            return Err(std::io::Error::from_raw_os_error(errno));
        }
        Ok(())
    }

    fn frozen_status(&self, _cmd: u32, pid: i32) -> std::io::Result<FrozenStatus> {
        let errno = self
            .inner
            .failures
            .lock()
            .ok()
            .and_then(|map| map.get(&pid).copied())
            .unwrap_or(0);
        if errno != 0 {
            return Err(std::io::Error::from_raw_os_error(errno));
        }
        let (sync_recv, async_recv) = self
            .inner
            .statuses
            .lock()
            .ok()
            .and_then(|map| map.get(&pid).copied())
            .unwrap_or((0, 0));
        Ok(FrozenStatus {
            pid: pid as u32,
            sync_recv,
            async_recv,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binder_with(fake: &FakeBinder) -> Binder {
        Binder::new(
            Box::new(fake.clone()),
            FREEZE_PRIMARY,
            INFO_PRIMARY,
            "/dev/binder",
        )
    }

    #[test]
    fn structs_have_expected_size_and_constants() {
        assert_eq!(
            std::mem::size_of::<FreezeInfo>(),
            12,
            "binder_freeze_info 必須 12 bytes"
        );
        assert_eq!(std::mem::size_of::<FrozenStatus>(), 12);
        // _IOC(dir,'b',14,12) = dir<<30 | 12<<16 | 0x62<<8 | 14
        assert_eq!(FREEZE_PRIMARY, (1u32 << 30) | (12 << 16) | (0x62 << 8) | 14);
        assert_eq!(INFO_PRIMARY, (3u32 << 30) | (12 << 16) | (0x62 << 8) | 15);
        assert_eq!(FREEZE_LEGACY, (1u32 << 30) | (4 << 16) | (0x62 << 8) | 14);
        assert_eq!(INFO_LEGACY, (3u32 << 30) | (4 << 16) | (0x62 << 8) | 15);
    }

    #[test]
    fn freeze_encodes_parameters() {
        let fake = FakeBinder::new();
        let binder = binder_with(&fake);
        binder.freeze(12001, true, 200).expect("freeze");
        binder.freeze(12001, false, 0).expect("unfreeze");
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], (FREEZE_PRIMARY, 12001, true, 200));
        assert_eq!(calls[1], (FREEZE_PRIMARY, 12001, false, 0));
        assert_eq!(fake.pids_with_enable(true), vec![12001]);
    }

    #[test]
    fn errno_mapping_matches_contract() {
        let fake = FakeBinder::new();
        fake.fail_pid(1, libc::EAGAIN);
        fake.fail_pid(2, libc::EINVAL);
        fake.fail_pid(3, libc::ENOTTY);
        fake.fail_pid(4, libc::EACCES);
        fake.fail_pid(5, libc::ENOSYS);
        let binder = binder_with(&fake);

        assert_eq!(
            binder.freeze(1, true, 200).expect_err("eagain").code,
            ErrorCode::EBinderPendingTxn
        );
        assert_eq!(
            binder.freeze(2, true, 200).expect_err("einval").code,
            ErrorCode::EBinderNoProc
        );
        assert_eq!(
            binder.freeze(3, true, 200).expect_err("enotty").code,
            ErrorCode::EEngineUnavailable
        );
        assert_eq!(
            binder.freeze(5, true, 200).expect_err("enosys").code,
            ErrorCode::EEngineUnavailable
        );
        let err = binder.freeze(4, true, 200).expect_err("eacces");
        assert_eq!(err.code, ErrorCode::EBinderIoctl);
        assert_eq!(err.detail["errno"], serde_json::json!(13));
        assert_eq!(err.detail["pid"], serde_json::json!(4));
    }

    #[test]
    fn frozen_info_reads_status() {
        let fake = FakeBinder::new();
        fake.set_status(12001, 1, 3);
        let binder = binder_with(&fake);
        let info = binder.frozen_info(12001).expect("info");
        assert_eq!(info.pid, 12001);
        assert_eq!(info.sync_recv, 1);
        assert_eq!(info.async_recv, 3);
        assert!(info.has_sync());
        assert!(info.has_async());
    }

    #[test]
    fn frozen_info_einval_is_no_proc() {
        let fake = FakeBinder::new();
        fake.fail_pid(9, libc::EINVAL);
        let binder = binder_with(&fake);
        assert_eq!(
            binder.frozen_info(9).expect_err("einval").code,
            ErrorCode::EBinderNoProc
        );
    }

    #[test]
    fn invalid_pid_is_usage_error() {
        let binder = binder_with(&FakeBinder::new());
        assert_eq!(
            binder.freeze(0, true, 200).expect_err("pid 0").code,
            ErrorCode::EUsage
        );
        assert_eq!(
            binder.freeze(-5, true, 200).expect_err("負數").code,
            ErrorCode::EUsage
        );
        assert_eq!(
            binder.frozen_info(0).expect_err("pid 0").code,
            ErrorCode::EUsage
        );
    }

    #[test]
    fn commands_can_be_switched_for_probe() {
        let fake = FakeBinder::new();
        let mut binder = binder_with(&fake);
        binder.set_commands(FREEZE_LEGACY, INFO_LEGACY);
        assert_eq!(binder.freeze_cmd(), FREEZE_LEGACY);
        assert_eq!(binder.info_cmd(), INFO_LEGACY);
        binder.freeze(1, true, 0).expect("freeze");
        assert_eq!(fake.calls()[0].0, FREEZE_LEGACY);
    }

    #[test]
    fn open_missing_device_reports_error() {
        let err = RealBinder::open(Path::new("/nonexistent/binder")).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EBinderOpen);
        assert_eq!(err.detail["errno"], serde_json::json!(2));
    }
}
