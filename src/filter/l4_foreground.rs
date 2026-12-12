//! L4【前台與可感知狀態保護】。
//!
//! 核心判據只有一條（契約 I7）：**該 App 的所有進程 `oom_score_adj >= 900`**
//! 才有資格成為凍結候選。任何一個進程低於 900（前台 0、可見 100、可感知 200、
//! 服務 500、上一個 App 700…）就整個 App 放行。
//!
//! 這條判據天然涵蓋：分割畫面、懸浮小窗、PiP、前景服務、正在被系統拉起的
//! App——它們的 adj 都 < 900，因此不需要額外輪詢 `dumpsys`（契約 L4 的理由）。
//!
//! 輔助判據：進程出現在 top-app cpuset → 直接放行（即使 adj 還沒更新）。
//!
//! 契約對照：L4、I7、§7.2。

use crate::filter::{DecisionCtx, Filter};
use crate::model::adj;
use crate::model::{Layer, Verdict};

/// L4 過濾器（無狀態）。
#[derive(Debug, Default, Clone, Copy)]
pub struct L4Foreground;

impl L4Foreground {
    pub fn new() -> Self {
        L4Foreground
    }

    fn hit(reason: &'static str) -> Verdict {
        Verdict::Hit {
            layer: Layer::L4Foreground,
            reason,
        }
    }

    /// 是否所有進程都是「快取」等級。
    pub fn all_cached(ctx: &DecisionCtx) -> bool {
        ctx.app.all_cached()
    }
}

impl Filter for L4Foreground {
    fn layer(&self) -> Layer {
        Layer::L4Foreground
    }

    fn evaluate(&self, ctx: &DecisionCtx) -> Verdict {
        // 沒有進程 → 不是候選（不是保護，但也不能凍結）。
        if ctx.app.procs.is_empty() {
            return Self::hit("no_processes");
        }
        // top-app cpuset：比 adj 更即時的訊號。
        if ctx.app.any_in_top_app() {
            return Self::hit("top_app_cpuset");
        }
        // 任一進程 adj < 900 → 整個 App 放行（I7）。
        if ctx
            .app
            .procs
            .iter()
            .any(|proc| proc.oom_score_adj < adj::CACHED_APP_MIN_ADJ)
        {
            return Self::hit("adj_below_cached");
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

    fn proc(pid: i32, oom: i32, top: bool) -> ProcInfo {
        ProcInfo {
            pid,
            starttime_ticks: 1,
            oom_score_adj: oom,
            rss_kb: 1024,
            cpu_ms: 0,
            in_top_app_cpuset: top,
            has_binder: true,
            process_name: String::new(),
            runtime_protected: None,
        }
    }

    fn snapshot(procs: Vec<ProcInfo>) -> AppSnapshot {
        AppSnapshot::new(AppKey::new("com.example.app", 10234), None, procs, 0)
    }

    fn evaluate(app: &AppSnapshot) -> Verdict {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = PkgIndex::build(LIST, &[], 0, true);
        let root = RootState::none();
        let l5 = L5Snapshot::unavailable();
        let sys = SysFacts::empty();
        let smart = SmartExemption::default();
        let ctx = DecisionCtx {
            app,
            now_ms: 0,
            pkg: &idx,
            whitelist: &wl,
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
        L4Foreground::new().evaluate(&ctx)
    }

    #[test]
    fn all_cached_passes() {
        let app = snapshot(vec![
            proc(1, 900, false),
            proc(2, 950, false),
            proc(3, 999, false),
        ]);
        assert_eq!(evaluate(&app), Verdict::Pass);
        // 輔助函式的前提與判定必須一致。
        assert!(app.all_cached());
    }

    #[test]
    fn one_foreground_process_blocks_everything() {
        let app = snapshot(vec![proc(1, 900, false), proc(2, 0, false)]);
        assert_eq!(evaluate(&app).reason(), Some("adj_below_cached"));

        let app = snapshot(vec![
            proc(1, 950, false),
            proc(2, 999, false),
            proc(3, 200, false),
        ]);
        assert_eq!(evaluate(&app).reason(), Some("adj_below_cached"));
    }

    #[test]
    fn top_app_cpuset_blocks_even_if_adj_is_high() {
        // adj 還沒更新、但已在 top-app cpuset：必須放行（比 adj 即時）。
        let app = snapshot(vec![proc(1, 900, true)]);
        assert_eq!(evaluate(&app).reason(), Some("top_app_cpuset"));
    }

    #[test]
    fn empty_process_set_is_not_a_candidate() {
        let app = AppSnapshot::empty(AppKey::new("com.example.app", 10234), 0);
        assert_eq!(evaluate(&app).reason(), Some("no_processes"));
        assert!(evaluate(&app).blocks());
    }

    #[test]
    fn boundary_adj_900_and_999_are_cached() {
        for oom in [900, 901, 950, 999] {
            let app = snapshot(vec![proc(1, oom, false)]);
            assert_eq!(evaluate(&app), Verdict::Pass, "adj={oom} 應視為快取");
        }
        for oom in [0, 50, 100, 200, 500, 700, 899] {
            let app = snapshot(vec![proc(1, oom, false)]);
            assert_eq!(
                evaluate(&app).reason(),
                Some("adj_below_cached"),
                "adj={oom} 應放行"
            );
        }
    }
}
