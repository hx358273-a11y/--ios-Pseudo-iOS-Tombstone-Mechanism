//! L6【退後台寬限期與再進入保護】。
//!
//! 這是唯一「純計時器」的層，也是最容易被誤解的一層：
//! - **寬限期（grace）**：全部進程 adj 變為 ≥ 900 後，要連續維持 `grace_seconds`
//!   才可凍結。任何一次觀測到 adj < 900 就必須歸零（由呼叫端重設計時器）。
//! - **再進入冷卻（reentry cooldown）**：剛被解凍的 App 至少要再等一個冷卻時間，
//!   避免「凍結→喚醒→立刻再凍結」的震盪。
//!
//! 本層只讀 `DecisionCtx` 的時間欄位，不寫任何狀態；歸零與起算由 daemon 負責
//! （`AppRecord::reset_grace` / `enter_grace`）。
//!
//! 契約對照：L6、§8.2。

use crate::filter::{DecisionCtx, Filter};
use crate::model::{Layer, Verdict};

/// L6 過濾器（無狀態）。
#[derive(Debug, Default, Clone, Copy)]
pub struct L6Grace;

impl L6Grace {
    pub fn new() -> Self {
        L6Grace
    }

    fn hit(reason: &'static str) -> Verdict {
        Verdict::Hit {
            layer: Layer::L6Grace,
            reason,
        }
    }

    /// 距離可以凍結還差幾毫秒（未起算回 `grace_ms`；已滿足回 0）。
    pub fn remaining_ms(ctx: &DecisionCtx) -> u64 {
        match ctx.grace_started_ms {
            None => ctx.grace_ms,
            Some(start) => ctx
                .grace_ms
                .saturating_sub(ctx.now_ms.saturating_sub(start)),
        }
    }

    /// 是否仍在「解凍後再進入」冷卻期。
    pub fn in_cooldown(ctx: &DecisionCtx) -> bool {
        matches!(ctx.cooldown_until_ms, Some(until) if ctx.now_ms < until)
    }
}

impl Filter for L6Grace {
    fn layer(&self) -> Layer {
        Layer::L6Grace
    }

    fn evaluate(&self, ctx: &DecisionCtx) -> Verdict {
        // 冷卻期優先於寬限期：剛解凍的 App 不該立刻重新計時。
        if Self::in_cooldown(ctx) {
            return Self::hit("reentry_cooldown");
        }
        match ctx.grace_started_ms {
            None => Self::hit("grace_not_started"),
            Some(_) if Self::remaining_ms(ctx) > 0 => Self::hit("grace_countdown"),
            Some(_) => Verdict::Pass,
        }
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

    fn app() -> AppSnapshot {
        AppSnapshot::new(
            AppKey::new("com.example.app", 10234),
            None,
            vec![ProcInfo {
                pid: 12001,
                starttime_ticks: 1,
                oom_score_adj: 950,
                rss_kb: 1024,
                cpu_ms: 0,
                in_top_app_cpuset: false,
                has_binder: true,
                process_name: String::new(),
                runtime_protected: None,
            }],
            0,
        )
    }

    fn evaluate(
        now_ms: u64,
        grace_started_ms: Option<u64>,
        cooldown_until_ms: Option<u64>,
    ) -> Verdict {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = PkgIndex::build(LIST, &[], 0, true);
        let root = RootState::none();
        let l5 = L5Snapshot::unavailable();
        let sys = SysFacts::empty();
        let snapshot = app();
        let smart = SmartExemption::default();
        let ctx = DecisionCtx {
            app: &snapshot,
            now_ms,
            pkg: &idx,
            whitelist: &wl,
            core: &core,
            root: &root,
            l5: &l5,
            sys: &sys,
            grace_ms: 10_000,
            grace_started_ms,
            cooldown_until_ms,
            l5_stale_ms: 6_000,
            smart_exemption: &smart,
        };
        L6Grace::new().evaluate(&ctx)
    }

    #[test]
    fn grace_not_started_blocks() {
        assert_eq!(
            evaluate(5_000, None, None).reason(),
            Some("grace_not_started")
        );
    }

    #[test]
    fn grace_countdown_blocks_until_elapsed() {
        // 起算於 1_000，寬限 10s → 11_000 才滿。
        assert_eq!(
            evaluate(1_000, Some(1_000), None).reason(),
            Some("grace_countdown")
        );
        assert_eq!(
            evaluate(10_999, Some(1_000), None).reason(),
            Some("grace_countdown")
        );
        assert_eq!(evaluate(11_000, Some(1_000), None), Verdict::Pass);
        assert_eq!(evaluate(99_000, Some(1_000), None), Verdict::Pass);
    }

    #[test]
    fn cooldown_takes_priority_over_grace() {
        // 冷卻到 20_000，即使寬限期已滿也不可凍結。
        assert_eq!(
            evaluate(15_000, Some(1_000), Some(20_000)).reason(),
            Some("reentry_cooldown")
        );
        assert_eq!(evaluate(20_000, Some(1_000), Some(20_000)), Verdict::Pass);
        // 冷卻到期後仍要重新滿足寬限期。
        assert_eq!(
            evaluate(20_000, Some(19_000), Some(20_000)).reason(),
            Some("grace_countdown")
        );
    }

    #[test]
    fn remaining_ms_math() {
        let make = |now: u64, start: Option<u64>| {
            let core = ProtectedCore::builtin();
            let wl = Whitelist::default();
            let idx = PkgIndex::build(LIST, &[], 0, true);
            let root = RootState::none();
            let l5 = L5Snapshot::unavailable();
            let sys = SysFacts::empty();
            let snapshot = app();
            let smart = SmartExemption::default();
            let ctx = DecisionCtx {
                app: &snapshot,
                now_ms: now,
                pkg: &idx,
                whitelist: &wl,
                core: &core,
                root: &root,
                l5: &l5,
                sys: &sys,
                grace_ms: 10_000,
                grace_started_ms: start,
                cooldown_until_ms: None,
                l5_stale_ms: 6_000,
                smart_exemption: &smart,
            };
            L6Grace::remaining_ms(&ctx)
        };
        assert_eq!(make(1_000, None), 10_000, "未起算回完整寬限期");
        assert_eq!(make(1_000, Some(1_000)), 10_000);
        assert_eq!(make(5_000, Some(1_000)), 6_000);
        assert_eq!(make(11_000, Some(1_000)), 0);
        assert_eq!(make(50_000, Some(1_000)), 0, "不可出現溢位／負值");
        // 系統時間倒退（now < start）也要安全。
        assert_eq!(make(500, Some(1_000)), 10_000);
    }

    #[test]
    fn zero_grace_still_requires_start() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = PkgIndex::build(LIST, &[], 0, true);
        let root = RootState::none();
        let l5 = L5Snapshot::unavailable();
        let sys = SysFacts::empty();
        let snapshot = app();
        let smart = SmartExemption::default();
        let ctx = DecisionCtx {
            app: &snapshot,
            now_ms: 1_000,
            pkg: &idx,
            whitelist: &wl,
            core: &core,
            root: &root,
            l5: &l5,
            sys: &sys,
            grace_ms: 0,
            grace_started_ms: None,
            cooldown_until_ms: None,
            l5_stale_ms: 6_000,
            smart_exemption: &smart,
        };
        // grace_ms = 0 但從未起算 → 仍然不可凍結（避免「沒觀察到就一直凍」）。
        assert_eq!(
            L6Grace::new().evaluate(&ctx).reason(),
            Some("grace_not_started")
        );
    }
}
