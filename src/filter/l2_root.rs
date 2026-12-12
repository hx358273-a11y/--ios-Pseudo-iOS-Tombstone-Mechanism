//! L2【Root 管理器白名單自動同步繼承（fail-closed）】。
//!
//! 兩個責任：
//! 1. **保護**：被 root 授權的 App（除了使用者明確解除繼承者）與管理器本體不可凍結。
//! 2. **失敗保守**：root 清單不可解析時，只允許凍結「使用者明確確認可凍結」的 App
//!    （`whitelist.apps.<pkg>.allow_freeze_confirmed = true`），其餘一律不凍結。
//!
//! 契約對照：L2、§9.7、D33（管理器本體永不放行）。
//!
//! 注意「管理器本體」是**硬保護**：即使使用者把 `root_inherit` 設為 `false`，
//! 管理器本身仍然不可凍結（UI 也只顯示、不提供按鈕）。理由很簡單：凍結管理器
//! 等於讓使用者失去 root 管理能力，沒有復原路徑。

use crate::filter::{DecisionCtx, Filter};
use crate::model::{Layer, Verdict};

/// L2 過濾器（無狀態）。
#[derive(Debug, Default, Clone, Copy)]
pub struct L2Root;

impl L2Root {
    pub fn new() -> Self {
        L2Root
    }

    fn hit(reason: &'static str) -> Verdict {
        Verdict::Hit {
            layer: Layer::L2Root,
            reason,
        }
    }
}

impl Filter for L2Root {
    fn layer(&self) -> Layer {
        Layer::L2Root
    }

    fn evaluate(&self, ctx: &DecisionCtx) -> Verdict {
        // 沒有 root 框架：L2 不適用（不影響 L1 的硬保護）。
        if ctx.root.kind == crate::model::RootKind::None {
            return Verdict::Pass;
        }

        // 管理器本體：無條件保護。
        if ctx.root.is_manager(ctx.package()) {
            return Self::hit("root_manager");
        }
        for manager in &ctx.root.managers {
            if let Some(entry) = ctx.pkg.lookup(&manager.package) {
                if entry.uid == ctx.uid() {
                    return Self::hit("root_manager_uid");
                }
            }
        }

        // 清單不可用 → 只放行「使用者明確確認」的 App。
        if !ctx.root.is_available() {
            let confirmed = ctx
                .whitelist
                .apps
                .get(ctx.package())
                .map(|entry| entry.allow_freeze_confirmed)
                .unwrap_or(false);
            return if confirmed {
                Verdict::Pass
            } else {
                Self::hit("root_list_unavailable")
            };
        }

        // 被授權的 App：只有使用者明確解除繼承才放行。
        let granted =
            ctx.root.is_granted_uid(ctx.uid()) || ctx.root.is_granted_package(ctx.package());
        if granted && ctx.whitelist.inherits_root_allowlist(ctx.package()) {
            return Self::hit("root_allowlist");
        }

        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProtectedCore, SmartExemption, Whitelist, WhitelistApp};
    use crate::filter::{L5Snapshot, SysFacts};
    use crate::model::{AppKey, AppSnapshot, ProcInfo, RootKind};
    use crate::pkg::PkgIndex;
    use crate::rootmgr::{GrantedSet, ManagerInfo, ManagerSource, RootState};

    const LIST: &str = "\
com.example.app 10234 0 /data/user/0/com.example.app default 3003
com.example.rooted 10235 0 /data/user/0/com.example.rooted default 3003
com.example.manager 10241 0 /data/user/0/com.example.manager default 3003
";

    fn index() -> PkgIndex {
        PkgIndex::build(LIST, &[], 0, true)
    }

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

    fn root(granted: &[u32], manager: Option<&str>, unavailable: bool) -> RootState {
        let mut set = GrantedSet::empty(4);
        set.uids = granted.to_vec();
        RootState {
            kind: RootKind::KernelSu,
            granted: set,
            managers: manager
                .map(|package| {
                    vec![ManagerInfo {
                        kind: RootKind::KernelSu,
                        brand: "kernelsu",
                        package: package.to_string(),
                        source: ManagerSource::DaemonComponent,
                    }]
                })
                .unwrap_or_default(),
            unavailable: unavailable.then(|| "E_ROOT_LIST_UNAVAILABLE: 魔數不符".to_string()),
            fingerprint: None,
        }
    }

    fn evaluate(root: &RootState, wl: &Whitelist, package: &str, uid: u32) -> Verdict {
        let core = ProtectedCore::builtin();
        let idx = index();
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
            root,
            l5: &l5,
            sys: &sys,
            grace_ms: 0,
            grace_started_ms: None,
            cooldown_until_ms: None,
            l5_stale_ms: 6_000,
            smart_exemption: &smart,
        };
        L2Root::new().evaluate(&ctx)
    }

    #[test]
    fn granted_app_is_protected() {
        let wl = Whitelist::default();
        let verdict = evaluate(&root(&[10234], None, false), &wl, "com.example.app", 10234);
        assert_eq!(verdict.reason(), Some("root_allowlist"));
        assert!(verdict.blocks());
    }

    #[test]
    fn ungranted_app_passes() {
        let wl = Whitelist::default();
        let verdict = evaluate(
            &root(&[10234], None, false),
            &wl,
            "com.example.rooted",
            10235,
        );
        assert_eq!(verdict, Verdict::Pass);
    }

    #[test]
    fn user_can_release_inheritance() {
        let mut wl = Whitelist::default();
        wl.set_root_inherit("com.example.app", false, 1)
            .expect("設定");
        let verdict = evaluate(&root(&[10234], None, false), &wl, "com.example.app", 10234);
        assert_eq!(verdict, Verdict::Pass, "使用者明確解除繼承後放行");
    }

    #[test]
    fn global_switch_disables_inheritance() {
        let wl = Whitelist {
            inherit_root_allowlist: false,
            ..Whitelist::default()
        };
        let verdict = evaluate(&root(&[10234], None, false), &wl, "com.example.app", 10234);
        assert_eq!(verdict, Verdict::Pass);
    }

    #[test]
    fn unavailable_list_blocks_everything_not_confirmed() {
        let wl = Whitelist::default();
        let verdict = evaluate(&root(&[], None, true), &wl, "com.example.app", 10234);
        assert_eq!(verdict.reason(), Some("root_list_unavailable"));
        assert!(verdict.blocks());

        // 明確確認過的 App 仍可凍結（規格 L2 的「非明確由使用者確認」語意）。
        let mut wl = Whitelist::default();
        wl.apps.insert(
            "com.example.app".to_string(),
            WhitelistApp {
                allow_freeze_confirmed: true,
                ..Default::default()
            },
        );
        let verdict = evaluate(&root(&[], None, true), &wl, "com.example.app", 10234);
        assert_eq!(verdict, Verdict::Pass);
    }

    #[test]
    fn manager_is_hard_protected_even_without_inheritance() {
        let mut wl = Whitelist::default();
        wl.set_root_inherit("com.example.manager", false, 1)
            .expect("設定");
        let root = root(&[], Some("com.example.manager"), false);
        let verdict = evaluate(&root, &wl, "com.example.manager", 10241);
        assert_eq!(verdict.reason(), Some("root_manager"));
        assert!(verdict.blocks(), "管理器即使解除繼承也不可凍結");
    }

    #[test]
    fn manager_uid_alias_is_protected() {
        let wl = Whitelist::default();
        let root = root(&[], Some("com.example.manager"), false);
        // 包名不同但 uid 相同（共享 UID 的管理器變體）。
        let verdict = evaluate(&root, &wl, "com.example.manager.alias", 10241);
        assert_eq!(verdict.reason(), Some("root_manager_uid"));
    }

    #[test]
    fn no_root_framework_passes() {
        let wl = Whitelist::default();
        let state = RootState::none();
        assert_eq!(
            evaluate(&state, &wl, "com.example.app", 10234),
            Verdict::Pass,
            "沒有 root 框架時 L2 不介入"
        );
    }

    #[test]
    fn multi_user_grant_matches_same_app() {
        // 授權記錄的是 user 0 的 uid；工作資料夾（user 10）的同一 App 也要保護。
        let wl = Whitelist::default();
        let verdict = evaluate(
            &root(&[10234], None, false),
            &wl,
            "com.example.app",
            1_010_234,
        );
        assert_eq!(verdict.reason(), Some("root_allowlist"));
    }
}
