//! 極速喚醒觸發器（T1／T2／T3）——契約 §4.5。
//!
//! 目標：使用者點圖示到進程真正跑起來之間，盡可能縮短「已凍結」的窗口。
//! 三條互補的訊號（任一命中即解凍，優先序見下）：
//!
//! | 觸發 | 來源 | 週期 | 語意 |
//! | --- | --- | --- | --- |
//! | T2 sync | `BINDER_GET_FROZEN_INFO.sync_recv` | 50ms | 有人在等這個 App 回應 → **最緊急** |
//! | T3 | top-app cpuset | 50ms | AMS 已把它放進前台集合 |
//! | T1 | `/proc/<pid>/oom_score_adj < 900` | 50ms | adj 正在下降（AMS 提升中） |
//! | T2 async | `async_recv` | 50ms | 收到廣播／oneway → 可暫時喚醒 N 秒 |
//!
//! 優先序：`T2 sync > T3 > T1 > T2 async`。理由：同步交易會讓呼叫方卡住
//! （甚至 system_server），非同步只是「有東西想通知它」。
//!
//! 輪詢成本（契約 §15）：凍結集合非空時 50ms、空時退回 1000ms；
//! 每次 tick 對每個 pid 只做「讀一個小檔案 + 一次 ioctl + 一次集合查詢」。

pub mod binder_events;
pub mod foreground;
pub mod oom_adj;

use crate::freezer::Binder;
use crate::model::{AppKey, FrozenStateFile, WakeEvent, WakeReason};
use crate::scan::ProcFs;

/// 監視目標：一個已凍結的進程。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchTarget {
    pub app: AppKey,
    pub pid: i32,
    pub starttime_ticks: u64,
}

/// 目前需要監視的進程集合。
#[derive(Debug, Default, Clone)]
pub struct WatchSet {
    targets: Vec<WatchTarget>,
}

impl WatchSet {
    pub fn new() -> Self {
        WatchSet::default()
    }

    /// 由 `frozen.state` 重建（daemon 啟動與每次狀態變更後呼叫）。
    pub fn from_frozen(file: &FrozenStateFile) -> Self {
        let mut set = WatchSet::new();
        set.rebuild(file);
        set
    }

    /// 重建（原地替換，避免呼叫端拿到半新半舊的集合）。
    pub fn rebuild(&mut self, file: &FrozenStateFile) {
        self.targets.clear();
        for entry in &file.entries {
            for proc in &entry.procs {
                if proc.cgroup_frozen || proc.sigstop {
                    self.targets.push(WatchTarget {
                        app: AppKey::new(entry.package.clone(), entry.uid),
                        pid: proc.pid,
                        starttime_ticks: proc.starttime_ticks,
                    });
                }
            }
        }
        self.targets.sort_by_key(|target| target.pid);
        self.targets.dedup_by_key(|target| target.pid);
    }

    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    pub fn len(&self) -> usize {
        self.targets.len()
    }

    pub fn targets(&self) -> &[WatchTarget] {
        &self.targets
    }

    /// 移除一個 pid（解凍或進程消失後）。
    pub fn remove_pid(&mut self, pid: i32) {
        self.targets.retain(|target| target.pid != pid);
    }

    /// 這一輪應該多久醒一次（集合空 → 低頻）。
    pub fn interval_ms(&self, cfg: &WatchConfig) -> u32 {
        if self.is_empty() {
            cfg.idle_poll_ms
        } else {
            cfg.frozen_poll_ms
        }
    }
}

/// 輪詢設定（來自 `settings.polling`）。
#[derive(Debug, Clone, Copy)]
pub struct WatchConfig {
    pub frozen_poll_ms: u32,
    pub idle_poll_ms: u32,
}

impl Default for WatchConfig {
    fn default() -> Self {
        WatchConfig {
            frozen_poll_ms: 50,
            idle_poll_ms: 1_000,
        }
    }
}

/// 這一輪的輸入來源（全部可注入）。
pub struct WatchSources<'a> {
    pub procfs: &'a dyn ProcFs,
    pub binder: &'a Binder,
    /// 由上層掃描提供（top-app cpuset 的 pid 集合），避免重複讀檔。
    pub top_app: &'a [i32],
}

/// 一次 tick 的判定結果（測試與日誌用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    T1AdjDrop,
    T2Sync,
    T2Async,
    T3TopApp,
}

impl Trigger {
    pub fn reason(self) -> WakeReason {
        match self {
            Trigger::T1AdjDrop => WakeReason::T1AdjDrop,
            Trigger::T2Sync => WakeReason::T2SyncRecv,
            Trigger::T2Async => WakeReason::T2AsyncRecv,
            Trigger::T3TopApp => WakeReason::T3TopApp,
        }
    }

    /// 優先序：Sync(3) > TopApp(2) > AdjDrop(1) > Async(0)。
    pub fn priority(self) -> u8 {
        match self {
            Trigger::T2Sync => 3,
            Trigger::T3TopApp => 2,
            Trigger::T1AdjDrop => 1,
            Trigger::T2Async => 0,
        }
    }
}

/// 對單一目標判斷是否該喚醒。
///
/// 回傳 `None` 代表「這一輪沒有訊號或無法判斷」；`dead = true` 代表進程已消失。
pub fn evaluate(target: &WatchTarget, src: &WatchSources, dead: &mut bool) -> Option<Trigger> {
    let adj = match oom_adj::read_oom_score_adj(src.procfs, target.pid) {
        Ok(Some(value)) => Some(value),
        Ok(None) => {
            *dead = true;
            return None;
        }
        // 讀取失敗（權限／競態）：本輪不判斷 T1，但也不把進程當成死的。
        Err(_) => None,
    };
    let signal = binder_events::inspect(src.binder, target.pid)
        .ok()
        .flatten();
    let top = foreground::in_top_app(target.pid, src.top_app);

    let mut candidates: Vec<Trigger> = Vec::new();
    if signal == Some(binder_events::BinderSignal::Sync) {
        candidates.push(Trigger::T2Sync);
    }
    if top {
        candidates.push(Trigger::T3TopApp);
    }
    if adj.map(oom_adj::is_dropped).unwrap_or(false) {
        candidates.push(Trigger::T1AdjDrop);
    }
    if signal == Some(binder_events::BinderSignal::Async) {
        candidates.push(Trigger::T2Async);
    }
    candidates
        .into_iter()
        .max_by_key(|trigger| trigger.priority())
}

/// 一輪輪詢：回傳喚醒事件，並把已觸發／已消失的 pid 從集合移除。
pub fn tick(set: &mut WatchSet, src: &WatchSources, now_ms: u64) -> Vec<WakeEvent> {
    let mut events: Vec<WakeEvent> = Vec::new();
    let mut remove: Vec<i32> = Vec::new();

    for target in set.targets().to_vec() {
        let mut dead = false;
        if let Some(trigger) = evaluate(&target, src, &mut dead) {
            events.push(WakeEvent {
                app: target.app.clone(),
                pid: target.pid,
                reason: trigger.reason(),
                ts_ms: now_ms,
            });
            remove.push(target.pid);
            continue;
        }
        if dead {
            remove.push(target.pid);
        }
    }

    for pid in remove {
        set.remove_pid(pid);
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freezer::binder::{FakeBinder, FREEZE_PRIMARY, INFO_PRIMARY};
    use crate::model::{EngineKind, FrozenEntry, FrozenProc};
    use crate::scan::tests::FakeProcFs;

    const UID: u32 = 10234;

    fn binder(fake: &FakeBinder) -> Binder {
        Binder::new(
            Box::new(fake.clone()),
            FREEZE_PRIMARY,
            INFO_PRIMARY,
            "/dev/binder",
        )
    }

    fn frozen_state(pids: &[(i32, u64)]) -> FrozenStateFile {
        FrozenStateFile {
            schema_version: 2,
            boot_id: "boot".to_string(),
            written_ts_ms: 0,
            daemon_pid: 1,
            entries: vec![FrozenEntry {
                package: "com.example.app".to_string(),
                uid: UID,
                engine: EngineKind::CgroupV2Binder,
                frozen_ts_ms: 0,
                fingerprint: String::new(),
                procs: pids
                    .iter()
                    .map(|(pid, start)| FrozenProc {
                        pid: *pid,
                        starttime_ticks: *start,
                        binder_frozen: true,
                        cgroup_frozen: true,
                        sigstop: false,
                    })
                    .collect(),
                rss_kb: 0,
                cpu_ms_before: 0,
            }],
        }
    }

    fn sources<'a>(
        procfs: &'a FakeProcFs,
        binder_ref: &'a Binder,
        top: &'a [i32],
    ) -> WatchSources<'a> {
        WatchSources {
            procfs,
            binder: binder_ref,
            top_app: top,
        }
    }

    fn adj_file(pid: i32, value: i32) -> FakeProcFs {
        FakeProcFs::new().file(&format!("/proc/{pid}/oom_score_adj"), &format!("{value}\n"))
    }

    #[test]
    fn empty_set_uses_idle_interval() {
        let cfg = WatchConfig::default();
        let set = WatchSet::new();
        assert!(set.is_empty());
        assert_eq!(set.interval_ms(&cfg), 1_000);
        let set = WatchSet::from_frozen(&frozen_state(&[(12001, 1)]));
        assert_eq!(set.len(), 1);
        assert_eq!(set.interval_ms(&cfg), 50);
    }

    #[test]
    fn builds_targets_from_frozen_state() {
        let state = frozen_state(&[(12002, 2), (12001, 1)]);
        let set = WatchSet::from_frozen(&state);
        assert_eq!(set.len(), 2);
        assert_eq!(set.targets()[0].pid, 12001, "必須依 pid 排序");
        assert_eq!(set.targets()[0].starttime_ticks, 1);
        assert_eq!(set.targets()[0].app.package, "com.example.app");
    }

    #[test]
    fn t1_adj_drop_triggers() {
        let state = frozen_state(&[(12001, 1)]);
        let mut set = WatchSet::from_frozen(&state);
        let fake_binder = FakeBinder::new();
        let b = binder(&fake_binder);
        let procfs = adj_file(12001, 899);
        let src = sources(&procfs, &b, &[]);

        let events = tick(&mut set, &src, 1_000);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].reason, WakeReason::T1AdjDrop);
        assert_eq!(events[0].pid, 12001);
        assert_eq!(events[0].ts_ms, 1_000);
        assert!(set.is_empty(), "觸發後必須從集合移除");
    }

    #[test]
    fn t3_top_app_triggers_without_adj_drop() {
        let state = frozen_state(&[(12001, 1)]);
        let mut set = WatchSet::from_frozen(&state);
        let fake_binder = FakeBinder::new();
        let b = binder(&fake_binder);
        let procfs = adj_file(12001, 950);
        let top = [12001];
        let src = sources(&procfs, &b, &top);

        let events = tick(&mut set, &src, 0);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].reason, WakeReason::T3TopApp);
    }

    #[test]
    fn t2_sync_has_highest_priority() {
        let state = frozen_state(&[(12001, 1)]);
        let mut set = WatchSet::from_frozen(&state);
        let fake_binder = FakeBinder::new();
        fake_binder.set_status(12001, 1, 1);
        let b = binder(&fake_binder);
        let procfs = adj_file(12001, 950);
        let top = [12001];
        let src = sources(&procfs, &b, &top);

        let events = tick(&mut set, &src, 0);
        assert_eq!(events[0].reason, WakeReason::T2SyncRecv, "同步交易優先");
    }

    #[test]
    fn t2_async_only_when_nothing_else() {
        let state = frozen_state(&[(12001, 1)]);
        let mut set = WatchSet::from_frozen(&state);
        let fake_binder = FakeBinder::new();
        fake_binder.set_status(12001, 0, 1);
        let b = binder(&fake_binder);
        let procfs = adj_file(12001, 950);
        let src = sources(&procfs, &b, &[]);
        let events = tick(&mut set, &src, 0);
        assert_eq!(events[0].reason, WakeReason::T2AsyncRecv);

        // 同時有 adj 下降 → T1 優先於 async（async 只是「暫時喚醒」）。
        let mut set = WatchSet::from_frozen(&frozen_state(&[(12001, 1)]));
        let procfs2 = adj_file(12001, 500);
        let src2 = sources(&procfs2, &b, &[]);
        let events = tick(&mut set, &src2, 0);
        assert_eq!(events[0].reason, WakeReason::T1AdjDrop);
    }

    #[test]
    fn dead_process_is_removed_without_event() {
        let state = frozen_state(&[(12001, 1)]);
        let mut set = WatchSet::from_frozen(&state);
        let fake_binder = FakeBinder::new();
        let b = binder(&fake_binder);
        let procfs = FakeProcFs::new(); // 沒有 oom_score_adj
        let src = sources(&procfs, &b, &[]);
        let events = tick(&mut set, &src, 0);
        assert!(events.is_empty());
        assert!(set.is_empty(), "消失的進程要清掉，避免無限輪詢");
    }

    #[test]
    fn no_signal_keeps_watching() {
        let state = frozen_state(&[(12001, 1)]);
        let mut set = WatchSet::from_frozen(&state);
        let fake_binder = FakeBinder::new();
        let b = binder(&fake_binder);
        let procfs = adj_file(12001, 900);
        let src = sources(&procfs, &b, &[]);
        assert!(tick(&mut set, &src, 0).is_empty());
        assert_eq!(set.len(), 1, "沒有訊號要繼續監視");
        // 下一輪仍然要看得到。
        assert!(tick(&mut set, &src, 1).is_empty());
    }

    #[test]
    fn multiple_targets_emit_independent_events() {
        let state = frozen_state(&[(12001, 1), (12002, 2)]);
        let mut set = WatchSet::from_frozen(&state);
        let fake_binder = FakeBinder::new();
        fake_binder.set_status(12002, 1, 0);
        let b = binder(&fake_binder);
        let procfs = FakeProcFs::new()
            .file("/proc/12001/oom_score_adj", "100\n")
            .file("/proc/12002/oom_score_adj", "950\n");
        let src = sources(&procfs, &b, &[]);
        let events = tick(&mut set, &src, 7);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].pid, 12001);
        assert_eq!(events[0].reason, WakeReason::T1AdjDrop);
        assert_eq!(events[1].pid, 12002);
        assert_eq!(events[1].reason, WakeReason::T2SyncRecv);
        assert!(set.is_empty());
    }

    #[test]
    fn binder_error_does_not_trigger_or_kill() {
        let state = frozen_state(&[(12001, 1)]);
        let mut set = WatchSet::from_frozen(&state);
        let fake_binder = FakeBinder::new();
        fake_binder.fail_pid(12001, libc::EBADF);
        let b = binder(&fake_binder);
        let procfs = adj_file(12001, 950);
        let src = sources(&procfs, &b, &[]);
        assert!(tick(&mut set, &src, 0).is_empty());
        assert_eq!(set.len(), 1, "ioctl 失敗不可把進程當成死的");
    }

    #[test]
    fn trigger_priorities_are_ordered() {
        assert!(Trigger::T2Sync.priority() > Trigger::T3TopApp.priority());
        assert!(Trigger::T3TopApp.priority() > Trigger::T1AdjDrop.priority());
        assert!(Trigger::T1AdjDrop.priority() > Trigger::T2Async.priority());
        assert_eq!(Trigger::T1AdjDrop.reason(), WakeReason::T1AdjDrop);
    }
}
