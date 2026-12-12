//! L7【OEM 與系統凍結器共存】。
//!
//! 只有一條「硬規則」：**任何候選進程已被系統／OEM 凍結 → 整個 App 不碰**。
//! 我們既不重複凍結、也不解凍（契約 L7、D12、I3）。
//!
//! 其他兩個事實（框架凍結器啟用、OEM 凍結機制線索）**不是阻塞條件**，只是
//! UI 警示與建議（例如建議改用 `framework_assist`）。把它們當成阻塞會讓
//! 所有啟用系統凍結器的機器都不能用本模組——那不是規格要的語意。
//!
//! 契約對照：L7、§4.5、D12。

use crate::filter::{DecisionCtx, Filter};
use crate::model::{Layer, Verdict};

/// L7 過濾器（無狀態）。
#[derive(Debug, Default, Clone, Copy)]
pub struct L7Coexist;

impl L7Coexist {
    pub fn new() -> Self {
        L7Coexist
    }

    fn hit(reason: &'static str) -> Verdict {
        Verdict::Hit {
            layer: Layer::L7Coexist,
            reason,
        }
    }

    /// 是否有任何候選進程已被系統凍結。
    pub fn system_frozen_pid(ctx: &DecisionCtx) -> Option<i32> {
        ctx.app
            .procs
            .iter()
            .map(|proc| proc.pid)
            .find(|pid| ctx.sys.is_system_frozen(*pid))
    }

    /// 共存風險提示（給 UI／`issues[]`；不影響判定）。
    pub fn conflict_hint(ctx: &DecisionCtx) -> Option<&'static str> {
        if ctx.sys.oem_freezer_hint {
            Some("oem_freezer_hint")
        } else if ctx.sys.framework_freezer_enabled {
            Some("framework_freezer_enabled")
        } else {
            None
        }
    }
}

impl Filter for L7Coexist {
    fn layer(&self) -> Layer {
        Layer::L7Coexist
    }

    fn evaluate(&self, ctx: &DecisionCtx) -> Verdict {
        if Self::system_frozen_pid(ctx).is_some() {
            return Self::hit("already_frozen_by_system");
        }
        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProtectedCore, SmartExemption, Whitelist};
    use crate::filter::{L5Snapshot, SysFacts};
    use crate::model::{AppKey, AppSnapshot, ProcInfo};
    use crate::pkg::PkgIndex;
    use crate::rootmgr::RootState;

    const LIST: &str = "com.example.app 10234 0 /data/user/0/com.example.app default 3003\n";

    fn snapshot() -> AppSnapshot {
        AppSnapshot::new(
            AppKey::new("com.example.app", 10234),
            None,
            vec![
                ProcInfo {
                    pid: 12001,
                    starttime_ticks: 1,
                    oom_score_adj: 950,
                    rss_kb: 1024,
                    cpu_ms: 0,
                    in_top_app_cpuset: false,
                    has_binder: true,
                    process_name: String::new(),
                    runtime_protected: None,
                },
                ProcInfo {
                    pid: 12002,
                    starttime_ticks: 2,
                    oom_score_adj: 950,
                    rss_kb: 512,
                    cpu_ms: 0,
                    in_top_app_cpuset: false,
                    has_binder: true,
                    process_name: String::new(),
                    runtime_protected: None,
                },
            ],
            0,
        )
    }

    fn evaluate(sys: &SysFacts) -> Verdict {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = PkgIndex::build(LIST, &[], 0, true);
        let root = RootState::none();
        let l5 = L5Snapshot::unavailable();
        let smart = SmartExemption::default();
        let app = snapshot();
        let ctx = DecisionCtx {
            app: &app,
            now_ms: 0,
            pkg: &idx,
            whitelist: &wl,
            core: &core,
            root: &root,
            l5: &l5,
            sys,
            grace_ms: 0,
            grace_started_ms: None,
            cooldown_until_ms: None,
            l5_stale_ms: 6_000,
            smart_exemption: &smart,
        };
        L7Coexist::new().evaluate(&ctx)
    }

    #[test]
    fn nothing_frozen_by_system_passes() {
        assert_eq!(evaluate(&SysFacts::empty()), Verdict::Pass);
    }

    #[test]
    fn any_system_frozen_pid_blocks_the_app() {
        let mut sys = SysFacts::empty();
        sys.system_frozen_pids.push(12002);
        let verdict = evaluate(&sys);
        assert_eq!(verdict.reason(), Some("already_frozen_by_system"));
        assert!(verdict.blocks());
    }

    #[test]
    fn unrelated_frozen_pid_does_not_block() {
        let mut sys = SysFacts::empty();
        sys.system_frozen_pids.push(99999);
        assert_eq!(evaluate(&sys), Verdict::Pass);
    }

    #[test]
    fn conflict_flags_do_not_block_but_are_reported() {
        let mut sys = SysFacts::empty();
        sys.framework_freezer_enabled = true;
        assert_eq!(evaluate(&sys), Verdict::Pass, "只是警示，不是阻塞");

        let sys2 = SysFacts {
            oem_freezer_hint: true,
            ..SysFacts::empty()
        };
        assert_eq!(evaluate(&sys2), Verdict::Pass);

        // 提示字串（給 issues[]）。
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = PkgIndex::build(LIST, &[], 0, true);
        let root = RootState::none();
        let l5 = L5Snapshot::unavailable();
        let smart = SmartExemption::default();
        let app = snapshot();
        let ctx = DecisionCtx {
            app: &app,
            now_ms: 0,
            pkg: &idx,
            whitelist: &wl,
            core: &core,
            root: &root,
            l5: &l5,
            sys: &sys2,
            grace_ms: 0,
            grace_started_ms: None,
            cooldown_until_ms: None,
            l5_stale_ms: 6_000,
            smart_exemption: &smart,
        };
        assert_eq!(L7Coexist::conflict_hint(&ctx), Some("oem_freezer_hint"));
    }
}
