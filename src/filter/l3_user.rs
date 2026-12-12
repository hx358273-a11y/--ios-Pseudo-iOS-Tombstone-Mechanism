//! L3【使用者白名單】。
//!
//! 兩個來源都視為保護：
//! - `whitelist.apps.<pkg>.whitelist = true`（使用者自訂白名單）；
//! - `whitelist.extra_protect.packages`／`uids`（額外保護）。
//!
//! 注意一個很容易搞混的欄位：`allow_freeze_confirmed` **不是保護**，它只是
//! 「root 清單不可用時仍允許凍結」的記號（見 L2 / D4）。把它當成保護會讓
//! 使用者在 root 清單壞掉時反而什麼都不能凍結。
//!
//! 契約對照：L3、§6.1。

use crate::filter::{DecisionCtx, Filter};
use crate::model::{Layer, Verdict};

/// L3 過濾器（無狀態）。
#[derive(Debug, Default, Clone, Copy)]
pub struct L3User;

impl L3User {
    pub fn new() -> Self {
        L3User
    }

    fn hit(reason: &'static str) -> Verdict {
        Verdict::Hit {
            layer: Layer::L3User,
            reason,
        }
    }
}

impl Filter for L3User {
    fn layer(&self) -> Layer {
        Layer::L3User
    }

    fn evaluate(&self, ctx: &DecisionCtx) -> Verdict {
        if ctx.whitelist.is_protected(ctx.package()) {
            return Self::hit("user_whitelist");
        }
        if ctx.whitelist.protects_uid(ctx.uid()) {
            return Self::hit("user_whitelist_uid");
        }
        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProtectedCore, SmartExemption, Whitelist, WhitelistApp};
    use crate::filter::{L5Snapshot, SysFacts};
    use crate::model::{AppKey, AppSnapshot, ProcInfo};
    use crate::pkg::PkgIndex;
    use crate::rootmgr::RootState;

    const LIST: &str = "com.example.app 10234 0 /data/user/0/com.example.app default 3003\n";

    fn snapshot(package: &str, uid: u32) -> AppSnapshot {
        AppSnapshot::new(
            AppKey::new(package, uid),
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

    fn evaluate(wl: &Whitelist, package: &str, uid: u32) -> Verdict {
        let core = ProtectedCore::builtin();
        let idx = PkgIndex::build(LIST, &[], 0, true);
        let root = RootState::none();
        let app = snapshot(package, uid);
        let l5 = L5Snapshot::unavailable();
        let sys = SysFacts::empty();
        let smart = SmartExemption::default();
        let ctx = DecisionCtx {
            app: &app,
            now_ms: 0,
            pkg: &idx,
            whitelist: wl,
            core: &core,
            root: &root,
            l5: &l5,
            sys: &sys,
            grace_ms: 10_000,
            grace_started_ms: None,
            cooldown_until_ms: None,
            l5_stale_ms: 6_000,
            smart_exemption: &smart,
        };
        L3User::new().evaluate(&ctx)
    }

    #[test]
    fn default_whitelist_passes() {
        let wl = Whitelist::default();
        assert_eq!(evaluate(&wl, "com.example.app", 10234), Verdict::Pass);
    }

    #[test]
    fn whitelisted_app_is_hit() {
        let mut wl = Whitelist::default();
        wl.apps.insert(
            "com.example.app".to_string(),
            WhitelistApp {
                whitelist: true,
                ..Default::default()
            },
        );
        let verdict = evaluate(&wl, "com.example.app", 10234);
        assert_eq!(verdict.reason(), Some("user_whitelist"));
        assert!(verdict.blocks());
    }

    #[test]
    fn extra_protect_package_and_uid() {
        let mut wl = Whitelist::default();
        wl.extra_protect
            .packages
            .push("com.example.app".to_string());
        assert_eq!(
            evaluate(&wl, "com.example.app", 10234).reason(),
            Some("user_whitelist")
        );

        let mut wl = Whitelist::default();
        wl.extra_protect.uids.push(10234);
        assert_eq!(
            evaluate(&wl, "com.example.app", 10234).reason(),
            Some("user_whitelist_uid")
        );
        // 其他 uid 不受影響。
        assert_eq!(evaluate(&wl, "com.example.other", 10235), Verdict::Pass);
    }

    #[test]
    fn allow_freeze_confirmed_is_not_protection() {
        let mut wl = Whitelist::default();
        wl.apps.insert(
            "com.example.app".to_string(),
            WhitelistApp {
                whitelist: false,
                allow_freeze_confirmed: true,
                ..Default::default()
            },
        );
        assert_eq!(
            evaluate(&wl, "com.example.app", 10234),
            Verdict::Pass,
            "它只是 root 清單不可用時的放行記號，不是白名單"
        );
    }

    #[test]
    fn uid_match_is_cross_user() {
        // `extra_protect.uids` 存的是完整 uid；不同使用者的同一 uid 不應被誤保護。
        let mut wl = Whitelist::default();
        wl.extra_protect.uids.push(10234);
        assert_eq!(evaluate(&wl, "com.example.app", 1_010_234), Verdict::Pass);
    }
}
