//! 凍結引擎：Binder freeze → cgroup freeze → 驗證 → 落盤，失敗必回滾。
//!
//! 這是整個專案唯一「會改變其他進程狀態」的地方，因此流程寫得刻意囉唆
//! （契約 §9.2、I1、R3、R4）：
//!
//! ```text
//! freeze:
//!   1. 逐 pid：BINDER_FREEZE(enable=1, timeout)
//!        · EAGAIN（有未完成交易）→ 回滾、退避
//!        · EINVAL（無 binder_proc）→ 進程已死就略過；活著就視為「無 binder 上下文」
//!   2. 逐 pid：write("1", cgroup.freeze)
//!        · ENOENT（pid 目錄消失）→ 進程已死，略過
//!   3. 逐 pid：等 cgroup.events 出現 frozen=1（上限 verify_timeout_ms）
//!   4. 落盤（persist 回呼）；失敗 → 回滾（不能持久化就不能保證可還原，R3）
//!
//! unfreeze:
//!   1. BINDER_GET_FROZEN_INFO（統計用，失敗不中斷）
//!   2. binder unfreeze → cgroup thaw（D1：與 AOSP 一致；可設定反向）
//!   3. 驗證 frozen=0（3 次 × 100ms）；失敗 → 保留狀態並回錯，不得謊報成功
//! ```
//!
//! 回滾順序固定為 **binder unfreeze → cgroup thaw**（與 D1 對稱）。
//! 任何一步的錯誤都不會讓後續步驟被跳過（回滾本身是 best-effort，但會全部嘗試）。

pub mod binder;
pub mod cgroup_v2;

use std::path::Path;

use crate::error::{AppError, ErrorCode, Result};
use crate::model::{
    fingerprint_hex, EngineKind, FreezePlan, FreezeReport, FrozenEntry, FrozenInfo, FrozenProc,
    UnfreezeFailure, UnfreezeOrder, UnfreezeReport,
};
use crate::util::mono_ms;

#[cfg(test)]
pub use binder::FakeBinder;
pub use binder::{Binder, BinderBackend};
pub use cgroup_v2::{CgroupIo, CgroupV2};

/// 驗證解凍的次數與間隔（契約 §9.3 步驟 4）。
pub const THAW_VERIFY_RETRIES: u32 = 3;
pub const THAW_VERIFY_INTERVAL_MS: u64 = 100;

/// 凍結參數。
#[derive(Debug, Clone, Copy)]
pub struct FreezeOpts {
    pub binder_timeout_ms: u32,
    pub verify_timeout_ms: u64,
    pub unfreeze_order: UnfreezeOrder,
}

impl Default for FreezeOpts {
    fn default() -> Self {
        FreezeOpts {
            binder_timeout_ms: 200,
            verify_timeout_ms: 200,
            unfreeze_order: UnfreezeOrder::BinderFirst,
        }
    }
}

/// 引擎健康狀態（`status`／`probe` 用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineHealth {
    pub binder_ok: bool,
    pub cgroup_ok: bool,
}

impl EngineHealth {
    pub fn is_healthy(&self) -> bool {
        self.binder_ok && self.cgroup_ok
    }
}

/// `cgroup_v2_binder` 引擎。以借用方式持有 binder／cgroup，方便測試檢查副作用。
pub struct CgroupV2BinderEngine<'a> {
    binder: &'a Binder,
    cgroup: &'a CgroupV2,
    opts: FreezeOpts,
}

impl<'a> CgroupV2BinderEngine<'a> {
    pub fn new(binder: &'a Binder, cgroup: &'a CgroupV2, opts: FreezeOpts) -> Self {
        CgroupV2BinderEngine {
            binder,
            cgroup,
            opts,
        }
    }

    pub fn kind(&self) -> EngineKind {
        EngineKind::CgroupV2Binder
    }

    pub fn health(&self) -> EngineHealth {
        EngineHealth {
            binder_ok: true,
            // 真正的可用性由 probe 自檢決定；這裡只回報「有沒有掛載點資訊」。
            cgroup_ok: !self.cgroup.root().as_os_str().is_empty(),
        }
    }

    /// 凍結一個 App 的所有進程。
    ///
    /// `persist` 必須把 entry 原子寫入 `frozen.state`；回 `Err` 代表寫不進去，
    /// 此時引擎會**先回滾再回錯**（R3）。
    pub fn freeze(
        &self,
        plan: &FreezePlan,
        rss_kb: u64,
        cpu_ms_before: u64,
        persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>,
    ) -> Result<FreezeReport> {
        if plan.pids.is_empty() {
            return Err(AppError::new(ErrorCode::EProcGone, "沒有可凍結的進程"));
        }
        let started = mono_ms();
        let uid = plan.app.uid;

        // ---- 1. Binder freeze ------------------------------------------------
        let mut binder_frozen: Vec<i32> = Vec::new();
        // 沒有 binder 上下文的進程（EINVAL 但活著）：仍然要 cgroup 凍結。
        let mut binder_absent: Vec<i32> = Vec::new();
        let mut gone: Vec<i32> = Vec::new();

        for (pid, _start) in &plan.pids {
            match self.binder.freeze(*pid, true, self.opts.binder_timeout_ms) {
                Ok(()) => binder_frozen.push(*pid),
                Err(err) if err.code == ErrorCode::EBinderNoProc => {
                    if self.cgroup.has_pid_dir(uid, *pid) {
                        // ok：純 native 進程，不可能有 binder 交易（D21）。
                        binder_absent.push(*pid);
                    } else {
                        gone.push(*pid);
                    }
                }
                Err(err) => {
                    self.rollback(uid, &binder_frozen, &[]);
                    return Err(err
                        .with_detail("stage", serde_json::json!("binder_freeze"))
                        .with_detail("package", serde_json::json!(plan.app.package)));
                }
            }
        }

        if binder_frozen.is_empty() && binder_absent.is_empty() {
            return Err(AppError::new(ErrorCode::EProcGone, "所有進程都已消失")
                .with_detail("pid_count", serde_json::json!(gone.len())));
        }

        // ---- 2. cgroup freeze ------------------------------------------------
        let mut cgroup_frozen: Vec<i32> = Vec::new();
        let mut targets: Vec<i32> = binder_frozen.clone();
        targets.extend(binder_absent.iter().copied());
        targets.sort_unstable();
        targets.dedup();

        for pid in &targets {
            match self.cgroup.set_frozen(uid, *pid, true) {
                Ok(()) => cgroup_frozen.push(*pid),
                Err(err) if err.code == ErrorCode::ECgroupNotFound => {
                    // pid 目錄消失 → 進程已死，略過（正常）。
                    gone.push(*pid);
                }
                Err(err) => {
                    self.rollback(uid, &binder_frozen, &cgroup_frozen);
                    return Err(err
                        .with_detail("stage", serde_json::json!("cgroup_write"))
                        .with_detail("package", serde_json::json!(plan.app.package)));
                }
            }
        }

        if cgroup_frozen.is_empty() {
            self.rollback(uid, &binder_frozen, &[]);
            return Err(AppError::new(
                ErrorCode::EProcGone,
                "沒有任何進程可進入 cgroup 凍結",
            ));
        }

        // ---- 3. 驗證 frozen=1 ------------------------------------------------
        let mut still_thawed: Vec<i32> = Vec::new();
        for pid in &cgroup_frozen {
            if !self
                .cgroup
                .wait_frozen(uid, *pid, true, self.opts.verify_timeout_ms)
                .unwrap_or(false)
            {
                still_thawed.push(*pid);
            }
        }
        if !still_thawed.is_empty() {
            self.rollback(uid, &binder_frozen, &cgroup_frozen);
            return Err(AppError::new(
                ErrorCode::ECgroupVerifyTimeout,
                format!("{} 個進程在時限內未完成凍結", still_thawed.len()),
            )
            .with_detail("pids", serde_json::json!(still_thawed))
            .with_detail(
                "verify_timeout_ms",
                serde_json::json!(self.opts.verify_timeout_ms),
            ));
        }

        // ---- 4. 落盤 ----------------------------------------------------------
        let entry = self.build_entry(
            plan,
            rss_kb,
            cpu_ms_before,
            &binder_frozen,
            &binder_absent,
            &cgroup_frozen,
        );
        if let Err(err) = persist(&entry) {
            self.rollback(uid, &binder_frozen, &cgroup_frozen);
            return Err(err
                .with_detail("stage", serde_json::json!("persist"))
                .with_detail("package", serde_json::json!(plan.app.package)));
        }

        Ok(FreezeReport {
            app: plan.app.clone(),
            frozen_pids: cgroup_frozen,
            elapsed_ms: mono_ms().saturating_sub(started),
        })
    }

    /// 解凍一個 App（依 `entry` 內記錄的 pid）。
    ///
    /// 成功回傳時代表「所有進程都已確認 `frozen=0`」；任何一個驗證失敗都會
    /// 回 [`ErrorCode::ECgroupVerifyTimeout`]，呼叫端**不得**把該 entry 從
    /// `frozen.state` 移除（契約 §9.3 步驟 4）。
    pub fn unfreeze(&self, entry: &FrozenEntry) -> Result<UnfreezeReport> {
        let started = mono_ms();
        let uid = entry.uid;
        let pids: Vec<i32> = entry.procs.iter().map(|proc| proc.pid).collect();
        let mut failed: Vec<UnfreezeFailure> = Vec::new();

        // 1. 先讀統計（binder unfreeze 會清掉 sync_recv/async_recv，必須先讀）。
        let mut stats: Vec<FrozenInfo> = Vec::new();
        for pid in &pids {
            match self.binder.frozen_info(*pid) {
                Ok(info) => stats.push(info),
                Err(err) if err.code == ErrorCode::EBinderNoProc => {}
                Err(err) => failed.push(UnfreezeFailure {
                    pid: *pid,
                    code: err.code_str().to_string(),
                    message: err.message,
                }),
            }
        }

        // 2. 依設定順序解凍。
        let binder_pids: Vec<i32> = entry
            .procs
            .iter()
            .filter(|proc| proc.binder_frozen)
            .map(|proc| proc.pid)
            .collect();
        let cgroup_pids: Vec<i32> = entry
            .procs
            .iter()
            .filter(|proc| proc.cgroup_frozen)
            .map(|proc| proc.pid)
            .collect();

        let do_binder = |pids: &[i32], failed: &mut Vec<UnfreezeFailure>| {
            for pid in pids {
                if let Err(err) = self.binder.freeze(*pid, false, 0) {
                    if err.code != ErrorCode::EBinderNoProc {
                        failed.push(UnfreezeFailure {
                            pid: *pid,
                            code: err.code_str().to_string(),
                            message: err.message,
                        });
                    }
                }
            }
        };
        let do_cgroup = |pids: &[i32], failed: &mut Vec<UnfreezeFailure>| {
            for pid in pids {
                if let Err(err) = self.cgroup.set_frozen(uid, *pid, false) {
                    if err.code != ErrorCode::ECgroupNotFound {
                        failed.push(UnfreezeFailure {
                            pid: *pid,
                            code: err.code_str().to_string(),
                            message: err.message,
                        });
                    }
                }
            }
        };

        match self.opts.unfreeze_order {
            UnfreezeOrder::BinderFirst => {
                do_binder(&binder_pids, &mut failed);
                do_cgroup(&cgroup_pids, &mut failed);
            }
            UnfreezeOrder::CgroupFirst => {
                do_cgroup(&cgroup_pids, &mut failed);
                do_binder(&binder_pids, &mut failed);
            }
        }

        // 3. 驗證 frozen=0（重試 3 次）。
        let mut still_frozen: Vec<i32> = Vec::new();
        for pid in &cgroup_pids {
            let mut ok = false;
            for _ in 0..THAW_VERIFY_RETRIES {
                if self
                    .cgroup
                    .wait_frozen(uid, *pid, false, THAW_VERIFY_INTERVAL_MS)
                    .unwrap_or(false)
                {
                    ok = true;
                    break;
                }
                // 目錄消失＝進程已死，不需要再解凍。
                if self.cgroup.is_frozen(uid, *pid).ok().flatten().is_none() {
                    ok = true;
                    break;
                }
            }
            if !ok {
                still_frozen.push(*pid);
            }
        }
        if !still_frozen.is_empty() {
            return Err(AppError::new(
                ErrorCode::ECgroupVerifyTimeout,
                format!("{} 個進程解凍後仍是 frozen", still_frozen.len()),
            )
            .with_detail("pids", serde_json::json!(still_frozen))
            .with_detail("package", serde_json::json!(entry.package))
            .with_detail(
                "binder_stats",
                serde_json::json!(stats
                    .iter()
                    .map(|s| serde_json::json!({"pid": s.pid, "sync_recv": s.sync_recv, "async_recv": s.async_recv}))
                    .collect::<Vec<_>>()),
            ));
        }

        let already_unfrozen = binder_pids.is_empty() && cgroup_pids.is_empty();
        Ok(UnfreezeReport {
            app: crate::model::AppKey::new(entry.package.clone(), uid),
            unfrozen_pids: pids,
            failed,
            elapsed_ms: mono_ms().saturating_sub(started),
            already_unfrozen,
        })
    }

    /// 解凍後的統計（給 `stats.rs` 用；`unfreeze` 內部已讀過一次）。
    pub fn frozen_stats(&self, pids: &[i32]) -> Vec<FrozenInfo> {
        pids.iter()
            .filter_map(|pid| self.binder.frozen_info(*pid).ok())
            .collect()
    }

    /// 回滾：binder unfreeze → cgroup thaw（best-effort，全部嘗試）。
    fn rollback(&self, uid: u32, binder_pids: &[i32], cgroup_pids: &[i32]) {
        for pid in binder_pids {
            let _ = self.binder.freeze(*pid, false, 0);
        }
        for pid in cgroup_pids {
            let _ = self.cgroup.set_frozen(uid, *pid, false);
            // 讓後續讀取有機會看到 thaw（不等待，避免回滾本身卡住）。
            let _ = self.cgroup.is_frozen(uid, *pid);
        }
    }

    fn build_entry(
        &self,
        plan: &FreezePlan,
        rss_kb: u64,
        cpu_ms_before: u64,
        binder_frozen: &[i32],
        binder_absent: &[i32],
        cgroup_frozen: &[i32],
    ) -> FrozenEntry {
        let procs: Vec<FrozenProc> = plan
            .pids
            .iter()
            .filter(|(pid, _)| cgroup_frozen.contains(pid))
            .map(|(pid, start)| FrozenProc {
                pid: *pid,
                starttime_ticks: *start,
                binder_frozen: binder_frozen.contains(pid),
                cgroup_frozen: true,
                sigstop: false,
            })
            .collect();
        // `binder_absent` 只用於診斷，不影響 entry 結構。
        let _ = binder_absent;
        FrozenEntry {
            package: plan.app.package.clone(),
            uid: plan.app.uid,
            engine: EngineKind::CgroupV2Binder,
            frozen_ts_ms: crate::util::now_ms(),
            fingerprint: fingerprint_hex(plan.fingerprint),
            procs,
            rss_kb,
            cpu_ms_before,
        }
    }
}

/// 擁有 binder／cgroup 的引擎（`main.rs` 用）。
///
/// `CgroupV2BinderEngine` 以借用方式持有（方便測試檢查副作用），但 daemon 需要
/// `'static` 的 `Box<dyn FreezeOps>`，因此用 `Arc` 包一層。外層同時保留 clone，
/// 讓 `watch` 也能對同一個 binder fd 發 ioctl。
pub struct OwnedCgroupV2BinderEngine {
    binder: std::sync::Arc<Binder>,
    cgroup: std::sync::Arc<CgroupV2>,
    opts: FreezeOpts,
}

impl OwnedCgroupV2BinderEngine {
    pub fn new(
        binder: std::sync::Arc<Binder>,
        cgroup: std::sync::Arc<CgroupV2>,
        opts: FreezeOpts,
    ) -> Self {
        OwnedCgroupV2BinderEngine {
            binder,
            cgroup,
            opts,
        }
    }
}

impl crate::daemon::FreezeOps for OwnedCgroupV2BinderEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::CgroupV2Binder
    }

    fn freeze(
        &mut self,
        plan: &FreezePlan,
        rss_kb: u64,
        cpu_ms_before: u64,
        persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>,
    ) -> Result<FreezeReport> {
        CgroupV2BinderEngine::new(&self.binder, &self.cgroup, self.opts).freeze(
            plan,
            rss_kb,
            cpu_ms_before,
            persist,
        )
    }

    fn unfreeze(&mut self, entry: &FrozenEntry) -> Result<UnfreezeReport> {
        CgroupV2BinderEngine::new(&self.binder, &self.cgroup, self.opts).unfreeze(entry)
    }
}

/// 沒有可用引擎時的空實作：任何凍結都回 `E_ENGINE_UNAVAILABLE`（fail-closed）。
pub struct NoopEngine;

impl crate::daemon::FreezeOps for NoopEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::None
    }

    fn freeze(
        &mut self,
        _plan: &FreezePlan,
        _rss_kb: u64,
        _cpu_ms_before: u64,
        _persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>,
    ) -> Result<FreezeReport> {
        Err(AppError::new(
            ErrorCode::EEngineUnavailable,
            "沒有可用的凍結引擎（binder／cgroup 不可用）",
        ))
    }

    fn unfreeze(&mut self, entry: &FrozenEntry) -> Result<UnfreezeReport> {
        // cgroup 不在手邊時仍要能「假裝」解凍失敗，讓呼叫端保留狀態。
        Err(AppError::new(
            ErrorCode::EEngineUnavailable,
            format!("沒有可用的引擎，無法解凍 {}", entry.package),
        ))
    }
}

/// 從路徑判斷 cgroup 是否可用（probe 用）。
pub fn cgroup_available(root: &Path) -> bool {
    root.join("cgroup.controllers").exists() || root.is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AppKey;
    use binder::{FREEZE_PRIMARY, INFO_PRIMARY};

    const UID: u32 = 10234;

    struct Fixture {
        binder: Binder,
        fake_binder: FakeBinder,
        cgroup: CgroupV2,
        opts: FreezeOpts,
    }

    fn fixture(pids: &[(i32, u64)]) -> Fixture {
        let fake_binder = FakeBinder::new();
        let mut fake_cgroup = cgroup_v2::FakeCgroupIo::new();
        for (pid, _) in pids {
            fake_cgroup = fake_cgroup.with_pid_dir(UID, *pid);
        }
        Fixture {
            binder: Binder::new(
                Box::new(fake_binder.clone()),
                FREEZE_PRIMARY,
                INFO_PRIMARY,
                "/dev/binder",
            ),
            fake_binder,
            cgroup: CgroupV2::new("/sys/fs/cgroup", Box::new(fake_cgroup)),
            opts: FreezeOpts::default(),
        }
    }

    fn plan(pids: &[(i32, u64)]) -> FreezePlan {
        FreezePlan {
            app: AppKey::new("com.example.app", UID),
            pids: pids.to_vec(),
            engine: EngineKind::CgroupV2Binder,
            fingerprint: 0x1234,
        }
    }

    fn engine<'a>(f: &'a Fixture) -> CgroupV2BinderEngine<'a> {
        CgroupV2BinderEngine::new(&f.binder, &f.cgroup, f.opts)
    }

    #[test]
    fn happy_path_freezes_and_persists() {
        let f = fixture(&[(12001, 1), (12002, 2)]);
        let e = engine(&f);
        let mut persisted: Option<FrozenEntry> = None;
        let report = e
            .freeze(&plan(&[(12001, 1), (12002, 2)]), 4096, 100, &mut |entry| {
                persisted = Some(entry.clone());
                Ok(())
            })
            .expect("凍結成功");

        assert_eq!(report.app.package, "com.example.app");
        assert_eq!(report.frozen_pids, vec![12001, 12002]);
        assert_eq!(f.fake_binder.pids_with_enable(true), vec![12001, 12002]);
        assert_eq!(
            f.cgroup.freeze_path(UID, 12001),
            Path::new("/sys/fs/cgroup/uid_10234/pid_12001/cgroup.freeze")
        );
        assert_eq!(f.cgroup.is_frozen(UID, 12001).expect("read"), Some(true));

        let entry = persisted.expect("必須落盤");
        assert_eq!(entry.engine, EngineKind::CgroupV2Binder);
        assert_eq!(entry.procs.len(), 2);
        assert!(entry
            .procs
            .iter()
            .all(|p| p.binder_frozen && p.cgroup_frozen));
        assert_eq!(entry.rss_kb, 4096);
        assert_eq!(entry.cpu_ms_before, 100);
        assert_eq!(entry.fingerprint_value(), Some(0x1234));
    }

    #[test]
    fn binder_pending_transaction_rolls_back() {
        let f = fixture(&[(12001, 1), (12002, 2)]);
        f.fake_binder.fail_pid(12002, libc::EAGAIN);
        let e = engine(&f);
        let mut persisted = false;
        let err = e
            .freeze(&plan(&[(12001, 1), (12002, 2)]), 0, 0, &mut |_| {
                persisted = true;
                Ok(())
            })
            .expect_err("必須失敗");

        assert_eq!(err.code, ErrorCode::EBinderPendingTxn);
        assert!(!persisted, "失敗不得落盤");
        // 已凍結的 12001 必須被回滾（binder unfreeze）。
        assert!(f.fake_binder.pids_with_enable(false).contains(&12001));
        // 不得寫 cgroup。
        assert_eq!(f.cgroup.is_frozen(UID, 12001).expect("read"), Some(false));
    }

    #[test]
    fn binder_einval_with_live_process_is_treated_as_absent() {
        // pid 目錄存在 → 純 native 進程，允許只用 cgroup 凍結。
        let f = fixture(&[(12001, 1)]);
        f.fake_binder.fail_pid(12001, libc::EINVAL);
        let e = engine(&f);
        let mut persisted: Option<FrozenEntry> = None;
        let report = e
            .freeze(&plan(&[(12001, 1)]), 0, 0, &mut |entry| {
                persisted = Some(entry.clone());
                Ok(())
            })
            .expect("應成功");
        assert_eq!(report.frozen_pids, vec![12001]);
        let entry = persisted.expect("落盤");
        assert!(!entry.procs[0].binder_frozen, "沒有 binder 上下文");
        assert!(entry.procs[0].cgroup_frozen);
    }

    #[test]
    fn binder_einval_without_pid_dir_is_gone() {
        let fake_binder = FakeBinder::new();
        fake_binder.fail_pid(12001, libc::EINVAL);
        let binder = Binder::new(
            Box::new(fake_binder),
            FREEZE_PRIMARY,
            INFO_PRIMARY,
            "/dev/binder",
        );
        let cgroup = CgroupV2::new("/sys/fs/cgroup", Box::new(cgroup_v2::FakeCgroupIo::new()));
        let e = CgroupV2BinderEngine::new(&binder, &cgroup, FreezeOpts::default());
        let err = e
            .freeze(&plan(&[(12001, 1)]), 0, 0, &mut |_| Ok(()))
            .expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EProcGone);
    }

    #[test]
    fn cgroup_write_failure_rolls_back_binder() {
        let f = fixture(&[(12001, 1), (12002, 2)]);
        f.cgroup.deny_freeze_write(UID, 12002);
        let e = engine(&f);
        let err = e
            .freeze(&plan(&[(12001, 1), (12002, 2)]), 0, 0, &mut |_| Ok(()))
            .expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ECgroupWrite);
        // 兩個都必須被 binder unfreeze（包含還沒寫 cgroup 的那個）。
        let unfrozen = f.fake_binder.pids_with_enable(false);
        assert!(unfrozen.contains(&12001) && unfrozen.contains(&12002));
    }

    #[test]
    fn verify_timeout_rolls_back_everything() {
        let f = fixture(&[(12001, 1)]);
        f.cgroup.set_ignore_freeze(true);
        let e = engine(&f);
        let err = e
            .freeze(&plan(&[(12001, 1)]), 0, 0, &mut |_| Ok(()))
            .expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ECgroupVerifyTimeout);
        assert_eq!(err.detail["pids"], serde_json::json!([12001]));
        assert!(f.fake_binder.pids_with_enable(false).contains(&12001));
        // 回滾會寫 "0"。
        assert_eq!(
            f.cgroup.freeze_raw(UID, 12001).expect("read").as_deref(),
            Some("0")
        );
    }

    #[test]
    fn persist_failure_rolls_back() {
        let f = fixture(&[(12001, 1)]);
        let e = engine(&f);
        let err = e
            .freeze(&plan(&[(12001, 1)]), 0, 0, &mut |_| {
                Err(AppError::new(ErrorCode::EStateWrite, "磁碟滿"))
            })
            .expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EStateWrite);
        assert!(f.fake_binder.pids_with_enable(false).contains(&12001));
        assert_eq!(f.cgroup.is_frozen(UID, 12001).expect("read"), Some(false));
    }

    #[test]
    fn unfreeze_happy_path() {
        let f = fixture(&[(12001, 1), (12002, 2)]);
        let e = engine(&f);
        e.freeze(&plan(&[(12001, 1), (12002, 2)]), 0, 0, &mut |_| Ok(()))
            .expect("先凍結");

        // 用與凍結結果一致的 entry 解凍。
        let frozen_entry = FrozenEntry {
            package: "com.example.app".to_string(),
            uid: UID,
            engine: EngineKind::CgroupV2Binder,
            frozen_ts_ms: 1,
            fingerprint: "0000000000001234".to_string(),
            procs: vec![
                FrozenProc {
                    pid: 12001,
                    starttime_ticks: 1,
                    binder_frozen: true,
                    cgroup_frozen: true,
                    sigstop: false,
                },
                FrozenProc {
                    pid: 12002,
                    starttime_ticks: 2,
                    binder_frozen: true,
                    cgroup_frozen: true,
                    sigstop: false,
                },
            ],
            rss_kb: 0,
            cpu_ms_before: 0,
        };
        let report = e.unfreeze(&frozen_entry).expect("解凍成功");
        assert_eq!(report.unfrozen_pids, vec![12001, 12002]);
        assert!(report.failed.is_empty());
        assert!(!report.already_unfrozen);
        assert_eq!(f.cgroup.is_frozen(UID, 12001).expect("read"), Some(false));
        assert_eq!(f.fake_binder.pids_with_enable(false).len(), 2);
    }

    #[test]
    fn unfreeze_verify_failure_keeps_state() {
        let f = fixture(&[(12001, 1)]);
        // 模擬「怎麼寫都還是 frozen 1」的內核：解凍驗證必須失敗。
        f.cgroup.set_stuck_frozen(true);
        let e = engine(&f);
        let entry = FrozenEntry {
            package: "com.example.app".to_string(),
            uid: UID,
            engine: EngineKind::CgroupV2Binder,
            frozen_ts_ms: 1,
            fingerprint: String::new(),
            procs: vec![FrozenProc {
                pid: 12001,
                starttime_ticks: 1,
                binder_frozen: true,
                cgroup_frozen: true,
                sigstop: false,
            }],
            rss_kb: 0,
            cpu_ms_before: 0,
        };
        let err = e.unfreeze(&entry).expect_err("必須回錯，不可謊報成功");
        assert_eq!(err.code, ErrorCode::ECgroupVerifyTimeout);
        assert_eq!(err.detail["pids"], serde_json::json!([12001]));
    }

    #[test]
    fn unfreeze_records_binder_stats() {
        let f = fixture(&[(12001, 1)]);
        f.fake_binder.set_status(12001, 1, 2);
        let e = engine(&f);
        let entry = FrozenEntry {
            package: "com.example.app".to_string(),
            uid: UID,
            engine: EngineKind::CgroupV2Binder,
            frozen_ts_ms: 1,
            fingerprint: String::new(),
            procs: vec![FrozenProc {
                pid: 12001,
                starttime_ticks: 1,
                binder_frozen: true,
                cgroup_frozen: true,
                sigstop: false,
            }],
            rss_kb: 0,
            cpu_ms_before: 0,
        };
        // 讀得到統計（unfreeze 內部會先讀再清）。
        let stats = e.frozen_stats(&[12001]);
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].sync_recv, 1);
        assert_eq!(stats[0].async_recv, 2);
        let _ = e.unfreeze(&entry).expect("解凍");
    }

    #[test]
    fn empty_plan_is_rejected() {
        let f = fixture(&[]);
        let e = engine(&f);
        let err = e
            .freeze(&plan(&[]), 0, 0, &mut |_| Ok(()))
            .expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EProcGone);
    }
}
