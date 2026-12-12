//! L5【活動中行為豁免】。
//!
//! 只讀 [`L5Snapshot`]（由 collector 非同步取樣，契約 D25），**不做任何 I/O**。
//!
//! 兩個 fail-closed 規則：
//! 1. 總開關 `smart_exemption.enabled = false` → 整層不啟用（回 `Pass`）。
//! 2. 快照不存在或過期（`> l5.stale_ms`）→ 回 `Unknown`（視為命中，不凍結）。
//!
//! 「快照過期就整層不放行」是刻意的：寧可少凍結一個 App，也不要在
//! 音樂播放／通話／下載中把 App 凍結。
//!
//! 契約對照：L5、§7.4、D26。

use crate::filter::{DecisionCtx, Filter};
use crate::model::{Layer, Verdict};

/// L5 過濾器（無狀態）。
#[derive(Debug, Default, Clone, Copy)]
pub struct L5Active;

impl L5Active {
    pub fn new() -> Self {
        L5Active
    }

    fn hit(reason: &'static str) -> Verdict {
        Verdict::Hit {
            layer: Layer::L5Active,
            reason,
        }
    }
}

impl Filter for L5Active {
    fn layer(&self) -> Layer {
        Layer::L5Active
    }

    fn evaluate(&self, ctx: &DecisionCtx) -> Verdict {
        // 總開關關閉 → 不做任何豁免判斷。
        if !ctx.smart_exemption.enabled {
            return Verdict::Pass;
        }
        // 快照過期／從未取樣 → 不可冒險。
        if !ctx.l5.is_fresh(ctx.now_ms, ctx.l5_stale_ms) {
            return Verdict::Unknown {
                layer: Layer::L5Active,
            };
        }
        match ctx.l5.reason_for(ctx.uid()) {
            Some(reason) if ctx.smart_exemption.allows(reason) => Self::hit(reason.as_str()),
            _ => Verdict::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProtectedCore, SmartExemption, Whitelist};
    use crate::filter::{L5Snapshot, SysFacts};
    use crate::model::{AppKey, AppSnapshot, ExemptReason, ProcInfo};
    use crate::pkg::PkgIndex;
    use crate::rootmgr::RootState;

    const LIST: &str = "com.example.app 10234 0 /data/user/0/com.example.app default 3003\n";

    fn snapshot() -> AppSnapshot {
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

    fn evaluate(snapshot_data: &L5Snapshot, now_ms: u64, smart: &SmartExemption) -> Verdict {
        let core = ProtectedCore::builtin();
        let wl = Whitelist::default();
        let idx = PkgIndex::build(LIST, &[], 0, true);
        let root = RootState::none();
        let sys = SysFacts::empty();
        let app = snapshot();
        let ctx = DecisionCtx {
            app: &app,
            now_ms,
            pkg: &idx,
            whitelist: &wl,
            core: &core,
            root: &root,
            l5: snapshot_data,
            sys: &sys,
            grace_ms: 10_000,
            grace_started_ms: None,
            cooldown_until_ms: None,
            l5_stale_ms: 6_000,
            smart_exemption: smart,
        };
        L5Active::new().evaluate(&ctx)
    }

    fn fresh(facts: Vec<(u32, ExemptReason)>, now_ms: u64) -> L5Snapshot {
        L5Snapshot {
            taken_ts_ms: now_ms,
            facts,
            available: true,
        }
    }

    #[test]
    fn fresh_snapshot_with_audio_blocks() {
        let smart = SmartExemption::default();
        let snap = fresh(vec![(10234, ExemptReason::AudioActive)], 1_000);
        let verdict = evaluate(&snap, 2_000, &smart);
        assert_eq!(verdict.reason(), Some("audio_active"));
        assert!(verdict.blocks());
    }

    #[test]
    fn stale_snapshot_is_unknown() {
        let smart = SmartExemption::default();
        let snap = fresh(vec![], 1_000);
        // 1_000 + 6_000 < 8_000 → 過期。
        assert_eq!(
            evaluate(&snap, 8_000, &smart),
            Verdict::Unknown {
                layer: Layer::L5Active
            }
        );
        // 從未取樣也是 Unknown。
        assert_eq!(
            evaluate(&L5Snapshot::unavailable(), 2_000, &smart),
            Verdict::Unknown {
                layer: Layer::L5Active
            }
        );
    }

    #[test]
    fn master_switch_off_disables_layer() {
        let smart = SmartExemption {
            enabled: false,
            ..SmartExemption::default()
        };
        let snap = fresh(vec![(10234, ExemptReason::AudioActive)], 1_000);
        assert_eq!(evaluate(&snap, 2_000, &smart), Verdict::Pass);
        // 關閉後快照過期也不影響（不再使用快照）。
        assert_eq!(
            evaluate(&L5Snapshot::unavailable(), 99_000, &smart),
            Verdict::Pass
        );
    }

    #[test]
    fn per_item_switch_respected() {
        let smart = SmartExemption {
            audio_playing: false,
            ..SmartExemption::default()
        };
        let snap = fresh(vec![(10234, ExemptReason::AudioActive)], 1_000);
        assert_eq!(
            evaluate(&snap, 2_000, &smart),
            Verdict::Pass,
            "使用者關閉該子項後應放行"
        );

        // 其他子項仍生效。
        let smart = SmartExemption {
            audio_playing: false,
            ..SmartExemption::default()
        };
        let snap = fresh(vec![(10234, ExemptReason::WakelockHeld)], 1_000);
        assert_eq!(
            evaluate(&snap, 2_000, &smart).reason(),
            Some("wakelock_held")
        );
    }

    #[test]
    fn uid_of_other_app_does_not_block() {
        let smart = SmartExemption::default();
        let snap = fresh(vec![(10235, ExemptReason::AudioActive)], 1_000);
        assert_eq!(evaluate(&snap, 2_000, &smart), Verdict::Pass);
    }

    #[test]
    fn always_on_reasons_ignore_toggles() {
        let smart = SmartExemption {
            audio_playing: false,
            media_session: false,
            call_active: false,
            camera_or_mic: false,
            overlay_or_pip: false,
            wakelock_held: false,
            download_active: false,
            bound_service: false,
            accessibility_service: false,
            notification_listener: false,
            device_admin: false,
            vpn_active: false,
            fg_service_with_notification: false,
            enabled: true,
        };
        for reason in [
            ExemptReason::ImeActive,
            ExemptReason::Wallpaper,
            ExemptReason::AppWidgetHost,
        ] {
            let snap = fresh(vec![(10234, reason)], 1_000);
            assert_eq!(
                evaluate(&snap, 2_000, &smart).reason(),
                Some(reason.as_str()),
                "{reason:?} 應固定生效"
            );
        }
    }
}
