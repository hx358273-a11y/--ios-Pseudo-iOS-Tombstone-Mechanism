//! daemon 核心：啟動救援、每輪 tick 的 FSM、凍結與喚醒的執行。
//!
//! 契約對照：§8（狀態機）、§8.3（tick 順序）、§9.2（凍結流程）、§9.3（解凍流程）、
//! 五（自癒）、D6（看門狗）、D7（啟動順序）、D15（paused 語意）。
//!
//! 這一層刻意**不**處理 IPC／thread／socket（那些是 `ipc.rs` 與 `main.rs`），
//! 也不直接讀 `/proc`（那是 `scan.rs`）。它只做「拿到快照與喚醒事件之後的決策與執行」，
//! 因此可以用假掃描結果、假引擎、假時鐘把整條 FSM 路徑測完。
//!
//! 重要的不變式：
//! - I5：`monitor_only` 下**永遠不呼叫** `engine.freeze()`（測試 `monitor_only_never_freezes`）。
//! - I6：真正凍結前**重跑一次**七層（`try_freeze` 內的第二評估）。
//! - I7：L4 要求全部進程 adj ≥ 900（在 `l4_foreground` 內）。
//! - D15：`paused` 不再發起新凍結；切換到 `paused` 時由呼叫端先 `unfreeze_all`。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{ProtectedCore, Settings, Whitelist};
use crate::error::{AppError, ErrorCode, Result};
use crate::filter::{DecisionCtx, FilterChain, L5Snapshot, SysFacts};
use crate::freezer::CgroupV2BinderEngine;
use crate::model::{
    AppRecord, AppSnapshot, AppState, EngineKind, FreezePlan, FreezeReport, FrozenEntry, Issue,
    Layer, Mode, ProtectionSource, RootKind, UnfreezeReport, Verdict, WakeEvent, WakeReason,
};
use crate::pkg::PkgIndex;
use crate::probe::ProbeReport;
use crate::rootmgr::RootState;
use crate::scan::ScanResult;
use crate::state::StateStore;
use crate::util::fs;
use crate::util::Clock;
use crate::watch::WatchSet;

/// 引擎抽象：讓 daemon 可以被單元測試（不需要真的 binder／cgroup）。
pub trait FreezeOps: Send {
    fn kind(&self) -> EngineKind;
    fn freeze(
        &mut self,
        plan: &FreezePlan,
        rss_kb: u64,
        cpu_ms_before: u64,
        persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>,
    ) -> Result<FreezeReport>;
    fn unfreeze(&mut self, entry: &FrozenEntry) -> Result<UnfreezeReport>;
}

impl FreezeOps for CgroupV2BinderEngine<'_> {
    fn kind(&self) -> EngineKind {
        CgroupV2BinderEngine::kind(self)
    }

    fn freeze(
        &mut self,
        plan: &FreezePlan,
        rss_kb: u64,
        cpu_ms_before: u64,
        persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>,
    ) -> Result<FreezeReport> {
        CgroupV2BinderEngine::freeze(self, plan, rss_kb, cpu_ms_before, persist)
    }

    fn unfreeze(&mut self, entry: &FrozenEntry) -> Result<UnfreezeReport> {
        CgroupV2BinderEngine::unfreeze(self, entry)
    }
}

/// 一個 tick 內實際發生的動作（給日誌／事件／測試斷言）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonAction {
    /// 已送出凍結（成功與否看 `FreezeFailed`）。
    Freeze { package: String, pids: Vec<i32> },
    /// 已解凍。
    Unfreeze { package: String, reason: WakeReason },
    /// 凍結失敗（已進退避）。
    FreezeFailed {
        package: String,
        code: String,
        stage: String,
    },
    /// 解凍失敗（狀態保留）。
    ThawFailed { package: String, code: String },
    /// 狀態改變（給 UI 用；只在真的變化時產生）。
    StateChanged { package: String, state: AppState },
    /// 進入安全停止（disable／remove／shutdown）。
    Shutdown { reason: &'static str },
}

/// daemon 初始化參數。
pub struct DaemonInit {
    pub settings: Settings,
    pub whitelist: Whitelist,
    pub core: ProtectedCore,
    pub root: RootState,
    pub pkg: PkgIndex,
    pub frozen: crate::model::FrozenStateFile,
    pub store: StateStore,
    pub engine: Box<dyn FreezeOps>,
    pub clock: Box<dyn Clock>,
    pub disable_paths: DisablePaths,
    pub l5: L5Snapshot,
    pub sys: SysFacts,
}

/// 模組被停用／移除的偵測路徑（契約 五-4）。
#[derive(Debug, Clone)]
pub struct DisablePaths {
    pub disable: PathBuf,
    pub remove: PathBuf,
}

impl DisablePaths {
    /// 生產環境路徑。
    pub fn android() -> Self {
        DisablePaths {
            disable: PathBuf::from("/data/adb/modules/itombstone_pro/disable"),
            remove: PathBuf::from("/data/adb/modules/itombstone_pro/remove"),
        }
    }

    /// 是否被停用／移除。
    pub fn triggered(&self) -> Option<&'static str> {
        if fs::exists(&self.disable) {
            return Some("disable");
        }
        if fs::exists(&self.remove) {
            return Some("remove");
        }
        None
    }
}

/// daemon 會用到的所有路徑（單一真相，測試可用 [`DaemonPaths::under`]）。
///
/// **使用者資料不放在模組目錄裡**：KernelSU / Magisk 重新安裝（刷入新版本）時
/// 會整包替換 `/data/adb/modules/<id>/`，寫在其中的 `whitelist.json` 與
/// `settings.json` 會全部消失（實機回報：白名單「下次開機就失效」）。
/// 因此可寫資料放在 `/data/adb/itombstone_pro/`，模組目錄只放唯讀資產。
#[derive(Debug, Clone)]
pub struct DaemonPaths {
    /// 模組目錄（唯讀資產：`protected_core.json`、`webroot/`、`bin/`）。
    pub module_dir: PathBuf,
    /// 可寫資料根目錄（`/data/adb/itombstone_pro`）。
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub run_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub whitelist: PathBuf,
    pub settings: PathBuf,
    pub protected_core: PathBuf,
    pub stats: PathBuf,
    pub frozen_state: PathBuf,
    pub sock: PathBuf,
    pub pid: PathBuf,
    pub lock: PathBuf,
    pub log_file: PathBuf,
}

impl DaemonPaths {
    /// 生產環境：模組在 `/data/adb/modules/itombstone_pro`，可寫資料在
    /// `/data/adb/itombstone_pro`（兩者分離，模組更新不會吃掉使用者設定）。
    pub fn android() -> Self {
        DaemonPaths::layout(
            Path::new("/data/adb/modules/itombstone_pro"),
            Path::new("/data/adb/itombstone_pro"),
        )
    }

    /// 以任意根目錄建立（測試用；可寫資料與模組同目錄）。
    pub fn under(root: &Path) -> Self {
        DaemonPaths::layout(root, root)
    }

    /// 明確指定模組目錄與可寫資料目錄。
    pub fn layout(module_dir: &Path, data_dir: &Path) -> Self {
        let at = |root: &Path, suffix: &str| root.join(suffix);
        DaemonPaths {
            module_dir: module_dir.to_path_buf(),
            data_dir: data_dir.to_path_buf(),
            config_dir: at(data_dir, "config"),
            state_dir: at(data_dir, "state"),
            run_dir: at(data_dir, "run"),
            logs_dir: at(data_dir, "logs"),
            whitelist: at(data_dir, "config/whitelist.json"),
            settings: at(data_dir, "config/settings.json"),
            protected_core: at(module_dir, "config/protected_core.json"),
            stats: at(data_dir, "state/stats.json"),
            frozen_state: at(data_dir, "state/frozen.state"),
            sock: at(data_dir, "run/itombstoned.sock"),
            pid: at(data_dir, "run/itombstoned.pid"),
            lock: at(data_dir, "run/itombstoned.lock"),
            log_file: at(data_dir, "logs/itombstoned.log"),
        }
    }
}

/// 執行中的 daemon 狀態。
pub struct Daemon {
    pub settings: Settings,
    pub whitelist: Whitelist,
    pub core: ProtectedCore,
    pub root: RootState,
    pub pkg: PkgIndex,
    pub frozen: crate::model::FrozenStateFile,
    pub store: StateStore,
    pub records: BTreeMap<String, AppRecord>,
    pub watch: WatchSet,
    pub l5: L5Snapshot,
    pub sys: SysFacts,
    pub chain: FilterChain,
    pub engine: Box<dyn FreezeOps>,
    pub clock: Box<dyn Clock>,
    pub disable_paths: DisablePaths,
    /// 每個 tick 最多凍結幾個 App（契約 §8.3 第 6 步）。
    pub max_freezes_per_tick: usize,
    /// 最近一次 probe（`status` 顯示用；沒有就是 `None`）。
    pub probe: Option<ProbeReport>,
    /// 目前模式（`settings.mode` 的鏡像，切換時兩邊一起改）。
    pub mode: Mode,
    pub issues: Vec<Issue>,
    /// 上一次 tick 是否已送出 shutdown（避免重複動作）。
    pub shutting_down: Option<&'static str>,
    /// 路徑（由 `main.rs` 注入；預設為 Android 路徑）。
    pub paths: DaemonPaths,
    /// 統計（`status`／`events_tail` 用）。
    pub stats: crate::stats::Stats,
    /// 最近一次掃描的快照（`list_apps`／`list_processes` 用）。
    pub last_scan: BTreeMap<String, AppSnapshot>,
    /// 事件環（500 筆；`events_tail` 用）。
    pub events: std::collections::VecDeque<crate::model::EventLine>,
    /// daemon 啟動時間。
    pub started_ms: u64,
    /// 安全模式原因（`Some` 時強制 `monitor_only`，契約 §8.4）。
    pub safe_mode: Option<crate::state::SafeModeReason>,
    /// guardian 是否真的活著（由 `main.rs` 依 spawn 結果設定）。
    pub guardian_alive: bool,
}

impl Daemon {
    /// 建立 daemon（不啟動任何 thread；由 `main.rs` 負責）。
    pub fn new(init: DaemonInit) -> Daemon {
        let mode = init.settings.mode;
        let chain = FilterChain::new(&init.core);
        let watch = WatchSet::from_frozen(&init.frozen);
        Daemon {
            settings: init.settings,
            whitelist: init.whitelist,
            core: init.core,
            root: init.root,
            pkg: init.pkg,
            frozen: init.frozen,
            store: init.store,
            records: BTreeMap::new(),
            watch,
            l5: init.l5,
            sys: init.sys,
            chain,
            engine: init.engine,
            clock: init.clock,
            disable_paths: init.disable_paths,
            max_freezes_per_tick: 2,
            probe: None,
            mode,
            issues: Vec::new(),
            shutting_down: None,
            paths: DaemonPaths::android(),
            stats: crate::stats::Stats::new(0),
            last_scan: BTreeMap::new(),
            events: std::collections::VecDeque::with_capacity(500),
            started_ms: 0,
            safe_mode: None,
            guardian_alive: true,
        }
    }

    /// 進入安全模式：強制 `monitor_only` 並留下原因（不退出，避免重啟迴圈，D6）。
    pub fn enter_safe_mode(&mut self, reason: crate::state::SafeModeReason) {
        self.safe_mode = Some(reason);
        self.mode = Mode::MonitorOnly;
        self.settings.mode = Mode::MonitorOnly;
        self.push_issue(crate::model::Issue::warn(
            crate::model::IssueCode::SafeMode,
            format!("進入安全模式（{}）：只監控、不凍結", reason.as_str()),
        ));
    }

    /// 目前是否在安全模式。
    pub fn is_safe_mode(&self) -> bool {
        self.safe_mode.is_some()
    }

    /// 使用者按「重新啟用」時清除安全模式。
    pub fn clear_safe_mode(&mut self) {
        self.safe_mode = None;
        self.issues
            .retain(|issue| issue.code != crate::model::IssueCode::SafeMode);
    }

    /// 注入路徑（測試與 `main.rs` 用）。
    pub fn set_paths(&mut self, paths: DaemonPaths) {
        self.paths = paths;
    }

    /// 記錄一筆事件（同時保留在記憶體環與 `events_tail`）。
    pub fn record_event(&mut self, event: crate::model::EventLine) {
        if self.events.len() >= 500 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// 某個 App 目前被我方凍結的 pid（`processes[].frozen` 用）。
    pub fn frozen_pids_of(&self, package: &str) -> Vec<i32> {
        self.frozen
            .find(package)
            .map(|entry| entry.pids())
            .unwrap_or_default()
    }

    /// 目前時間（注入的時鐘）。
    pub fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// 是否已可進入 `active`（引擎完整且 probe 沒強制監控）。
    pub fn can_activate(&self) -> bool {
        let chain_ok = self.chain.is_complete();
        let engine_ok = self.engine.kind().is_freezer();
        let probe_ok = self
            .probe
            .as_ref()
            .map(|report| !report.verdict.monitor_only_forced)
            .unwrap_or(false);
        // 沒有 L5 快照時，L5 一律 Unknown（fail-closed）→ 允許 active 只會騙人。
        let l5_ok = self.l5.available;
        // 安全模式下一律不可啟用（契約 §8.4）。
        !self.is_safe_mode() && chain_ok && engine_ok && probe_ok && l5_ok
    }

    /// 建立一次決策上下文。
    pub fn decision_ctx<'a>(&'a self, app: &'a AppSnapshot, now_ms: u64) -> DecisionCtx<'a> {
        let record = self.records.get(&app.key.package);
        let grace_started = record.and_then(|record| record.grace_started_ms);
        let cooldown = record.and_then(|record| record.cooldown_until_ms);
        DecisionCtx {
            app,
            now_ms,
            pkg: &self.pkg,
            whitelist: &self.whitelist,
            core: &self.core,
            root: &self.root,
            l5: &self.l5,
            sys: &self.sys,
            grace_ms: u64::from(self.settings.grace_seconds) * 1_000,
            grace_started_ms: grace_started,
            cooldown_until_ms: cooldown,
            l5_stale_ms: u64::from(self.settings.l5.stale_ms),
            smart_exemption: &self.settings.smart_exemption,
        }
    }

    /// 模組是否被停用／移除。
    pub fn is_disabled(&self) -> Option<&'static str> {
        self.disable_paths.triggered()
    }

    /// 依 `frozen.state` 解凍所有殘留（啟動自檢、shutdown、disable）。
    ///
    /// 任何一筆失敗都不中斷（契約 五-8）；失敗的 entry 保留在 `frozen` 內。
    pub fn unfreeze_all(&mut self, reason: WakeReason) -> Result<Vec<DaemonAction>> {
        let mut actions = Vec::new();
        let entries = self.frozen.entries.clone();
        let now_ms = self.now_ms();
        let cooldown_ms = this_cooldown(&self.settings);
        for entry in entries {
            let started_ms = self.now_ms();
            match self.engine.unfreeze(&entry) {
                Ok(_report) => {
                    let duration_ms = started_ms.saturating_sub(entry.frozen_ts_ms);
                    self.stats
                        .record_unfreeze(&entry.package, started_ms, duration_ms, 0);
                    self.frozen.remove(&entry.package);
                    if let Some(record) = self.records.get_mut(&entry.package) {
                        record.state = AppState::Cooldown;
                        record.frozen_since_ms = None;
                        record.cooldown_until_ms = Some(now_ms.saturating_add(cooldown_ms));
                    }
                    actions.push(DaemonAction::Unfreeze {
                        package: entry.package.clone(),
                        reason,
                    });
                }
                Err(err) => {
                    actions.push(DaemonAction::ThawFailed {
                        package: entry.package.clone(),
                        code: err.code_str().to_string(),
                    });
                }
            }
        }
        self.persist_state()?;
        self.watch.rebuild(&self.frozen);
        Ok(actions)
    }

    /// 一個 tick：處理喚醒 → 掃描同步 → FSM → 凍結佇列。
    ///
    /// **順序固定**（契約 §8.3）：解凍永遠優先於凍結。
    pub fn tick(
        &mut self,
        now_ms: u64,
        scan: &ScanResult,
        wakes: &[WakeEvent],
    ) -> Vec<DaemonAction> {
        let mut actions = Vec::new();

        // 1. 停用／移除偵測。
        if let Some(reason) = self.is_disabled() {
            if self.shutting_down.is_none() {
                self.shutting_down = Some(reason);
                // 全數解凍（失敗也繼續）。
                if let Ok(mut thawed) = self.unfreeze_all(WakeReason::ModuleDisabled) {
                    actions.append(&mut thawed);
                }
                actions.push(DaemonAction::Shutdown { reason });
            }
            return actions;
        }

        // 2. 喚醒事件（優先處理）。
        for event in wakes {
            self.apply_wake(event, now_ms, &mut actions);
        }

        // 3. 同步紀錄（新 App、消失的 App）與最近快照。
        self.last_scan = scan
            .apps
            .iter()
            .map(|app| (app.key.package.clone(), app.clone()))
            .collect();
        self.sync_records(scan);

        // 4. FSM。
        let mut freeze_queue: Vec<AppSnapshot> = Vec::new();
        for snapshot in &scan.apps {
            self.update_app(snapshot, now_ms, &mut freeze_queue, &mut actions);
        }

        // 5. 凍結佇列（每 tick 上限）。
        let limit = self.max_freezes_per_tick.max(1);
        for snapshot in freeze_queue.into_iter().take(limit) {
            self.try_freeze(&snapshot, now_ms, &mut actions);
        }

        // 6. 統計修剪與事件。
        self.stats.roll_24h(now_ms);
        for action in &actions {
            match action {
                DaemonAction::Freeze { package, pids } => {
                    self.stats.record_freeze(package, now_ms);
                    self.record_event(
                        crate::model::EventLine::new(
                            crate::model::LogLevel::Info,
                            crate::model::EventAction::Freeze,
                            now_ms,
                        )
                        .with_app(
                            package.clone(),
                            self.frozen.find(package).map(|e| e.uid).unwrap_or(0),
                        )
                        .with_result("ok")
                        .with_reason(format!("pids={}", pids.len())),
                    );
                }
                DaemonAction::Unfreeze { package, reason } => {
                    // 統計已在 `apply_wake`／`unfreeze_all` 記錄，這裡只寫事件。
                    self.record_event(
                        crate::model::EventLine::new(
                            crate::model::LogLevel::Info,
                            crate::model::EventAction::Unfreeze,
                            now_ms,
                        )
                        .with_app(package.clone(), 0)
                        .with_reason(reason.as_str()),
                    );
                }
                DaemonAction::FreezeFailed {
                    package,
                    code,
                    stage,
                } => {
                    self.stats.record_fail();
                    self.record_event(
                        crate::model::EventLine::new(
                            crate::model::LogLevel::Warn,
                            crate::model::EventAction::FreezeFail,
                            now_ms,
                        )
                        .with_app(package.clone(), 0)
                        .with_result(code.clone())
                        .with_reason(stage.clone()),
                    );
                }
                DaemonAction::ThawFailed { package, code } => {
                    self.record_event(
                        crate::model::EventLine::new(
                            crate::model::LogLevel::Error,
                            crate::model::EventAction::ThawFail,
                            now_ms,
                        )
                        .with_app(package.clone(), 0)
                        .with_result(code.clone()),
                    );
                }
                _ => {}
            }
        }

        // 7. 監視集合與狀態落盤。
        self.watch.rebuild(&self.frozen);
        if let Err(err) = self.persist_state() {
            actions.push(DaemonAction::FreezeFailed {
                package: String::new(),
                code: err.code_str().to_string(),
                stage: "state_persist".to_string(),
            });
        }
        actions
    }

    /// 同步紀錄：新 App 建立、消失的 App 移除（已凍結者保留，交給解凍流程）。
    fn sync_records(&mut self, scan: &ScanResult) {
        let present: Vec<&str> = scan
            .apps
            .iter()
            .map(|app| app.key.package.as_str())
            .collect();
        for app in &scan.apps {
            let record = self
                .records
                .entry(app.key.package.clone())
                .or_insert_with(|| AppRecord::new(app.key.clone(), app.label.clone()));
            record.proc_count = app.procs.len() as u32;
            if record.label.is_none() {
                record.label = app.label.clone();
            }
        }
        let frozen_packages: Vec<String> = self
            .frozen
            .entries
            .iter()
            .map(|entry| entry.package.clone())
            .collect();
        self.records.retain(|package, record| {
            present.contains(&package.as_str())
                || frozen_packages.contains(package)
                || !record.state.is_protected()
        });
    }

    /// 單一 App 的 FSM。
    fn update_app(
        &mut self,
        snapshot: &AppSnapshot,
        now_ms: u64,
        freeze_queue: &mut Vec<AppSnapshot>,
        actions: &mut Vec<DaemonAction>,
    ) {
        // 先算判定（只借用 &self），再改紀錄（&mut self.records），避開借用衝突。
        let verdict = {
            let ctx = self.decision_ctx(snapshot, now_ms);
            self.chain.gate_before_freeze(&ctx)
        };
        let grace_ms = u64::from(self.settings.grace_seconds) * 1_000;
        let mode = self.mode;
        let exemption_delay_ms = u64::from(self.settings.exemption_delay_seconds) * 1_000;
        let record = self
            .records
            .entry(snapshot.key.package.clone())
            .or_insert_with(|| AppRecord::new(snapshot.key.clone(), snapshot.label.clone()));
        let previous = record.state;

        match verdict {
            Verdict::Pass => {
                if record.state.is_protected() {
                    record.protection_sources.clear();
                }
                if record.state.is_frozen() {
                    // 已凍結且判定放行（例如使用者剛把 App 拉到前台）：
                    // 交給喚醒流程處理，不重複凍結。
                    return;
                }
                if mode == Mode::Paused {
                    record.state = AppState::RunningBg;
                } else if record.in_cooldown(now_ms) {
                    record.state = AppState::Cooldown;
                } else {
                    record.enter_grace(now_ms);
                    if record.grace_met(now_ms, grace_ms) {
                        record.state = if mode == Mode::Active {
                            freeze_queue.push(snapshot.clone());
                            AppState::Freezing
                        } else {
                            AppState::WouldFreeze
                        };
                    } else {
                        record.state = AppState::GraceCountdown;
                    }
                }
            }
            Verdict::Hit { layer, reason } => apply_hit(
                record,
                snapshot,
                layer,
                reason,
                now_ms,
                exemption_delay_ms,
                mode,
                actions,
            ),
            Verdict::Unknown { .. } => {
                // 資料不足：不凍結、也不宣稱受保護（UI 顯示 unknown）。
                record.state = AppState::Unknown;
                record.reset_grace();
            }
        }

        if record.state != previous {
            actions.push(DaemonAction::StateChanged {
                package: snapshot.key.package.clone(),
                state: record.state,
            });
        }
    }

    /// 真正凍結（含第二次評估、落盤、失敗退避）。
    fn try_freeze(&mut self, snapshot: &AppSnapshot, now_ms: u64, actions: &mut Vec<DaemonAction>) {
        // I5：monitor_only 永不凍結。
        if self.mode != Mode::Active {
            return;
        }
        // I6：第二次評估（狀態可能在這輪 tick 內改變）。
        let second = {
            let ctx = self.decision_ctx(snapshot, now_ms);
            self.chain.gate_before_freeze(&ctx)
        };
        if !second.is_pass() {
            if let Some(record) = self.records.get_mut(&snapshot.key.package) {
                record.state = AppState::RunningBg;
                record.reset_grace();
            }
            return;
        }
        let Some(plan) = FreezePlan::from_snapshot(snapshot, self.engine.kind()) else {
            return;
        };
        let rss_kb = snapshot.rss_kb_total();
        let cpu_ms = snapshot.cpu_ms_total();
        let policy = self.settings.backoff.to_policy();

        // 先把「落盤」與「引擎」分開借用，讓 persist 回呼能寫入 frozen.state。
        let outcome = {
            let Daemon {
                engine,
                frozen,
                store,
                ..
            } = self;
            let mut persist = |entry: &FrozenEntry| -> Result<()> {
                frozen.upsert(entry.clone());
                store.save(frozen)
            };
            engine.freeze(&plan, rss_kb, cpu_ms, &mut persist)
        };

        match outcome {
            Ok(report) => {
                if let Some(record) = self.records.get_mut(&snapshot.key.package) {
                    record.state = AppState::Frozen;
                    record.engine = Some(self.engine.kind());
                    record.frozen_since_ms = Some(now_ms);
                    record.last_fingerprint = self
                        .frozen
                        .find(&report.app.package)
                        .and_then(|entry| entry.fingerprint_value());
                    record.clear_failures();
                    record.cooldown_until_ms = None;
                }
                self.watch.rebuild(&self.frozen);
                actions.push(DaemonAction::Freeze {
                    package: snapshot.key.package.clone(),
                    pids: report.frozen_pids,
                });
            }
            Err(err) => {
                let stage = match err.code {
                    ErrorCode::EBinderPendingTxn => "binder_pending_txn",
                    ErrorCode::ECgroupVerifyTimeout => "verify_timeout",
                    ErrorCode::EStateWrite => "state_write",
                    _ => "freeze",
                };
                let blocked = self
                    .records
                    .get_mut(&snapshot.key.package)
                    .map(|record| {
                        record.register_failure(
                            now_ms,
                            match stage {
                                "binder_pending_txn" => crate::model::FailStage::BinderPendingTxn,
                                "verify_timeout" => crate::model::FailStage::CgroupVerifyTimeout,
                                "state_write" => crate::model::FailStage::StateWrite,
                                _ => crate::model::FailStage::BinderIoctl,
                            },
                            &policy,
                        )
                    })
                    .unwrap_or(false);
                let _ = blocked;
                actions.push(DaemonAction::FreezeFailed {
                    package: snapshot.key.package.clone(),
                    code: err.code_str().to_string(),
                    stage: stage.to_string(),
                });
            }
        }
    }

    /// 套用一批喚醒事件（`watch` 觸發後由主迴圈立刻呼叫）。
    pub fn apply_wakes(&mut self, wakes: &[WakeEvent], now_ms: u64) -> Vec<DaemonAction> {
        let mut actions = Vec::new();
        for event in wakes {
            self.apply_wake(event, now_ms, &mut actions);
        }
        self.watch.rebuild(&self.frozen);
        actions
    }

    /// 套用一個喚醒事件（解凍；失敗保留狀態）。
    fn apply_wake(&mut self, event: &WakeEvent, now_ms: u64, actions: &mut Vec<DaemonAction>) {
        let Some(entry) = self.frozen.find(&event.app.package).cloned() else {
            return;
        };
        let cooldown_ms = this_cooldown(&self.settings);
        let async_window_ms = u64::from(self.settings.wake_on_async.duration_seconds) * 1_000;
        match self.engine.unfreeze(&entry) {
            Ok(_report) => {
                self.stats
                    .record_wake(&event.app.package, event.reason, now_ms);
                self.frozen.remove(&event.app.package);
                if let Some(record) = self.records.get_mut(&event.app.package) {
                    record.state = AppState::Cooldown;
                    record.frozen_since_ms = None;
                    // async 喚醒只維持「暫時喚醒秒數」；其餘用一般冷卻。
                    let window_ms = if event.reason == WakeReason::T2AsyncRecv {
                        async_window_ms
                    } else {
                        cooldown_ms
                    };
                    record.cooldown_until_ms = Some(now_ms.saturating_add(window_ms));
                }
                actions.push(DaemonAction::Unfreeze {
                    package: event.app.package.clone(),
                    reason: event.reason,
                });
            }
            Err(err) => {
                actions.push(DaemonAction::ThawFailed {
                    package: event.app.package.clone(),
                    code: err.code_str().to_string(),
                });
            }
        }
    }

    /// 原子寫入 `frozen.state`。
    pub fn persist_state(&mut self) -> Result<()> {
        self.frozen.written_ts_ms = self.now_ms();
        self.store.save(&self.frozen)
    }

    /// 狀態查詢：目前凍結中的 App（給 `status` 用）。
    pub fn frozen_packages(&self) -> Vec<String> {
        self.frozen
            .entries
            .iter()
            .map(|entry| entry.package.clone())
            .collect()
    }

    /// 目前狀態的某個 App（測試／UI 用）。
    pub fn state_of(&self, package: &str) -> Option<AppState> {
        self.records.get(package).map(|record| record.state)
    }

    /// 記錄一筆 issue（去重由呼叫端負責）。
    pub fn push_issue(&mut self, issue: Issue) {
        if !self
            .issues
            .iter()
            .any(|existing| existing.code == issue.code)
        {
            self.issues.push(issue);
        }
    }
}

fn this_cooldown(settings: &Settings) -> u64 {
    u64::from(settings.grace.reentry_cooldown_seconds) * 1_000
}

/// 建立 daemon 的便利函式：由 `RootKind` 推導 `RootState`（沒有清單時）。
pub fn root_state_for(kind: RootKind) -> RootState {
    if kind == RootKind::None {
        RootState::none()
    } else {
        RootState {
            kind,
            ..RootState::none()
        }
    }
}

/// 啟動時的空快照（`FrozenStateFile`）。
pub fn empty_snapshot(boot_id: &str, now_ms: u64) -> crate::model::FrozenStateFile {
    crate::model::FrozenStateFile::empty(boot_id, now_ms, std::process::id())
}

/// tick 的摘要（給日誌；`DaemonAction` 之外的統計）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct TickSummary {
    pub frozen_count: usize,
    pub app_count: usize,
}

impl Daemon {
    /// 目前摘要。
    pub fn summary(&self) -> TickSummary {
        TickSummary {
            frozen_count: self.frozen.entries.len(),
            app_count: self.records.len(),
        }
    }
}

/// 把 `AppError` 轉成 `FreezeFailed` 的 code 字串（測試友善）。
pub fn error_code(err: &AppError) -> String {
    err.code_str().to_string()
}

/// 把（層, 原因）映射成狀態與保護來源（自由函式，避免借用整台 daemon）。
#[allow(clippy::too_many_arguments)]
fn apply_hit(
    record: &mut AppRecord,
    snapshot: &AppSnapshot,
    layer: Layer,
    reason: &'static str,
    now_ms: u64,
    exemption_delay_ms: u64,
    mode: crate::model::Mode,
    actions: &mut Vec<DaemonAction>,
) {
    let mut sources: Vec<ProtectionSource> = Vec::new();
    let next = match (layer, reason) {
        (Layer::L1System, "core_package" | "core_prefix" | "self_package" | "root_eco") => {
            sources.push(ProtectionSource::ProtectedCoreList);
            AppState::ProtectedCore
        }
        (Layer::L1System, "system_uid" | "isolated_uid" | "system_flag" | "system_path") => {
            sources.push(ProtectionSource::SystemFlag);
            AppState::ProtectedSystem
        }
        (Layer::L1System, "vendor_prefix") => {
            sources.push(ProtectionSource::VendorPrefix);
            AppState::ProtectedVendor
        }
        (Layer::L1System, "root_manager" | "root_manager_uid") => {
            sources.push(ProtectionSource::RootAllowlist);
            AppState::ProtectedRoot
        }
        // 共享 UID／runtime 保護：不宣稱受保護，只是「本次不凍結」。
        (Layer::L1System, _) => AppState::RunningBg,
        (Layer::L2Root, "root_allowlist" | "root_manager" | "root_manager_uid") => {
            sources.push(ProtectionSource::RootAllowlist);
            AppState::ProtectedRoot
        }
        (Layer::L2Root, "root_list_unavailable") => {
            sources.push(ProtectionSource::RootAllowlist);
            AppState::ProtectedRoot
        }
        (Layer::L2Root, _) => AppState::ProtectedRoot,
        (Layer::L3User, "user_whitelist" | "user_whitelist_uid") => {
            sources.push(ProtectionSource::UserWhitelist);
            AppState::ProtectedUser
        }
        (Layer::L3User, _) => AppState::ProtectedUser,
        (Layer::L4Foreground, _) => {
            record.reset_grace();
            let foreground = snapshot.any_in_top_app()
                || snapshot
                    .min_adj()
                    .map(|adj| adj < crate::model::adj::PREVIOUS_APP_ADJ)
                    .unwrap_or(false);
            if foreground {
                AppState::Foreground
            } else {
                AppState::RunningBg
            }
        }
        (Layer::L5Active, reason) => {
            record.exempt_until_ms = Some(now_ms.saturating_add(exemption_delay_ms));
            record.exempt_reason = crate::model::ExemptReason::parse(reason);
            AppState::ExemptActive
        }
        (Layer::L6Grace, "reentry_cooldown") => AppState::Cooldown,
        // paused 下不進入寬限期（也不累積倒數），直接視為背景執行。
        (Layer::L6Grace, _) if mode == crate::model::Mode::Paused => AppState::RunningBg,
        (Layer::L6Grace, "grace_not_started") => {
            record.enter_grace(now_ms);
            AppState::GraceCountdown
        }
        (Layer::L6Grace, _) => AppState::GraceCountdown,
        (Layer::L7Coexist, _) => AppState::RunningBg,
    };

    // 保護來源只在真的「保護」時保留，避免 UI 顯示錯亂。
    if next.is_protected() {
        for source in sources {
            if !record.protection_sources.contains(&source) {
                record.protection_sources.push(source);
            }
        }
    } else if !next.is_frozen() {
        record.protection_sources.clear();
    }
    if next != AppState::Cooldown {
        record.cooldown_until_ms = None;
    }
    let previous = record.state;
    record.state = next;
    if record.state != previous && !next.is_frozen() {
        actions.push(DaemonAction::StateChanged {
            package: snapshot.key.package.clone(),
            state: record.state,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Whitelist;
    use crate::filter::L5Snapshot;
    use crate::model::{
        fingerprint_hex, AppKey, EngineKind, FrozenEntry, FrozenProc, FrozenStateFile, ProcInfo,
        UnfreezeReport,
    };
    use crate::rootmgr::GrantedSet;
    use crate::scan::ScanResult;
    use crate::util::FixedClock;

    const UID: u32 = 10234;

    struct FakeFreezer {
        kind: EngineKind,
        freezes: Vec<String>,
        unfreezes: Vec<String>,
        fail_with: Option<ErrorCode>,
    }

    impl FakeFreezer {
        fn new() -> Self {
            FakeFreezer {
                kind: EngineKind::CgroupV2Binder,
                freezes: Vec::new(),
                unfreezes: Vec::new(),
                fail_with: None,
            }
        }
    }

    impl FreezeOps for FakeFreezer {
        fn kind(&self) -> EngineKind {
            self.kind
        }

        fn freeze(
            &mut self,
            plan: &FreezePlan,
            _rss_kb: u64,
            _cpu_ms_before: u64,
            persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>,
        ) -> Result<FreezeReport> {
            if let Some(code) = self.fail_with {
                return Err(AppError::new(code, "fake failure"));
            }
            self.freezes.push(plan.app.package.clone());
            let entry = FrozenEntry {
                package: plan.app.package.clone(),
                uid: plan.app.uid,
                engine: self.kind,
                frozen_ts_ms: 1,
                fingerprint: fingerprint_hex(plan.fingerprint),
                procs: plan
                    .pids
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
            };
            persist(&entry)?;
            Ok(FreezeReport {
                app: plan.app.clone(),
                frozen_pids: plan.pids.iter().map(|(pid, _)| *pid).collect(),
                elapsed_ms: 0,
            })
        }

        fn unfreeze(&mut self, entry: &FrozenEntry) -> Result<UnfreezeReport> {
            self.unfreezes.push(entry.package.clone());
            Ok(UnfreezeReport {
                app: AppKey::new(entry.package.clone(), entry.uid),
                unfrozen_pids: entry.pids(),
                failed: Vec::new(),
                elapsed_ms: 0,
                already_unfrozen: false,
            })
        }
    }

    fn proc(pid: i32, adj: i32) -> ProcInfo {
        ProcInfo {
            pid,
            starttime_ticks: 1,
            oom_score_adj: adj,
            rss_kb: 1024,
            cpu_ms: 5,
            in_top_app_cpuset: false,
            has_binder: true,
            process_name: String::new(),
            runtime_protected: None,
        }
    }

    fn snapshot(package: &str, uid: u32, procs: Vec<ProcInfo>) -> AppSnapshot {
        AppSnapshot::new(AppKey::new(package, uid), None, procs, 0)
    }

    fn scan(apps: Vec<AppSnapshot>) -> ScanResult {
        ScanResult {
            apps,
            ..ScanResult::default()
        }
    }

    fn index(packages: &[(&str, u32)]) -> PkgIndex {
        let mut list = String::new();
        for (package, uid) in packages {
            list.push_str(&format!("{package} {uid} 0 /data 3003\n"));
        }
        PkgIndex::build(&list, &[], 0, true)
    }

    fn temp_store(tag: &str) -> (StateStore, PathBuf) {
        let _ = tag;
        let dir = crate::util::scratch_dir("daemon");
        (StateStore::new(dir.join("frozen.state")), dir)
    }

    struct Harness {
        daemon: Daemon,
        dir: PathBuf,
        clock: std::sync::Arc<FixedClock>,
    }

    impl Harness {
        /// 模擬 L5 collector 每輪提供新鮮快照（否則 L5 會 fail-closed 成 Unknown）。
        fn tick(&mut self, now: u64, scan: &ScanResult, wakes: &[WakeEvent]) -> Vec<DaemonAction> {
            self.daemon.l5 = L5Snapshot {
                taken_ts_ms: now,
                facts: Vec::new(),
                available: true,
            };
            self.daemon.tick(now, scan, wakes)
        }
    }

    fn harness(mode: Mode, packages: &[(&str, u32)], freezer: FakeFreezer) -> Harness {
        let (store, dir) = temp_store("h");
        let settings = Settings {
            mode,
            grace_seconds: 10,
            ..Settings::default()
        };
        let clock = std::sync::Arc::new(FixedClock::new(1_000_000));
        let daemon = Daemon::new(DaemonInit {
            settings,
            whitelist: Whitelist::default(),
            core: ProtectedCore::builtin(),
            root: RootState::none(),
            pkg: index(packages),
            frozen: FrozenStateFile::empty("boot", 0, 1),
            store,
            engine: Box::new(freezer),
            clock: Box::new(clock.clone()),
            disable_paths: DisablePaths {
                disable: dir.join("disable"),
                remove: dir.join("remove"),
            },
            l5: L5Snapshot::unavailable(),
            sys: SysFacts::empty(),
        });
        Harness { daemon, dir, clock }
    }

    #[test]
    fn monitor_only_never_freezes() {
        let mut h = harness(
            Mode::MonitorOnly,
            &[("com.example.app", UID)],
            FakeFreezer::new(),
        );
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 950)]);
        // 第一輪：起算寬限期。
        let actions = h.tick(1_000_000, &scan(vec![snap.clone()]), &[]);
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::GraceCountdown)
        );
        assert!(actions
            .iter()
            .any(|a| matches!(a, DaemonAction::StateChanged { .. })));

        // 寬限期過後：monitor_only → would_freeze，不得凍結（I5）。
        h.clock.set(1_020_000);
        let actions = h.tick(1_020_000, &scan(vec![snap]), &[]);
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::WouldFreeze)
        );
        assert!(!actions
            .iter()
            .any(|a| matches!(a, DaemonAction::Freeze { .. })));
        assert!(h.daemon.frozen.entries.is_empty());
    }

    #[test]
    fn active_freezes_after_grace() {
        let mut h = harness(
            Mode::Active,
            &[("com.example.app", UID)],
            FakeFreezer::new(),
        );
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 950)]);
        h.tick(1_000_000, &scan(vec![snap.clone()]), &[]);
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::GraceCountdown)
        );

        h.clock.set(1_012_000);
        let actions = h.tick(1_012_000, &scan(vec![snap]), &[]);
        assert_eq!(h.daemon.state_of("com.example.app"), Some(AppState::Frozen));
        assert!(actions
            .iter()
            .any(|a| matches!(a, DaemonAction::Freeze { .. })));
        assert_eq!(h.daemon.frozen.entries.len(), 1);
        assert_eq!(h.daemon.watch.len(), 1, "凍結後要納入監視");
        let _ = std::fs::remove_dir_all(&h.dir);
    }

    #[test]
    fn foreground_app_is_not_frozen() {
        let mut h = harness(
            Mode::Active,
            &[("com.example.app", UID)],
            FakeFreezer::new(),
        );
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 0)]);
        h.clock.set(1_020_000);
        h.tick(1_020_000, &scan(vec![snap]), &[]);
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::Foreground)
        );
        assert!(h.daemon.frozen.entries.is_empty());
        let _ = std::fs::remove_dir_all(&h.dir);
    }

    #[test]
    fn protected_core_app_is_never_frozen() {
        let mut h = harness(
            Mode::Active,
            &[("com.android.systemui", 1000)],
            FakeFreezer::new(),
        );
        let snap = snapshot("com.android.systemui", 1000, vec![proc(12001, 950)]);
        h.clock.set(1_020_000);
        h.tick(1_020_000, &scan(vec![snap]), &[]);
        // `com.android.systemui` 同時在 core_packages 內 → 以 core 保護為準。
        assert_eq!(
            h.daemon.state_of("com.android.systemui"),
            Some(AppState::ProtectedCore)
        );
        assert!(h.daemon.frozen.entries.is_empty());
        let _ = std::fs::remove_dir_all(&h.dir);
    }

    #[test]
    fn root_granted_app_is_protected() {
        let (store, dir) = temp_store("root");
        let settings = Settings {
            mode: Mode::Active,
            ..Settings::default()
        };
        let mut granted = GrantedSet::empty(4);
        granted.uids.push(UID);
        let daemon = Daemon::new(DaemonInit {
            settings,
            whitelist: Whitelist::default(),
            core: ProtectedCore::builtin(),
            root: RootState {
                kind: RootKind::KernelSu,
                granted,
                managers: Vec::new(),
                unavailable: None,
                fingerprint: None,
            },
            pkg: index(&[("com.example.app", UID)]),
            frozen: FrozenStateFile::empty("boot", 0, 1),
            store,
            engine: Box::new(FakeFreezer::new()),
            clock: Box::new(FixedClock::new(1_000_000)),
            disable_paths: DisablePaths {
                disable: dir.join("d"),
                remove: dir.join("r"),
            },
            l5: L5Snapshot::unavailable(),
            sys: SysFacts::empty(),
        });
        let mut daemon = daemon;
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 950)]);
        daemon.tick(1_020_000, &scan(vec![snap]), &[]);
        assert_eq!(
            daemon.state_of("com.example.app"),
            Some(AppState::ProtectedRoot)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wake_event_unfreezes_and_starts_cooldown() {
        let mut h = harness(
            Mode::Active,
            &[("com.example.app", UID)],
            FakeFreezer::new(),
        );
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 950)]);
        h.tick(1_000_000, &scan(vec![snap.clone()]), &[]);
        h.clock.set(1_012_000);
        h.tick(1_012_000, &scan(vec![snap.clone()]), &[]);
        assert_eq!(h.daemon.state_of("com.example.app"), Some(AppState::Frozen));

        let event = WakeEvent {
            app: AppKey::new("com.example.app", UID),
            pid: 12001,
            reason: WakeReason::T1AdjDrop,
            ts_ms: 1_013_000,
        };
        let actions = h
            .daemon
            .tick(1_013_000, &scan(vec![snap.clone()]), &[event]);
        assert!(actions
            .iter()
            .any(|a| matches!(a, DaemonAction::Unfreeze { .. })));
        assert!(h.daemon.frozen.entries.is_empty());
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::Cooldown)
        );
        assert_eq!(h.daemon.watch.len(), 0, "解凍後不再監視");

        // 冷卻期內（10s）不得再凍結。
        h.clock.set(1_015_000);
        h.tick(1_015_000, &scan(vec![snap]), &[]);
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::Cooldown)
        );
        assert!(h.daemon.frozen.entries.is_empty());
        let _ = std::fs::remove_dir_all(&h.dir);
    }

    #[test]
    fn freeze_failure_enters_backoff() {
        let mut freezer = FakeFreezer::new();
        freezer.fail_with = Some(ErrorCode::EBinderPendingTxn);
        let mut h = harness(Mode::Active, &[("com.example.app", UID)], freezer);
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 950)]);
        h.tick(1_000_000, &scan(vec![snap.clone()]), &[]);
        h.clock.set(1_012_000);
        let actions = h.tick(1_012_000, &scan(vec![snap.clone()]), &[]);

        assert!(actions
            .iter()
            .any(|a| matches!(a, DaemonAction::FreezeFailed { .. })));
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::Backoff)
        );
        let record = h.daemon.records.get("com.example.app").expect("紀錄");
        assert_eq!(record.fail_count, 1);
        assert!(record.backoff_until_ms.is_some());
        assert!(h.daemon.frozen.entries.is_empty());
        let _ = std::fs::remove_dir_all(&h.dir);
    }

    #[test]
    fn disable_file_triggers_unfreeze_and_shutdown() {
        let mut h = harness(
            Mode::Active,
            &[("com.example.app", UID)],
            FakeFreezer::new(),
        );
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 950)]);
        h.tick(1_000_000, &scan(vec![snap.clone()]), &[]);
        h.clock.set(1_012_000);
        h.tick(1_012_000, &scan(vec![snap.clone()]), &[]);
        assert_eq!(h.daemon.frozen.entries.len(), 1);

        std::fs::write(h.dir.join("disable"), b"").expect("建立 disable");
        let actions = h.tick(1_013_000, &scan(vec![snap]), &[]);
        assert!(actions
            .iter()
            .any(|a| matches!(a, DaemonAction::Shutdown { .. })));
        assert!(actions
            .iter()
            .any(|a| matches!(a, DaemonAction::Unfreeze { .. })));
        assert!(h.daemon.frozen.entries.is_empty());
        let _ = std::fs::remove_dir_all(&h.dir);
    }

    #[test]
    fn paused_mode_does_not_freeze() {
        let mut h = harness(
            Mode::Paused,
            &[("com.example.app", UID)],
            FakeFreezer::new(),
        );
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 950)]);
        h.clock.set(1_020_000);
        h.tick(1_020_000, &scan(vec![snap]), &[]);
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::RunningBg)
        );
        assert!(h.daemon.frozen.entries.is_empty());
        let _ = std::fs::remove_dir_all(&h.dir);
    }

    #[test]
    fn unfreeze_all_clears_state_and_survives_failures() {
        let mut h = harness(
            Mode::Active,
            &[("com.example.app", UID)],
            FakeFreezer::new(),
        );
        let snap = snapshot("com.example.app", UID, vec![proc(12001, 950)]);
        h.tick(1_000_000, &scan(vec![snap.clone()]), &[]);
        h.clock.set(1_012_000);
        h.tick(1_012_000, &scan(vec![snap]), &[]);
        assert_eq!(h.daemon.frozen.entries.len(), 1);

        let actions = h.daemon.unfreeze_all(WakeReason::Shutdown).expect("解凍");
        assert_eq!(actions.len(), 1);
        assert!(h.daemon.frozen.entries.is_empty());
        assert_eq!(
            h.daemon.state_of("com.example.app"),
            Some(AppState::Cooldown)
        );
        let _ = std::fs::remove_dir_all(&h.dir);
    }

    #[test]
    fn can_activate_requires_probe_and_engine() {
        let mut h = harness(Mode::Active, &[], FakeFreezer::new());
        assert!(!h.daemon.can_activate(), "沒有 probe 不得啟用");
        let mut report = crate::probe::build_report(
            &crate::probe::Facts::default(),
            &crate::probe::SelfTest::not_performed(),
            0,
        );
        report.verdict.monitor_only_forced = false;
        h.daemon.probe = Some(report);
        assert!(!h.daemon.can_activate(), "沒有 L5 快照仍不可啟用");
        h.daemon.l5 = L5Snapshot {
            available: true,
            taken_ts_ms: 0,
            facts: Vec::new(),
        };
        assert!(h.daemon.can_activate());

        // 引擎為 none → 不可啟用。
        h.daemon.engine = Box::new({
            let mut freezer = FakeFreezer::new();
            freezer.kind = EngineKind::None;
            freezer
        });
        assert!(!h.daemon.can_activate());
    }
}
