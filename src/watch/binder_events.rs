//! T2：Binder 交易旗標（契約 §4.5 T2）。
//!
//! `BINDER_GET_FROZEN_INFO` 回傳兩個旗標：
//! - `sync_recv`：凍結後**有人对我们做了同步呼叫**（bit0），或凍結期間有新 pending
//!   同步交易（bit1）。這代表「有東西在等這個 App 回應」——必須**立刻解凍**，
//!   否則呼叫方（可能就是 system_server）會卡住。
//! - `async_recv`：凍結後收到非同步交易（廣播、通知、oneway 呼叫）。可以「暫時喚醒
//!   N 秒再凍結」（契約 §4.5）。
//!
//! 判讀細節（契約 D22）：`EINVAL` 代表該 pid 沒有 binder_proc（正常），
//! **不是**「引擎不支援」，所以回 `None` 而不是錯誤。

use crate::freezer::Binder;
use crate::model::{FrozenInfo, WakeReason};

/// 一次 Binder 檢查的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinderSignal {
    /// 收到同步交易 → 立即解凍。
    Sync,
    /// 收到非同步交易 → 可暫時喚醒。
    Async,
    /// 沒有訊號。
    None,
}

impl BinderSignal {
    /// 對應的喚醒原因。
    pub fn reason(self) -> Option<WakeReason> {
        match self {
            BinderSignal::Sync => Some(WakeReason::T2SyncRecv),
            BinderSignal::Async => Some(WakeReason::T2AsyncRecv),
            BinderSignal::None => None,
        }
    }

    /// 優先序（數字越大越緊急）。
    pub fn priority(self) -> u8 {
        match self {
            BinderSignal::Sync => 3,
            BinderSignal::Async => 1,
            BinderSignal::None => 0,
        }
    }
}

/// 由 [`FrozenInfo`] 判斷訊號：同步優先於非同步。
pub fn classify(info: &FrozenInfo) -> BinderSignal {
    if info.has_sync() {
        BinderSignal::Sync
    } else if info.has_async() {
        BinderSignal::Async
    } else {
        BinderSignal::None
    }
}

/// 查詢一個 pid 的 binder 訊號。
///
/// - `Ok(None)`：該 pid 沒有 binder_proc（`EINVAL`）或查詢失敗但不致命。
/// - 其他錯誤（例如 fd 壞掉）由呼叫端記錄，這一輪跳過。
pub fn inspect(binder: &Binder, pid: i32) -> crate::error::Result<Option<BinderSignal>> {
    match binder.frozen_info(pid) {
        Ok(info) => Ok(Some(classify(&info))),
        Err(err) if err.code == crate::error::ErrorCode::EBinderNoProc => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freezer::binder::{FakeBinder, FREEZE_PRIMARY, INFO_PRIMARY};

    fn binder_with(fake: &FakeBinder) -> Binder {
        Binder::new(
            Box::new(fake.clone()),
            FREEZE_PRIMARY,
            INFO_PRIMARY,
            "/dev/binder",
        )
    }

    fn info(sync_recv: u32, async_recv: u32) -> FrozenInfo {
        FrozenInfo {
            pid: 12001,
            sync_recv,
            async_recv,
        }
    }

    #[test]
    fn classify_priorities() {
        assert_eq!(classify(&info(0, 0)), BinderSignal::None);
        assert_eq!(classify(&info(0, 2)), BinderSignal::Async);
        assert_eq!(classify(&info(1, 0)), BinderSignal::Sync);
        // 兩個都有 → 同步優先。
        assert_eq!(classify(&info(1, 2)), BinderSignal::Sync);
        // bit1（凍結期間新增 pending 同步交易）也算同步。
        assert_eq!(classify(&info(2, 0)), BinderSignal::Sync);
    }

    #[test]
    fn reason_and_priority() {
        assert_eq!(BinderSignal::Sync.reason(), Some(WakeReason::T2SyncRecv));
        assert_eq!(BinderSignal::Async.reason(), Some(WakeReason::T2AsyncRecv));
        assert_eq!(BinderSignal::None.reason(), None);
        assert!(BinderSignal::Sync.priority() > BinderSignal::Async.priority());
        assert!(BinderSignal::Async.priority() > BinderSignal::None.priority());
    }

    #[test]
    fn inspect_reads_flags() {
        let fake = FakeBinder::new();
        fake.set_status(12001, 1, 0);
        let binder = binder_with(&fake);
        assert_eq!(
            inspect(&binder, 12001).expect("查詢"),
            Some(BinderSignal::Sync)
        );

        fake.set_status(12002, 0, 1);
        assert_eq!(
            inspect(&binder, 12002).expect("查詢"),
            Some(BinderSignal::Async)
        );

        fake.set_status(12003, 0, 0);
        assert_eq!(
            inspect(&binder, 12003).expect("查詢"),
            Some(BinderSignal::None)
        );
    }

    #[test]
    fn einval_means_no_binder_proc() {
        let fake = FakeBinder::new();
        fake.fail_pid(12001, libc::EINVAL);
        let binder = binder_with(&fake);
        assert_eq!(
            inspect(&binder, 12001).expect("查詢"),
            None,
            "EINVAL 不是錯誤"
        );
    }

    #[test]
    fn other_errors_propagate() {
        let fake = FakeBinder::new();
        fake.fail_pid(12001, libc::EBADF);
        let binder = binder_with(&fake);
        let err = inspect(&binder, 12001).expect_err("應失敗");
        assert_eq!(err.code, crate::error::ErrorCode::EBinderIoctl);
    }
}
