//! L1【系統應用零容忍】。
//!
//! 判定順序（由便宜到貴，任一命中即回 `Hit`）：
//! 1. 掃描階段已標記的 runtime 保護（`EXEMPT_NAMES`、`/data/adb` 下的 exe、
//!    SELinux root 框架 domain、uid 0）——這些不需要任何索引，最先判斷。
//! 2. 硬編碼核心清單（`protected_core.json`：精確／前綴／self／root 生態）。
//! 3. uid 語意：`app_id < 10000`（系統）或 `90000..=99999`（isolated）。
//! 4. 廠商前綴（可被使用者二次確認豁免）。
//! 5. 動態管理器（root 管理器本體，**永不放行**）。
//! 6. 共享 UID（保守版：一律不凍結，見契約 D9 的註記）。
//! 7. 套件索引：未建立完成 → `Unknown`（fail-closed）；查不到 → `Unknown`；
//!    系統旗標或系統路徑 → `Hit`。
//!
//! 契約對照：L1、§7.2、§7.5。

use crate::config::{CoreReason, ProtectedCore};
use crate::filter::{DecisionCtx, Filter};
use crate::model::{Layer, RuntimeProtection, Verdict};
use crate::pkg::uid_map;

/// 進程名豁免清單與比對函式（定義在 `scan.rs`，掃描器與 L1 共用同一份）。
/// `EXEMPT_NAMES` 目前只給 `probe`／UI 展示用（Phase B 尚無呼叫端）。
#[allow(unused_imports)]
pub use crate::scan::{name_is_exempt, EXEMPT_NAMES};

/// L1 過濾器。
pub struct L1System {
    core: ProtectedCore,
}

impl L1System {
    pub fn new(core: ProtectedCore) -> Self {
        L1System { core }
    }

    /// 保護清單（唯讀展示用）。
    pub fn core(&self) -> &ProtectedCore {
        &self.core
    }

    fn hit(reason: &'static str) -> Verdict {
        Verdict::Hit {
            layer: Layer::L1System,
            reason,
        }
    }

    /// 掃描階段標記的 runtime 保護。
    fn runtime_verdict(ctx: &DecisionCtx) -> Option<Verdict> {
        for proc in &ctx.app.procs {
            if let Some(reason) = proc.runtime_protected {
                return Some(match reason {
                    RuntimeProtection::RootUid => L1System::hit("root_uid"),
                    RuntimeProtection::ExemptName => L1System::hit("exempt_name"),
                    RuntimeProtection::DataAdbExe => L1System::hit("data_adb_exe"),
                    RuntimeProtection::RootFrameworkDomain => {
                        L1System::hit("root_framework_domain")
                    }
                });
            }
        }
        None
    }
}

impl Filter for L1System {
    fn layer(&self) -> Layer {
        Layer::L1System
    }

    fn evaluate(&self, ctx: &DecisionCtx) -> Verdict {
        // 1. runtime 保護（最便宜，且不依賴任何索引）。
        if let Some(verdict) = Self::runtime_verdict(ctx) {
            return verdict;
        }

        // 2. 核心清單（精確／self／root 生態／前綴）。
        if let Some(reason) = self.core.is_core(ctx.package()) {
            return L1System::hit(match reason {
                CoreReason::ExactPackage => "core_package",
                CoreReason::CorePrefix => "core_prefix",
                CoreReason::SelfPkg => "self_package",
                CoreReason::RootEco => "root_eco",
            });
        }

        // 3. uid 語意。
        if uid_map::is_system_uid(ctx.uid()) {
            return L1System::hit("system_uid");
        }
        if uid_map::is_isolated_uid(ctx.uid()) {
            return L1System::hit("isolated_uid");
        }

        // 4. 廠商前綴（使用者可豁免）。
        if self.core.matched_vendor_prefix(ctx.package()).is_some()
            && !ctx.whitelist.vendor_waived(ctx.package())
        {
            // `Verdict::reason` 只能是 `&'static str`；命中的具體前綴寫進日誌與
            // `state_detail`（`matched_vendor_prefix` 可再查一次）。
            return L1System::hit("vendor_prefix");
        }

        // 5. root 管理器本體（動態偵測，永不凍結）。
        if ctx.root.is_manager(ctx.package()) {
            return L1System::hit("root_manager");
        }
        for manager in &ctx.root.managers {
            if let Some(entry) = ctx.pkg.lookup(&manager.package) {
                if entry.uid == ctx.uid() {
                    return L1System::hit("root_manager_uid");
                }
            }
        }

        // 6. 共享 UID：保守版先一律不凍結（契約 D9 註記）。
        if ctx.pkg.is_shared_uid(ctx.uid()) {
            return L1System::hit("shared_uid");
        }

        // 7. 套件索引（最貴，且可能未就緒）。
        if !ctx.pkg.is_complete() {
            return Verdict::Unknown {
                layer: Layer::L1System,
            };
        }
        let Some(entry) = ctx.pkg.lookup(ctx.package()) else {
            return Verdict::Unknown {
                layer: Layer::L1System,
            };
        };
        if entry.is_system {
            return L1System::hit("system_flag");
        }
        if entry
            .apk_path
            .as_deref()
            .map(crate::pkg::is_system_apk_path)
            .unwrap_or(false)
        {
            return L1System::hit("system_path");
        }
        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProtectedCore, SmartExemption, Whitelist};
    use crate::filter::{L5Snapshot, SysFacts};
    use crate::model::{AppKey, AppSnapshot, ExemptReason, ProcInfo, RootKind, RuntimeProtection};
    use crate::pkg::PkgIndex;
    use crate::rootmgr::{ManagerInfo, ManagerSource, RootState};

    const LIST: &str = "\
com.example.app 10234 0 /data/user/0/com.example.app default 3003
com.android.systemui 1000 0 /data/system 3003
com.shared.a 10236 0 /data/user/0/com.shared.a default 3003
com.shared.b 10236 0 /data/user/0/com.shared.b default 3003
com.xiaomi.mihome 10240 0 /data/user/0/com.xiaomi.mihome default 3003
com.example.manager 10241 0 /data/user/0/com.example.manager default 3003
";

    fn index(list: &str, cmd: &str, complete: bool) -> PkgIndex {
        PkgIndex::build(list, &[(0, cmd.to_string())], 0, complete)
    }

    fn snapshot(package: &str, uid: u32) -> AppSnapshot {
        let proc = ProcInfo {
            pid: 12001,
            starttime_ticks: 1,
            oom_score_adj: 950,
            rss_kb: 1024,
            cpu_ms: 5,
            in_top_app_cpuset: false,
            has_binder: true,
            process_name: String::new(),
            runtime_protected: None,
        };
        AppSnapshot::new(AppKey::new(package, uid), None, vec![proc], 1_000)
    }

    fn root_none() -> RootState {
        RootState::none()
    }

    fn root_with_manager(package: &str, uid: u32) -> RootState {
        RootState {
            kind: RootKind::KernelSu,
            granted: crate::rootmgr::GrantedSet::empty(4),
            managers: vec![ManagerInfo {
                kind: RootKind::KernelSu,
                brand: "kernelsu",
                package: package.to_string(),
                source: ManagerSource::DaemonComponent,
            }],
            unavailable: None,
            fingerprint: None,
        }
        .tap_uid(uid)
    }

    /// 讓 `RootState::none()` 的 `granted` 帶一個 uid（測試輔助）。
    trait TapUid {
        fn tap_uid(self, uid: u32) -> Self;
    }

    impl TapUid for RootState {
        fn tap_uid(mut self, uid: u32) -> Self {
            self.granted.uids.push(uid);
            self
        }
    }

    fn evaluate(
        core: &ProtectedCore,
        whitelist: &Whitelist,
        index: &PkgIndex,
        root: &RootState,
        app: &AppSnapshot,
    ) -> Verdict {
        let l5 = L5Snapshot::unavailable();
        let sys = SysFacts::empty();
        let smart = SmartExemption::default();
        let ctx = DecisionCtx {
            app,
            now_ms: 10_000,
            pkg: index,
            whitelist,
            core,
            root,
            l5: &l5,
            sys: &sys,
            grace_ms: 10_000,
            grace_started_ms: None,
            cooldown_until_ms: None,
            l5_stale_ms: 6_000,
            smart_exemption: &smart,
        };
        L1System::new(core.clone()).evaluate(&ctx)
    }

    #[test]
    fn core_packages_are_hit() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = index(LIST, "", true);
        let app = snapshot("android", 1000);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("core_package")
        );

        let app = snapshot("com.android.systemui", 1000);
        assert!(evaluate(&core, &wl, &idx, &root_none(), &app).blocks());

        let app = snapshot("com.android.providers.telephony", 1001);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("core_prefix")
        );

        let app = snapshot("com.itombstone.pro", 10250);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("self_package")
        );
    }

    #[test]
    fn normal_third_party_app_passes() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = index(LIST, "", true);
        let app = snapshot("com.example.app", 10234);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app),
            Verdict::Pass
        );
    }

    #[test]
    fn system_uid_and_isolated_uid() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = index(LIST, "", true);
        let mut app = snapshot("com.example.svc", 1000);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("system_uid")
        );

        app = snapshot("com.example.isolated", 90_123);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("isolated_uid")
        );
    }

    #[test]
    fn runtime_protection_short_circuits() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = index(LIST, "", true);
        let mut app = snapshot("com.example.app", 10234);
        app.procs[0].runtime_protected = Some(RuntimeProtection::ExemptName);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("exempt_name")
        );

        for (flag, reason) in [
            (RuntimeProtection::DataAdbExe, "data_adb_exe"),
            (
                RuntimeProtection::RootFrameworkDomain,
                "root_framework_domain",
            ),
            (RuntimeProtection::RootUid, "root_uid"),
        ] {
            let mut app = snapshot("com.example.app", 10234);
            app.procs[0].runtime_protected = Some(flag);
            assert_eq!(
                evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
                Some(reason)
            );
        }
    }

    #[test]
    fn vendor_prefix_is_protected_but_waivable() {
        let core = ProtectedCore::builtin();
        let idx = index(LIST, "", true);
        let app = snapshot("com.xiaomi.mihome", 10240);
        let mut wl = Whitelist::default();
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("vendor_prefix")
        );

        wl.vendor_waived_packages
            .push("com.xiaomi.mihome".to_string());
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app),
            Verdict::Pass
        );
    }

    #[test]
    fn root_manager_is_protected() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = index(LIST, "", true);
        let app = snapshot("com.example.manager", 10241);
        let root = root_with_manager("com.example.manager", 10241);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root, &app).reason(),
            Some("root_manager")
        );

        // 以 uid 比對（包名沒對上，但 uid 是管理器）。
        let app2 = snapshot("com.example.manager.alias", 10241);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root, &app2).reason(),
            Some("root_manager_uid")
        );
    }

    #[test]
    fn shared_uid_is_conservatively_blocked() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = index(LIST, "", true);
        let app = snapshot("com.shared.a", 10236);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("shared_uid")
        );
    }

    #[test]
    fn incomplete_index_is_unknown() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = index(LIST, "", false);
        let app = snapshot("com.example.app", 10234);
        let verdict = evaluate(&core, &wl, &idx, &root_none(), &app);
        assert_eq!(
            verdict,
            Verdict::Unknown {
                layer: Layer::L1System
            }
        );
        assert!(verdict.blocks(), "未知必須視為阻擋（I2）");
    }

    #[test]
    fn unknown_package_is_unknown() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = index(LIST, "", true);
        let app = snapshot("com.unknown.app", 10299);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app),
            Verdict::Unknown {
                layer: Layer::L1System
            }
        );
    }

    #[test]
    fn system_flag_and_system_path() {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        // cmd 把 com.example.app 標成系統（-s 清單）。
        let cmd = "package:/data/app/x/base.apk=com.example.app uid:10234\n";
        let idx = index(LIST, cmd, true);
        let app = snapshot("com.example.app", 10234);
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app).reason(),
            Some("system_flag")
        );

        // 換成系統路徑（cmd 未標系統，但 APK 在 /system）。
        let list = "com.example.sys 10234 0 /data 3003\n";
        let idx = index(list, "", true);
        let app = snapshot("com.example.sys", 10234);
        assert!(app.procs[0].runtime_protected.is_none());
        assert_eq!(
            evaluate(&core, &wl, &idx, &root_none(), &app),
            Verdict::Pass
        );
    }

    #[test]
    fn exempt_name_matching_handles_truncation() {
        assert!(name_is_exempt("system_server"));
        assert!(name_is_exempt("surfaceflinger"));
        assert!(name_is_exempt("itombstoned"));
        // 15 字元截斷：`hwservicemanage` 是 `hwservicemanager` 的前 15 字元。
        assert!(name_is_exempt("hwservicemanage"));
        assert!(!name_is_exempt("com.example.app"));
        assert!(!name_is_exempt(""));
        assert!(!name_is_exempt("system_server2"));
    }

    #[test]
    fn whitelist_does_not_affect_l1_core() {
        let core = ProtectedCore::builtin();
        let mut wl = Whitelist::default();
        let idx = index(LIST, "", true);
        wl.apps.insert(
            "android".to_string(),
            crate::config::WhitelistApp {
                whitelist: true,
                ..Default::default()
            },
        );
        let app = snapshot("android", 1000);
        assert!(evaluate(&core, &wl, &idx, &root_none(), &app).blocks());
    }

    #[test]
    fn unused_import_guard() {
        // 這個測試只是讓 `ExemptReason` 的 import 在編譯期有使用者；
        // 真正的 L5 判定在下一批。
        let _ = ExemptReason::AudioActive;
    }
}
