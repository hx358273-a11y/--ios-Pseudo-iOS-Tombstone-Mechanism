//! 七層過濾器骨架（契約 §4.8、§7）。
//!
//! 本批只實作 L1（系統／核心）與 L2（root 白名單），L3~L7 在後續批次接上。
//! 為了避免「還沒接完就被誤用」，[`FilterChain::is_complete`] 在 L3~L7 實作完成前
//! 一律回 `false`，daemon 必須據此拒絕進入 `active` 模式（fail-closed）。
//!
//! 設計原則：過濾器**不做 I/O**。所有需要的資料（套件索引、白名單、root 狀態、
//! L5 快照、系統凍結事實）都由 [`DecisionCtx`] 帶進來，因此每一層都能用假資料
//! 在電腦上完整測試（契約 §4.1）。

pub mod l1_system;
pub mod l2_root;
pub mod l3_user;
pub mod l4_foreground;
pub mod l5_active;
pub mod l5_collector;
pub mod l6_grace;
pub mod l7_coexist;

use crate::config::{ProtectedCore, Whitelist};
use crate::model::{AppSnapshot, ExemptReason, Layer, Verdict};
use crate::pkg::PkgIndex;
use crate::rootmgr::RootState;

pub use l1_system::L1System;
pub use l2_root::L2Root;
pub use l3_user::L3User;
pub use l4_foreground::L4Foreground;
pub use l5_active::L5Active;
pub use l6_grace::L6Grace;
pub use l7_coexist::L7Coexist;

/// L5（活動中行為）的快照。
///
/// 由 collector 執行緒非同步產生（契約 D25）；決策端只讀，不 spawn。
/// `available = false` 代表 collector 從未成功取樣 → 依 I2 視為命中。
#[derive(Debug, Clone, Default)]
pub struct L5Snapshot {
    /// 取樣時間（`mono_ms`）。
    pub taken_ts_ms: u64,
    /// `(uid, 原因)`；同一個 uid 可能有多個原因，取第一個即可。
    pub facts: Vec<(u32, ExemptReason)>,
    /// 是否至少成功取樣過一次。
    pub available: bool,
}

impl L5Snapshot {
    /// 從未取樣（保守）。
    pub fn unavailable() -> Self {
        L5Snapshot::default()
    }

    /// 是否新鮮（超過 `stale_ms` 即視為不可用）。
    pub fn is_fresh(&self, now_ms: u64, stale_ms: u64) -> bool {
        self.available && now_ms.saturating_sub(self.taken_ts_ms) <= stale_ms
    }

    /// 該 uid 的豁免原因。
    ///
    /// 通話中（`mCallState != 0`）是全域狀態：collector 用 `u32::MAX` 當哨兵，
    /// 任何 App 都要被豁免（契約 L5「通話中」）。
    pub fn reason_for(&self, uid: u32) -> Option<ExemptReason> {
        if self.facts.iter().any(|(u, reason)| {
            *u == crate::filter::l5_collector::GLOBAL_CALL_UID
                && *reason == ExemptReason::CallActive
        }) {
            return Some(ExemptReason::CallActive);
        }
        let aid = crate::model::app_id(uid);
        self.facts
            .iter()
            .find(|(u, _)| crate::model::app_id(*u) == aid)
            .map(|(_, reason)| *reason)
    }
}

/// 系統／OEM 凍結器的事實（L7 用；由 probe 與 cgroup 掃描填入）。
#[derive(Debug, Clone, Default)]
pub struct SysFacts {
    /// 已被系統凍結（`cgroup.events` 的 `frozen 1`）且不在我方 state 的 pid。
    pub system_frozen_pids: Vec<i32>,
    /// 系統的 cached apps freezer 是否啟用。
    pub framework_freezer_enabled: bool,
    /// 是否命中 OEM 凍結機制線索。
    pub oem_freezer_hint: bool,
}

impl SysFacts {
    /// 空事實（尚未 probe）。
    pub fn empty() -> Self {
        SysFacts::default()
    }

    /// 該 pid 是否被系統凍結。
    pub fn is_system_frozen(&self, pid: i32) -> bool {
        self.system_frozen_pids.contains(&pid)
    }
}

/// 決策上下文：一次評估需要的全部輸入。
pub struct DecisionCtx<'a> {
    pub app: &'a AppSnapshot,
    /// 目前時間（毫秒）。
    pub now_ms: u64,
    pub pkg: &'a PkgIndex,
    pub whitelist: &'a Whitelist,
    pub core: &'a ProtectedCore,
    pub root: &'a RootState,
    pub l5: &'a L5Snapshot,
    pub sys: &'a SysFacts,
    /// 寬限期設定（毫秒）。
    pub grace_ms: u64,
    /// 寬限期起算時間（adj 首次全部 ≥ 900 的時刻；由 daemon 維護）。
    pub grace_started_ms: Option<u64>,
    /// 解凍後的再進入冷卻結束時間。
    pub cooldown_until_ms: Option<u64>,
    /// L5 快照的過期門檻（`settings.l5.stale_ms`）。
    pub l5_stale_ms: u64,
    /// 智慧豁免設定（L5 逐項開關）。
    pub smart_exemption: &'a crate::config::SmartExemption,
}

impl DecisionCtx<'_> {
    /// 該 App 的 uid。
    pub fn uid(&self) -> u32 {
        self.app.key.uid
    }

    /// 該 App 的套件名。
    pub fn package(&self) -> &str {
        &self.app.key.package
    }
}

/// 過濾器介面。
pub trait Filter {
    fn layer(&self) -> Layer;
    fn evaluate(&self, ctx: &DecisionCtx) -> Verdict;
}

/// 過濾器鏈。
pub struct FilterChain {
    l1: L1System,
    l2: L2Root,
    l3: L3User,
    l4: L4Foreground,
    l5: L5Active,
    l6: L6Grace,
    l7: L7Coexist,
}

impl FilterChain {
    /// 建立鏈；`core` 會在 L1 內保存一份（清單很小，且唯讀）。
    pub fn new(core: &ProtectedCore) -> Self {
        FilterChain {
            l1: L1System::new(core.clone()),
            l2: L2Root::new(),
            l3: L3User::new(),
            l4: L4Foreground::new(),
            l5: L5Active::new(),
            l6: L6Grace::new(),
            l7: L7Coexist::new(),
        }
    }

    /// 前置關卡：L1 → L2（第一個命中即回傳）。
    pub fn pre_gate(&self, ctx: &DecisionCtx) -> Verdict {
        for verdict in [self.l1.evaluate(ctx), self.l2.evaluate(ctx)] {
            if verdict.blocks() {
                return verdict;
            }
        }
        Verdict::Pass
    }

    /// 狀態關卡：L3（使用者白名單）→ L4（前台／可感知）。
    pub fn state_gate(&self, ctx: &DecisionCtx) -> Verdict {
        for verdict in [self.l3.evaluate(ctx), self.l4.evaluate(ctx)] {
            if verdict.blocks() {
                return verdict;
            }
        }
        Verdict::Pass
    }

    /// 寬限期關卡：L6。
    pub fn grace_gate(&self, ctx: &DecisionCtx) -> Verdict {
        self.l6.evaluate(ctx)
    }

    /// 凍結前必須全部通過的關卡，**依 D2 的執行順序**：
    /// L1 → L2 → L3 → L4 → L6（L5／L7 尚未接上）。
    ///
    /// 注意：L4／L6 的 `Hit` 不是「受保護」，而是「現在還不能凍結」；
    /// 呼叫端必須依 `Verdict::layer()` 決定要落到哪個狀態
    /// （`foreground`／`running_bg`／`grace_countdown`），不可一律當成 `protected_*`。
    pub fn gate_before_freeze(&self, ctx: &DecisionCtx) -> Verdict {
        for verdict in [
            self.pre_gate(ctx),
            self.state_gate(ctx),
            self.grace_gate(ctx),
            self.l5.evaluate(ctx),
            self.l7.evaluate(ctx),
        ] {
            if verdict.blocks() {
                return verdict;
            }
        }
        Verdict::Pass
    }

    /// L1~L7 是否全部接上。**未完成前 daemon 不得進入 active 模式。**
    pub fn is_complete(&self) -> bool {
        self.pending_layers().is_empty()
    }

    /// 尚未實作的層（給 UI／probe 顯示「模擬模式的原因」）。
    pub fn pending_layers(&self) -> &'static [Layer] {
        // L1~L7 全部接上（第 6 批完成）。
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l5_snapshot_freshness_and_lookup() {
        let mut snap = L5Snapshot::unavailable();
        assert!(!snap.is_fresh(1_000, 2_000), "從未取樣一律不新鮮");
        assert!(snap.reason_for(10234).is_none());

        snap.available = true;
        snap.taken_ts_ms = 1_000;
        snap.facts.push((10234, ExemptReason::AudioActive));
        assert!(snap.is_fresh(2_000, 2_000));
        assert!(!snap.is_fresh(4_000, 2_000), "超過 stale_ms 即不可用");
        assert_eq!(snap.reason_for(10234), Some(ExemptReason::AudioActive));
        // 跨使用者（user 10）也要能命中同一個 app_id。
        assert_eq!(snap.reason_for(1_010_234), Some(ExemptReason::AudioActive));
        assert!(snap.reason_for(10235).is_none());
    }

    #[test]
    fn sys_facts_lookup() {
        let mut facts = SysFacts::empty();
        assert!(!facts.is_system_frozen(1));
        facts.system_frozen_pids.push(1);
        assert!(facts.is_system_frozen(1));
        assert!(!facts.is_system_frozen(2));
    }

    #[test]
    fn chain_is_complete_after_batch_six() {
        let chain = FilterChain::new(&ProtectedCore::builtin());
        assert!(chain.is_complete(), "L1~L7 全部接上後必須回報完整");
        assert!(chain.pending_layers().is_empty());
    }
}
