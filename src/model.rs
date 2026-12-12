//! 資料模型：列舉、進程快照、App 執行期紀錄、對外 JSON 視圖、持久化結構。
//!
//! 這一層**沒有任何 I/O**：所有欄位都是純資料，時間由呼叫端傳入（可注入時鐘），
//! 因此寬限期、退避、狀態判定都能在電腦上 `cargo test`（契約 §4.1 要求）。
//!
//! 契約對照：§4.5（型別）、§5（單位與列舉）、§6.5（`frozen.state`）、§8.2（狀態機）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::{AppError, ErrorCode, Result};

/// Android `oom_score_adj` 常數（來源：`frameworks/base/.../ProcessList.java`）。
///
/// 可信度：`CACHED_APP_MIN_ADJ = 900` 是 AOSP 穩定值（確定）；其餘為「常見」，
/// OEM 可能微調，但本專案只用 `>= 900` 這條線判斷「快取應用」（契約 L4）。
pub mod adj {
    /// 快取應用最小值：低於此值代表前景/可見/服務等「可感知」狀態。
    pub const CACHED_APP_MIN_ADJ: i32 = 900;
    /// 快取應用最大值。
    pub const CACHED_APP_MAX_ADJ: i32 = 999;
    /// 上一個 App。
    pub const PREVIOUS_APP_ADJ: i32 = 700;
    /// 桌面。
    pub const HOME_APP_ADJ: i32 = 600;
    /// 服務。
    pub const SERVICE_ADJ: i32 = 500;
    /// 可感知。
    pub const PERCEPTIBLE_APP_ADJ: i32 = 200;
    /// 可見。
    pub const VISIBLE_APP_ADJ: i32 = 100;
    /// 前景。
    pub const FOREGROUND_APP_ADJ: i32 = 0;
    /// 常駐。
    pub const PERSISTENT_PROC_ADJ: i32 = -800;
    /// 系統。
    pub const SYSTEM_ADJ: i32 = -900;
    /// 未知。
    pub const UNKNOWN_ADJ: i32 = 1001;
}

/// 產生「字串列舉」：`as_str` / `parse` / `Display` / serde / `ALL`。
///
/// 字串**逐一明寫**（不用 `rename_all`），因為契約對每個值都有明文規定
/// （例如 `kernelsu_next`、`cgroup_v2_binder`、`zh-TW` 這種不能靠自動轉換的）。
macro_rules! str_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $( $variant ),+
        }

        impl $name {
            /// 所有變體（順序與契約表格一致）。
            pub const ALL: &'static [$name] = &[ $( $name::$variant ),+ ];

            /// 契約規定的對外字串。
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( $name::$variant => $text ),+
                }
            }

            /// 由字串反查；未知字串回 `None`（呼叫端負責決定要不要報錯）。
            pub fn parse(text: &str) -> Option<$name> {
                match text {
                    $( $text => Some($name::$variant), )+
                    _ => None,
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
                ser.serialize_str(self.as_str())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(
                de: D,
            ) -> std::result::Result<Self, D::Error> {
                let raw = String::deserialize(de)?;
                $name::parse(&raw).ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "未知的 {} 值：{raw}",
                        stringify!($name)
                    ))
                })
            }
        }
    };
}

str_enum! {
    /// App 狀態（契約 §5.1）。這是**對外**的狀態字串，前端直接顯示對應文案。
    pub enum AppState {
        Foreground => "foreground",
        RunningBg => "running_bg",
        GraceCountdown => "grace_countdown",
        WouldFreeze => "would_freeze",
        Freezing => "freezing",
        Frozen => "frozen",
        Thawing => "thawing",
        Cooldown => "cooldown",
        ExemptActive => "exempt_active",
        Backoff => "backoff",
        BlockedThisBoot => "blocked_this_boot",
        ProtectedSystem => "protected_system",
        ProtectedCore => "protected_core",
        ProtectedRoot => "protected_root",
        ProtectedUser => "protected_user",
        ProtectedVendor => "protected_vendor",
        ProtectedSelf => "protected_self",
        Unknown => "unknown",
    }
}

impl AppState {
    /// 是否被過濾器「永久保護」（UI 不顯示凍結按鈕）。
    pub fn is_protected(self) -> bool {
        matches!(
            self,
            AppState::ProtectedSystem
                | AppState::ProtectedCore
                | AppState::ProtectedRoot
                | AppState::ProtectedUser
                | AppState::ProtectedVendor
                | AppState::ProtectedSelf
        )
    }

    /// 是否處於「我方已凍結」狀態（唯一會寫 cgroup 的狀態）。
    pub fn is_frozen(self) -> bool {
        matches!(self, AppState::Frozen)
    }

    /// 本次 tick 是否禁止發起凍結（含暫態與保護態）。
    pub fn blocks_freeze(self) -> bool {
        !matches!(
            self,
            AppState::GraceCountdown | AppState::Cooldown | AppState::Backoff
        )
    }
}

str_enum! {
    /// 凍結引擎（契約 §5.2）。
    pub enum EngineKind {
        CgroupV2Binder => "cgroup_v2_binder",
        CgroupV1Binder => "cgroup_v1_binder",
        Sigstop => "sigstop",
        FrameworkAssist => "framework_assist",
        None => "none",
    }
}

impl EngineKind {
    /// 是否為「真的會凍結進程」的引擎。
    pub fn is_freezer(self) -> bool {
        matches!(
            self,
            EngineKind::CgroupV2Binder | EngineKind::CgroupV1Binder | EngineKind::Sigstop
        )
    }
}

str_enum! {
    /// 運作模式（契約 §5.2）。
    pub enum Mode {
        Active => "active",
        MonitorOnly => "monitor_only",
        Paused => "paused",
    }
}

impl Default for Mode {
    /// 契約 I5：預設「僅監控」。
    fn default() -> Self {
        Mode::MonitorOnly
    }
}

str_enum! {
    /// daemon 狀態。
    pub enum DaemonStatus {
        Starting => "starting",
        Running => "running",
        SafeMode => "safe_mode",
        ShuttingDown => "shutting_down",
    }
}

str_enum! {
    /// Root 提供者（契約 §5.2；`folkpatch` 為 APatch 的衍生版）。
    pub enum RootKind {
        KernelSu => "kernelsu",
        KernelSuNext => "kernelsu_next",
        SukiSu => "sukisu",
        Apatch => "apatch",
        FolkPatch => "folkpatch",
        Magisk => "magisk",
        None => "none",
    }
}

impl Default for RootKind {
    /// 預設「沒有 root 框架」（探測前的安全值）。
    fn default() -> Self {
        RootKind::None
    }
}

str_enum! {
    /// 保護來源（契約 §5.2）。
    pub enum ProtectionSource {
        ProtectedCoreList => "protected_core_list",
        SystemFlag => "system_flag",
        SystemPath => "system_path",
        VendorPrefix => "vendor_prefix",
        RootAllowlist => "root_allowlist",
        UserWhitelist => "user_whitelist",
        SelfPkg => "self",
        SharedUid => "shared_uid",
        DynamicRole => "dynamic_role",
        Ime => "ime",
        Launcher => "launcher",
    }
}

str_enum! {
    /// 活動中行為豁免原因（契約 §7.4）。
    pub enum ExemptReason {
        AudioActive => "audio_active",
        MediaSessionActive => "media_session_active",
        CallActive => "call_active",
        CameraActive => "camera_active",
        MicActive => "mic_active",
        FgServiceWithNotification => "fg_service_with_notification",
        VpnActive => "vpn_active",
        AccessibilityService => "accessibility_service",
        NotificationListener => "notification_listener",
        DeviceAdmin => "device_admin",
        ImeActive => "ime_active",
        Wallpaper => "wallpaper",
        AppWidgetHost => "app_widget_host",
        WakelockHeld => "wakelock_held",
        DownloadActive => "download_active",
        BoundService => "bound_service",
        OverlayWindow => "overlay_window",
    }
}

str_enum! {
    /// 喚醒原因（契約 §4.5 / §12.3）。
    pub enum WakeReason {
        T1AdjDrop => "t1_adj_drop",
        T2AsyncRecv => "t2_async_recv",
        T2SyncRecv => "t2_sync_recv",
        T3TopApp => "t3_top_app",
        T4Event => "t4_event",
        UserCmd => "user_cmd",
        ModeChange => "mode_change",
        Shutdown => "shutdown",
        Watchdog => "watchdog",
        Guardian => "guardian",
        StartupRescue => "startup_rescue",
        ModuleDisabled => "module_disabled",
    }
}

impl WakeReason {
    /// 統計分桶（契約 §12.3 的 `wake_by_reason` 只有這五個鍵）。
    pub fn bucket(self) -> Option<&'static str> {
        match self {
            WakeReason::T1AdjDrop => Some("t1_adj_drop"),
            WakeReason::T2AsyncRecv => Some("t2_async_recv"),
            WakeReason::T2SyncRecv => Some("t2_sync_recv"),
            WakeReason::T3TopApp => Some("t3_top_app"),
            WakeReason::T4Event => Some("t4_event"),
            _ => None,
        }
    }
}

str_enum! {
    /// 七層過濾器（契約 §7；編號保留規格原文，執行次序見 D2）。
    pub enum Layer {
        L1System => "l1_system",
        L2Root => "l2_root",
        L3User => "l3_user",
        L4Foreground => "l4_foreground",
        L5Active => "l5_active",
        L6Grace => "l6_grace",
        L7Coexist => "l7_coexist",
    }
}

str_enum! {
    /// 凍結失敗階段（寫入 `state_detail.backoff_reason` 與日誌）。
    pub enum FailStage {
        BinderPendingTxn => "binder_pending_txn",
        BinderIoctl => "binder_ioctl",
        BinderNoProcConflict => "binder_no_proc_conflict",
        CgroupWrite => "cgroup_write",
        CgroupVerifyTimeout => "cgroup_verify_timeout",
        ProcsChanged => "procs_changed",
        StateWrite => "state_write",
        EngineUnavailable => "engine_unavailable",
        FilterChanged => "filter_changed",
    }
}

str_enum! {
    /// 「掃描階段就已判定不可碰」的原因（契約 §7.5 的 1~3 項）。
    ///
    /// 這些判定需要 `/proc/<pid>/` 的額外資訊（進程名、exe 連結、SELinux domain），
    /// 由掃描器填入；過濾器只讀旗標，維持「純邏輯、可測試」。
    pub enum RuntimeProtection {
        ExemptName => "exempt_name",
        DataAdbExe => "data_adb_exe",
        RootFrameworkDomain => "root_framework_domain",
        RootUid => "root_uid",
    }
}

str_enum! {
    /// 事件動作（契約 §10.5.8；`events tail` 的 `action`）。
    pub enum EventAction {
        Freeze => "freeze",
        Unfreeze => "unfreeze",
        FreezeFail => "freeze_fail",
        ThawFail => "thaw_fail",
        Wake => "wake",
        Scan => "scan",
        Config => "config",
        Mode => "mode",
        Boot => "boot",
        StateMismatch => "state_mismatch",
        AdoptedBySystem => "adopted_by_system",
    }
}

/// 一筆事件（寫入事件環 + 檔案日誌）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventLine {
    pub ts_ms: u64,
    pub level: LogLevel,
    pub action: EventAction,
    #[serde(default)]
    pub package: Option<String>,
    #[serde(default)]
    pub uid: Option<u32>,
    #[serde(default)]
    pub engine: Option<EngineKind>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub wake_latency_ms: Option<u64>,
    #[serde(default)]
    pub frozen_duration_ms: Option<u64>,
}

impl EventLine {
    /// 基本事件（只有時間、等級、動作）。
    pub fn new(level: LogLevel, action: EventAction, ts_ms: u64) -> Self {
        EventLine {
            ts_ms,
            level,
            action,
            package: None,
            uid: None,
            engine: None,
            reason: None,
            result: None,
            elapsed_ms: None,
            wake_latency_ms: None,
            frozen_duration_ms: None,
        }
    }

    /// 設定套件與 uid。
    pub fn with_app(mut self, package: impl Into<String>, uid: u32) -> Self {
        self.package = Some(package.into());
        self.uid = Some(uid);
        self
    }

    /// 設定結果字串（`ok`／錯誤碼）。
    pub fn with_result(mut self, result: impl Into<String>) -> Self {
        self.result = Some(result.into());
        self
    }

    /// 設定原因。
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// 一行文字（給檔案日誌；不含完整 JSON）。
    pub fn summary(&self) -> String {
        let mut text = self.action.as_str().to_string();
        if let Some(package) = &self.package {
            text.push_str(&format!(" package={package}"));
        }
        if let Some(uid) = self.uid {
            text.push_str(&format!(" uid={uid}"));
        }
        if let Some(reason) = &self.reason {
            text.push_str(&format!(" reason={reason}"));
        }
        if let Some(result) = &self.result {
            text.push_str(&format!(" result={result}"));
        }
        if let Some(elapsed) = self.elapsed_ms {
            text.push_str(&format!(" elapsed_ms={elapsed}"));
        }
        if let Some(latency) = self.wake_latency_ms {
            text.push_str(&format!(" wake_latency_ms={latency}"));
        }
        text
    }
}

str_enum! {
    /// 診斷問題（UI 橫幅；契約 §5.2 `IssueCode`）。
    pub enum IssueCode {
        RootListUnavailable => "root_list_unavailable",
        RootListEmpty => "root_list_empty",
        OemFreezerConflict => "oem_freezer_conflict",
        ConfigInvalid => "config_invalid",
        StateCorrupt => "state_corrupt",
        EngineUnavailable => "engine_unavailable",
        SafeMode => "safe_mode",
        PkgCacheStale => "pkg_cache_stale",
        L5Unavailable => "l5_unavailable",
        SelinuxDenied => "selinux_denied",
        BinderIoctlUnsupported => "binder_ioctl_unsupported",
    }
}

str_enum! {
    /// 診斷嚴重度。
    pub enum Severity {
        Info => "info",
        Warn => "warn",
        Error => "error",
    }
}

str_enum! {
    /// 螢幕策略（契約 §6.2）。
    pub enum ScreenPolicy {
        FreezeAlways => "freeze_always",
        ScreenOffOnly => "screen_off_only",
    }
}

str_enum! {
    /// 引擎偏好（契約 §6.2；`sigstop` 不在其中，需另外開啟）。
    pub enum EnginePreference {
        Auto => "auto",
        CgroupV2Binder => "cgroup_v2_binder",
        CgroupV1Binder => "cgroup_v1_binder",
        FrameworkAssist => "framework_assist",
    }
}

str_enum! {
    /// 解凍順序（契約 D1；預設跟 AOSP 一致）。
    pub enum UnfreezeOrder {
        BinderFirst => "binder_first",
        CgroupFirst => "cgroup_first",
    }
}

str_enum! {
    /// UI 語言（契約 §6.2；含大小寫，不能用 `rename_all`）。
    pub enum UiLanguage {
        Auto => "auto",
        ZhTw => "zh-TW",
        ZhCn => "zh-CN",
        En => "en",
    }
}

str_enum! {
    /// 減少動效（契約 §14.4）。
    pub enum ReducedMotion {
        Auto => "auto",
        On => "on",
        Off => "off",
    }
}

str_enum! {
    /// 日誌等級（契約 §12.1）。
    pub enum LogLevel {
        Error => "error",
        Warn => "warn",
        Info => "info",
        Debug => "debug",
    }
}

/// `AppKey`：一個安裝在使用者空間的套件實例。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AppKey {
    pub package: String,
    pub uid: u32,
    pub user_id: u32,
}

impl AppKey {
    /// 由套件名與 uid 建立；`user_id = uid / 100000`（多用戶）。
    pub fn new(package: impl Into<String>, uid: u32) -> Self {
        AppKey {
            package: package.into(),
            uid,
            user_id: app_id_user(uid),
        }
    }

    /// `app_id = uid % 100000`（契約 §5）。
    pub fn app_id(&self) -> u32 {
        app_id(self.uid)
    }
}

/// `uid % 100000`。
pub fn app_id(uid: u32) -> u32 {
    uid % 100_000
}

/// `uid / 100000`（user 0 為 0）。
pub fn user_id(uid: u32) -> u32 {
    uid / 100_000
}

/// 內部別名，保持 `AppKey::new` 可讀性。
fn app_id_user(uid: u32) -> u32 {
    user_id(uid)
}

/// 系統 uid 判定：`app_id < 10000` 或落在 isolated 區間 `90000..=99999`。
///
/// isolated 進程不單獨處理（契約 L1：隨宿主 App 一起），因此這裡回 `true`
/// 代表「不可作為凍結單位」。
pub fn is_system_or_isolated_uid(uid: u32) -> bool {
    let aid = app_id(uid);
    aid < 10_000 || (90_000..=99_999).contains(&aid)
}

/// 單一進程的快照（一次 tick 內有效）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcInfo {
    pub pid: i32,
    /// `/proc/<pid>/stat` 第 22 欄：防 PID 重用（契約 D11 / R4）。
    pub starttime_ticks: u64,
    pub oom_score_adj: i32,
    pub rss_kb: u64,
    /// utime+stime 換算成毫秒。
    pub cpu_ms: u64,
    /// 是否出現在 top-app cpuset。
    pub in_top_app_cpuset: bool,
    /// `/proc/<pid>/fd` 是否含 binder（用於 D21 判定與 SIGSTOP 適用性）。
    pub has_binder: bool,
    /// 完整進程名：`/proc/<pid>/cmdline` 第一個參數（Android 為套件名或
    /// `pkg:suffix`，例如 `com.example.app:push`）；取不到時退回
    /// `/proc/<pid>/status` 的 `Name:`（會被內核截斷為 15 字元）。
    #[serde(default)]
    pub process_name: String,
    /// 掃描階段就已判定的保護原因（`None` = 一般進程）。
    #[serde(default)]
    pub runtime_protected: Option<RuntimeProtection>,
}

impl ProcInfo {
    /// 是否為「快取應用」等級（adj >= 900）。
    pub fn is_cached(&self) -> bool {
        self.oom_score_adj >= adj::CACHED_APP_MIN_ADJ
    }

    /// 進程識別鍵。
    pub fn key(&self) -> (i32, u64) {
        (self.pid, self.starttime_ticks)
    }
}

/// 一個 App 在某一 tick 的完整快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub key: AppKey,
    pub label: Option<String>,
    pub procs: Vec<ProcInfo>,
    /// 進程集合指紋（見 [`fingerprint`]）。
    pub fingerprint: u64,
    pub ts_ms: u64,
}

impl AppSnapshot {
    /// 建立快照並自動計算指紋。
    pub fn new(key: AppKey, label: Option<String>, mut procs: Vec<ProcInfo>, ts_ms: u64) -> Self {
        procs.sort_by_key(|p| p.pid);
        let fingerprint = fingerprint(&procs.iter().map(ProcInfo::key).collect::<Vec<_>>());
        AppSnapshot {
            key,
            label,
            procs,
            fingerprint,
            ts_ms,
        }
    }

    /// 空快照（App 沒有進程時使用）。
    pub fn empty(key: AppKey, ts_ms: u64) -> Self {
        AppSnapshot {
            key,
            label: None,
            procs: Vec::new(),
            fingerprint: fingerprint(&[]),
            ts_ms,
        }
    }

    /// 是否所有進程都達「快取」門檻（L4／I7：全部滿足才可以凍結）。
    ///
    /// 空集合回 `false`（沒有進程就不是候選）。
    pub fn all_cached(&self) -> bool {
        !self.procs.is_empty() && self.procs.iter().all(ProcInfo::is_cached)
    }

    /// 是否有任何進程在 top-app cpuset（L4 輔助判據／T3）。
    pub fn any_in_top_app(&self) -> bool {
        self.procs.iter().any(|p| p.in_top_app_cpuset)
    }

    /// 最小 adj（判斷 `foreground` 用）。
    pub fn min_adj(&self) -> Option<i32> {
        self.procs.iter().map(|p| p.oom_score_adj).min()
    }

    /// RSS 合計（KB）。
    pub fn rss_kb_total(&self) -> u64 {
        self.procs.iter().map(|p| p.rss_kb).sum()
    }

    /// CPU 時間合計（毫秒，凍結前的移動平均來源）。
    pub fn cpu_ms_total(&self) -> u64 {
        self.procs.iter().map(|p| p.cpu_ms).sum()
    }

    /// 進程 pid 清單（給 CLI／JSON）。
    pub fn pids(&self) -> Vec<i32> {
        self.procs.iter().map(|p| p.pid).collect()
    }

    /// `(pid, starttime)` 清單（凍結/解凍/校驗的唯一識別）。
    pub fn proc_keys(&self) -> Vec<(i32, u64)> {
        self.procs.iter().map(ProcInfo::key).collect()
    }
}

/// 進程集合指紋：FNV-1a 64，輸入為排序後的 `(pid, starttime)`。
///
/// 契約 D5 的重點是「pid 重用」：只比對 pid 會把「舊進程死掉、新進程拿到同
/// 一個 pid」誤判為「沒變」，因此 starttime 必須一起算。
pub fn fingerprint(pids: &[(i32, u64)]) -> u64 {
    let mut sorted = pids.to_vec();
    sorted.sort_unstable();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (pid, starttime) in sorted {
        for byte in pid
            .to_le_bytes()
            .iter()
            .chain(starttime.to_le_bytes().iter())
        {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

/// 指紋的 16 進位字串（`frozen.state` 內使用，避免 JSON 數字精度問題）。
pub fn fingerprint_hex(value: u64) -> String {
    format!("{value:016x}")
}

/// 解析指紋字串。
pub fn parse_fingerprint_hex(text: &str) -> Option<u64> {
    if text.len() != 16 {
        return None;
    }
    u64::from_str_radix(text, 16).ok()
}

/// 退避策略（由 `settings.backoff` 轉成毫秒後傳入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffPolicy {
    pub base_ms: u64,
    pub multiplier: u64,
    pub max_ms: u64,
    pub max_failures: u32,
}

impl BackoffPolicy {
    /// 預設：5s → 15s → 60s → 300s，5 次後列入 `blocked_this_boot`。
    pub fn default_policy() -> Self {
        BackoffPolicy {
            base_ms: 5_000,
            multiplier: 3,
            max_ms: 300_000,
            max_failures: 5,
        }
    }

    /// 第 `failures` 次失敗後要等多久（`failures` 從 1 開始）。
    pub fn delay_ms(&self, failures: u32) -> u64 {
        if failures == 0 {
            return 0;
        }
        let base = self.base_ms.max(1);
        let mult = self.multiplier.max(1);
        let max = self.max_ms.max(base);
        let mut delay = base;
        for _ in 1..failures {
            delay = delay.saturating_mul(mult);
            if delay >= max {
                return max;
            }
        }
        delay.min(max)
    }

    /// 是否已達「本次開機不再嘗試」的門檻。
    pub fn exhausted(&self, failures: u32) -> bool {
        failures >= self.max_failures.max(1)
    }
}

/// 產生對外視圖所需的統計與設定值（避免 `to_view` 參數爆炸）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewStats {
    /// `settings.grace_seconds × 1000`。
    pub grace_ms: u64,
    pub wake_count_24h: u32,
    pub sync_recv_count: u32,
    pub is_whitelisted: bool,
    pub root_inherit: bool,
}

/// 每個 App 的執行期紀錄（由 daemon 持有並修改；本層只提供純轉換）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppRecord {
    pub key: AppKey,
    pub label: Option<String>,
    pub state: AppState,
    pub protection_sources: Vec<ProtectionSource>,
    /// 寬限期起算時間（adj 首次全部 >= 900 的時刻）。
    pub grace_started_ms: Option<u64>,
    /// 解凍後的再進入冷卻結束時間。
    pub cooldown_until_ms: Option<u64>,
    /// 退避結束時間。
    pub backoff_until_ms: Option<u64>,
    /// 最近一次失敗階段（給 UI 顯示原因）。
    pub backoff_reason: Option<FailStage>,
    pub fail_count: u32,
    /// L5 豁免結束時間。
    pub exempt_until_ms: Option<u64>,
    pub exempt_reason: Option<ExemptReason>,
    /// 凍結開始時間。
    pub frozen_since_ms: Option<u64>,
    pub engine: Option<EngineKind>,
    /// 上次成功凍結時的進程集合指紋。
    pub last_fingerprint: Option<u64>,
    /// 最後一次觀察到的進程數（UI 顯示用）。
    pub proc_count: u32,
}

impl AppRecord {
    /// 新記錄：狀態 `unknown`，尚未起算寬限期。
    pub fn new(key: AppKey, label: Option<String>) -> Self {
        AppRecord {
            key,
            label,
            state: AppState::Unknown,
            protection_sources: Vec::new(),
            grace_started_ms: None,
            cooldown_until_ms: None,
            backoff_until_ms: None,
            backoff_reason: None,
            fail_count: 0,
            exempt_until_ms: None,
            exempt_reason: None,
            frozen_since_ms: None,
            engine: None,
            last_fingerprint: None,
            proc_count: 0,
        }
    }

    /// 清空寬限期計時（adj 掉回 < 900 或進程集合改變時呼叫）。
    pub fn reset_grace(&mut self) {
        self.grace_started_ms = None;
    }

    /// 開始（或維持）寬限期計時。
    pub fn enter_grace(&mut self, now_ms: u64) {
        if self.grace_started_ms.is_none() {
            self.grace_started_ms = Some(now_ms);
        }
    }

    /// 距離可以凍結還差幾毫秒（未起算回 `grace_ms`）。
    pub fn grace_remaining_ms(&self, now_ms: u64, grace_ms: u64) -> u64 {
        match self.grace_started_ms {
            None => grace_ms,
            Some(start) => grace_ms.saturating_sub(now_ms.saturating_sub(start)),
        }
    }

    /// 寬限期是否已滿（未起算一律 `false`）。
    pub fn grace_met(&self, now_ms: u64, grace_ms: u64) -> bool {
        match self.grace_started_ms {
            None => false,
            Some(start) => now_ms.saturating_sub(start) >= grace_ms,
        }
    }

    /// 是否仍在「解凍後再進入」冷卻期（契約 L6）。
    pub fn in_cooldown(&self, now_ms: u64) -> bool {
        matches!(self.cooldown_until_ms, Some(until) if now_ms < until)
    }

    /// 是否仍在退避期。
    pub fn in_backoff(&self, now_ms: u64) -> bool {
        matches!(self.backoff_until_ms, Some(until) if now_ms < until)
    }

    /// 是否仍在 L5 豁免期。
    pub fn in_exemption(&self, now_ms: u64) -> bool {
        matches!(self.exempt_until_ms, Some(until) if now_ms < until)
    }

    /// 登記一次凍結失敗：更新計數、退避時間，必要時升級為 `blocked_this_boot`。
    ///
    /// 回傳 `true` 表示本次開機不再嘗試（呼叫端負責寫日誌與 UI）。
    pub fn register_failure(
        &mut self,
        now_ms: u64,
        stage: FailStage,
        policy: &BackoffPolicy,
    ) -> bool {
        self.fail_count = self.fail_count.saturating_add(1);
        self.backoff_reason = Some(stage);
        self.reset_grace();
        if policy.exhausted(self.fail_count) {
            self.state = AppState::BlockedThisBoot;
            self.backoff_until_ms = None;
            return true;
        }
        self.state = AppState::Backoff;
        self.backoff_until_ms = Some(now_ms.saturating_add(policy.delay_ms(self.fail_count)));
        false
    }

    /// 成功凍結後重置失敗計數與退避（契約 §9.2：成功一次即歸零）。
    pub fn clear_failures(&mut self) {
        self.fail_count = 0;
        self.backoff_until_ms = None;
        self.backoff_reason = None;
    }

    /// 產生對外 JSON 視圖（契約 §10.5.2 的 `entries[]`）。
    pub fn to_view(
        &self,
        procs: &[ProcInfo],
        now_ms: u64,
        stats: &ViewStats,
        frozen_pids: &[i32],
    ) -> AppView {
        let pids: Vec<i32> = procs.iter().map(|p| p.pid).collect();
        let processes: Vec<ProcView> = procs
            .iter()
            .map(|proc| ProcView {
                pid: proc.pid,
                process_name: proc.process_name.clone(),
                oom_score_adj: proc.oom_score_adj,
                rss_kb: proc.rss_kb,
                frozen: frozen_pids.contains(&proc.pid),
            })
            .collect();
        let mut detail = Map::new();
        match self.state {
            AppState::GraceCountdown => {
                detail.insert(
                    "remaining_ms".into(),
                    json!(self.grace_remaining_ms(now_ms, stats.grace_ms)),
                );
            }
            AppState::Frozen => {
                detail.insert("frozen_since_ts_ms".into(), json!(self.frozen_since_ms));
            }
            AppState::ExemptActive => {
                if let Some(reason) = self.exempt_reason {
                    detail.insert("exempt_reason".into(), json!(reason.as_str()));
                }
                detail.insert(
                    "remaining_ms".into(),
                    json!(self.remaining(now_ms, self.exempt_until_ms)),
                );
            }
            AppState::Backoff | AppState::BlockedThisBoot => {
                if let Some(stage) = self.backoff_reason {
                    detail.insert("backoff_reason".into(), json!(stage.as_str()));
                }
                detail.insert("failure_count".into(), json!(self.fail_count));
                if let Some(until) = self.backoff_until_ms {
                    detail.insert(
                        "remaining_ms".into(),
                        json!(self.remaining(now_ms, Some(until))),
                    );
                }
            }
            _ => {}
        }

        AppView {
            package: self.key.package.clone(),
            label: self.label.clone(),
            uid: self.key.uid,
            user_id: self.key.user_id,
            app_id: self.key.app_id(),
            pids,
            processes,
            process_count: procs.len() as u32,
            state: self.state,
            state_detail: Value::Object(detail),
            protection_sources: self.protection_sources.clone(),
            engine: self.engine,
            frozen_duration_ms: if self.state.is_frozen() {
                self.frozen_since_ms
                    .map(|since| now_ms.saturating_sub(since))
            } else {
                None
            },
            grace_remaining_ms: if self.state == AppState::GraceCountdown {
                Some(self.grace_remaining_ms(now_ms, stats.grace_ms))
            } else {
                None
            },
            rss_kb_total: procs.iter().map(|p| p.rss_kb).sum(),
            wake_count_24h: stats.wake_count_24h,
            sync_recv_count: stats.sync_recv_count,
            is_whitelisted: stats.is_whitelisted,
            root_inherit: stats.root_inherit,
            would_freeze: self.state == AppState::WouldFreeze,
        }
    }

    fn remaining(&self, now_ms: u64, until: Option<u64>) -> u64 {
        match until {
            Some(t) => t.saturating_sub(now_ms),
            None => 0,
        }
    }
}

/// 單一進程的對外視圖（契約 §10.5.2 的 `processes[]` 元素）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcView {
    pub pid: i32,
    pub process_name: String,
    pub oom_score_adj: i32,
    pub rss_kb: u64,
    /// 該進程目前是否被我方凍結（以 `frozen.state` 為準）。
    pub frozen: bool,
}

/// 扁平進程視圖（契約 §10.5.11 `list-processes`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlatProcView {
    pub package: String,
    pub uid: u32,
    pub pid: i32,
    pub process_name: String,
    pub oom_score_adj: i32,
    pub rss_kb: u64,
    pub frozen: bool,
}

impl FlatProcView {
    /// 由 App 視圖的單一進程組成扁平項目。
    pub fn from_view(package: &str, uid: u32, proc: &ProcView) -> Self {
        FlatProcView {
            package: package.to_string(),
            uid,
            pid: proc.pid,
            process_name: proc.process_name.clone(),
            oom_score_adj: proc.oom_score_adj,
            rss_kb: proc.rss_kb,
            frozen: proc.frozen,
        }
    }
}

/// 對外 App 視圖（契約 §10.5.2）。欄位順序即 JSON 輸出順序。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppView {
    pub package: String,
    pub label: Option<String>,
    pub uid: u32,
    pub user_id: u32,
    pub app_id: u32,
    pub pids: Vec<i32>,
    /// 逐進程明細（契約 §10.5.2 的 `processes[]`）。
    pub processes: Vec<ProcView>,
    pub process_count: u32,
    pub state: AppState,
    pub state_detail: Value,
    pub protection_sources: Vec<ProtectionSource>,
    pub engine: Option<EngineKind>,
    pub frozen_duration_ms: Option<u64>,
    pub grace_remaining_ms: Option<u64>,
    pub rss_kb_total: u64,
    pub wake_count_24h: u32,
    pub sync_recv_count: u32,
    pub is_whitelisted: bool,
    pub root_inherit: bool,
    pub would_freeze: bool,
}

/// 過濾器判定結果（契約 §4.8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Hit { layer: Layer, reason: &'static str },
    Unknown { layer: Layer },
}

impl Verdict {
    /// 是否放行。
    pub fn is_pass(self) -> bool {
        matches!(self, Verdict::Pass)
    }

    /// 是否「命中 → 不凍結」（含 Unknown，依 I2 失敗保守）。
    pub fn blocks(self) -> bool {
        !self.is_pass()
    }

    /// 命中的層（`Pass` 回 `None`）。
    pub fn layer(self) -> Option<Layer> {
        match self {
            Verdict::Pass => None,
            Verdict::Hit { layer, .. } | Verdict::Unknown { layer } => Some(layer),
        }
    }

    /// 人類可讀原因（寫入 `state_detail.reason` 或日誌）。
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Verdict::Hit { reason, .. } => Some(reason),
            _ => None,
        }
    }
}

/// 凍結計畫：一次凍結要處理的全部進程。
#[derive(Debug, Clone)]
pub struct FreezePlan {
    pub app: AppKey,
    pub pids: Vec<(i32, u64)>,
    pub engine: EngineKind,
    pub fingerprint: u64,
}

impl FreezePlan {
    /// 由快照建立；進程為空時回 `None`（沒有可凍結對象）。
    pub fn from_snapshot(snap: &AppSnapshot, engine: EngineKind) -> Option<Self> {
        let pids = snap.proc_keys();
        if pids.is_empty() {
            return None;
        }
        Some(FreezePlan {
            app: snap.key.clone(),
            pids,
            engine,
            fingerprint: snap.fingerprint,
        })
    }
}

/// 凍結結果。
#[derive(Debug, Clone)]
pub struct FreezeReport {
    pub app: AppKey,
    pub frozen_pids: Vec<i32>,
    pub elapsed_ms: u64,
}

/// 解凍失敗項目（契約 §10.5.7 的 `failed[]`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnfreezeFailure {
    pub pid: i32,
    pub code: String,
    pub message: String,
}

/// 解凍結果。
#[derive(Debug, Clone)]
pub struct UnfreezeReport {
    pub app: AppKey,
    pub unfrozen_pids: Vec<i32>,
    pub failed: Vec<UnfreezeFailure>,
    pub elapsed_ms: u64,
    /// 該 App 本來就不在凍結狀態（例如被別人先解凍）。
    pub already_unfrozen: bool,
}

/// Binder 凍結統計（`BINDER_GET_FROZEN_INFO` 的回傳，契約 §9.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenInfo {
    pub pid: i32,
    /// bit0 = 凍結後收到同步交易；bit1 = 凍結期間有新 pending 同步交易。
    pub sync_recv: u32,
    /// 凍結後收到的非同步交易數。
    pub async_recv: u32,
}

impl FrozenInfo {
    /// 是否收到同步交易（T2 的嚴重訊號）。
    pub fn has_sync(&self) -> bool {
        self.sync_recv != 0
    }

    /// 是否收到非同步交易（T2 的暫時喚醒訊號）。
    pub fn has_async(&self) -> bool {
        self.async_recv != 0
    }
}

/// `state/frozen.state` 的單一進程記錄（契約 §6.5）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrozenProc {
    pub pid: i32,
    pub starttime_ticks: u64,
    #[serde(default)]
    pub binder_frozen: bool,
    #[serde(default)]
    pub cgroup_frozen: bool,
    #[serde(default)]
    pub sigstop: bool,
}

/// `state/frozen.state` 的單一 App 記錄。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrozenEntry {
    pub package: String,
    pub uid: u32,
    pub engine: EngineKind,
    pub frozen_ts_ms: u64,
    /// 16 進位字串（避免 JSON 精度問題）。
    pub fingerprint: String,
    pub procs: Vec<FrozenProc>,
    #[serde(default)]
    pub rss_kb: u64,
    #[serde(default)]
    pub cpu_ms_before: u64,
}

impl FrozenEntry {
    /// 取指紋數值。
    pub fn fingerprint_value(&self) -> Option<u64> {
        parse_fingerprint_hex(&self.fingerprint)
    }

    /// 有效 pid 清單。
    pub fn pids(&self) -> Vec<i32> {
        self.procs.iter().map(|p| p.pid).collect()
    }
}

/// `state/frozen.state` 檔案結構（契約 §6.5）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrozenStateFile {
    pub schema_version: u32,
    pub boot_id: String,
    pub written_ts_ms: u64,
    pub daemon_pid: u32,
    #[serde(default)]
    pub entries: Vec<FrozenEntry>,
}

impl FrozenStateFile {
    /// 空白狀態（第一次啟動或 boot_id 不符時使用）。
    pub fn empty(boot_id: impl Into<String>, now_ms: u64, daemon_pid: u32) -> Self {
        FrozenStateFile {
            schema_version: crate::error::SCHEMA_VERSION,
            boot_id: boot_id.into(),
            written_ts_ms: now_ms,
            daemon_pid,
            entries: Vec::new(),
        }
    }

    /// 依套件名尋找。
    pub fn find(&self, package: &str) -> Option<&FrozenEntry> {
        self.entries.iter().find(|e| e.package == package)
    }

    /// 依套件名移除並回傳。
    pub fn remove(&mut self, package: &str) -> Option<FrozenEntry> {
        match self.entries.iter().position(|e| e.package == package) {
            Some(idx) => Some(self.entries.remove(idx)),
            None => None,
        }
    }

    /// 插入或覆蓋（同一套件只保留一筆）。
    pub fn upsert(&mut self, entry: FrozenEntry) {
        self.remove(&entry.package);
        self.entries.push(entry);
    }

    /// 所有進程的 `(uid, pid, starttime)`，供解凍與 guardian 使用。
    pub fn effective_pids(&self) -> Vec<(u32, i32, u64)> {
        let mut out = Vec::new();
        for entry in &self.entries {
            for proc in &entry.procs {
                out.push((entry.uid, proc.pid, proc.starttime_ticks));
            }
        }
        out
    }
}

/// 喚醒事件：T1／T2／T3 命中後產生，由 daemon 轉成解凍動作並記統計。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeEvent {
    pub app: AppKey,
    pub pid: i32,
    pub reason: WakeReason,
    /// 事件時間（epoch ms）；解凍延遲由 daemon 用 `now - ts_ms` 計算。
    pub ts_ms: u64,
}

impl WakeEvent {
    /// 統計分桶鍵（只有五個 T1~T4 原因有桶）。
    pub fn bucket(&self) -> Option<&'static str> {
        self.reason.bucket()
    }
}

/// 單一 App 的統計（契約 §12.3 `per_app`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppStat {
    pub freeze_count: u64,
    pub wake_count_total: u64,
    pub wake_count_24h: u32,
    pub sync_recv_count: u32,
    pub async_recv_count: u32,
    pub last_freeze_ts_ms: Option<u64>,
    pub last_wake_ts_ms: Option<u64>,
    pub last_wake_reason: Option<WakeReason>,
    /// 凍結前 CPU 速率移動平均（千分之一百分比；`5000` = 5.00%）。
    pub cpu_rate_milli_pct: u32,
    /// 最近喚醒時間戳（環形，上限由 `stats` 控制），用來算真正的 24h 滾動窗。
    #[serde(default)]
    pub wake_ts: Vec<u64>,
}

impl AppStat {
    /// 登記一次喚醒（含 24h 窗與原因）。
    pub fn record_wake(&mut self, reason: WakeReason, now_ms: u64) {
        self.wake_count_total = self.wake_count_total.saturating_add(1);
        self.wake_count_24h = self.wake_count_24h.saturating_add(1);
        self.last_wake_ts_ms = Some(now_ms);
        self.last_wake_reason = Some(reason);
        self.wake_ts.push(now_ms);
    }

    /// 修剪 24h 窗外的喚醒時間戳，並重算 `wake_count_24h`。
    ///
    /// `max_entries` 同時限制環形大小（避免極端情況下 JSON 無限長大）。
    pub fn prune_wakes(&mut self, now_ms: u64, window_ms: u64, max_entries: usize) {
        let cutoff = now_ms.saturating_sub(window_ms);
        self.wake_ts.retain(|ts| *ts >= cutoff);
        if self.wake_ts.len() > max_entries {
            let overflow = self.wake_ts.len() - max_entries;
            self.wake_ts.drain(0..overflow);
        }
        self.wake_count_24h = self.wake_ts.len().min(u32::MAX as usize) as u32;
    }

    /// 登記一次凍結。
    pub fn record_freeze(&mut self, now_ms: u64) {
        self.freeze_count = self.freeze_count.saturating_add(1);
        self.last_freeze_ts_ms = Some(now_ms);
    }
}

/// 診斷問題（UI 橫幅）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    pub code: IssueCode,
    pub severity: Severity,
    pub message: String,
}

impl Issue {
    pub fn new(code: IssueCode, severity: Severity, message: impl Into<String>) -> Self {
        Issue {
            code,
            severity,
            message: message.into(),
        }
    }

    /// 建立錯誤級問題。
    pub fn error(code: IssueCode, message: impl Into<String>) -> Self {
        Issue::new(code, Severity::Error, message)
    }

    /// 建立警告級問題。
    pub fn warn(code: IssueCode, message: impl Into<String>) -> Self {
        Issue::new(code, Severity::Warn, message)
    }
}

/// 把 `AppState` 字串轉回列舉（給 CLI/前端傳入時用）；錯誤訊息為繁中。
pub fn parse_app_state(text: &str) -> Result<AppState> {
    AppState::parse(text).ok_or_else(|| {
        AppError::new(ErrorCode::EUsage, format!("未知的 App 狀態：{text}"))
            .with_detail("value", json!(text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: i32, start: u64, oom: i32, rss: u64, top: bool, binder: bool) -> ProcInfo {
        ProcInfo {
            pid,
            starttime_ticks: start,
            oom_score_adj: oom,
            rss_kb: rss,
            cpu_ms: 10,
            in_top_app_cpuset: top,
            has_binder: binder,
            process_name: String::new(),
            runtime_protected: None,
        }
    }

    #[test]
    fn all_enums_roundtrip_through_their_strings() {
        fn check<T: Copy + PartialEq + std::fmt::Debug>(
            all: &[T],
            to: fn(T) -> &'static str,
            from: fn(&str) -> Option<T>,
        ) {
            for value in all {
                let s = to(*value);
                assert!(!s.is_empty());
                assert!(
                    s.chars().all(|c| c.is_ascii_lowercase()
                        || c.is_ascii_digit()
                        || c == '_'
                        || c == '-'),
                    "字串含非預期字元：{s}"
                );
                assert_eq!(from(s), Some(*value), "無法反查：{s}");
            }
        }
        check(AppState::ALL, AppState::as_str, AppState::parse);
        check(EngineKind::ALL, EngineKind::as_str, EngineKind::parse);
        check(Mode::ALL, Mode::as_str, Mode::parse);
        check(DaemonStatus::ALL, DaemonStatus::as_str, DaemonStatus::parse);
        check(RootKind::ALL, RootKind::as_str, RootKind::parse);
        check(
            ProtectionSource::ALL,
            ProtectionSource::as_str,
            ProtectionSource::parse,
        );
        check(ExemptReason::ALL, ExemptReason::as_str, ExemptReason::parse);
        check(WakeReason::ALL, WakeReason::as_str, WakeReason::parse);
        check(Layer::ALL, Layer::as_str, Layer::parse);
        check(FailStage::ALL, FailStage::as_str, FailStage::parse);
        check(IssueCode::ALL, IssueCode::as_str, IssueCode::parse);
        check(
            RuntimeProtection::ALL,
            RuntimeProtection::as_str,
            RuntimeProtection::parse,
        );
        check(Severity::ALL, Severity::as_str, Severity::parse);
    }

    #[test]
    fn enum_strings_match_contract_exactly() {
        assert_eq!(AppState::WouldFreeze.as_str(), "would_freeze");
        assert_eq!(AppState::ProtectedSelf.as_str(), "protected_self");
        assert_eq!(EngineKind::CgroupV2Binder.as_str(), "cgroup_v2_binder");
        assert_eq!(EngineKind::FrameworkAssist.as_str(), "framework_assist");
        assert_eq!(Mode::MonitorOnly.as_str(), "monitor_only");
        assert_eq!(RootKind::KernelSuNext.as_str(), "kernelsu_next");
        assert_eq!(RootKind::FolkPatch.as_str(), "folkpatch");
        assert_eq!(WakeReason::T2SyncRecv.as_str(), "t2_sync_recv");
        assert_eq!(ProtectionSource::SelfPkg.as_str(), "self");
        assert_eq!(Severity::Warn.as_str(), "warn");
    }

    #[test]
    fn config_enums_keep_case_sensitive_strings() {
        assert_eq!(UiLanguage::ZhTw.as_str(), "zh-TW");
        assert_eq!(UiLanguage::ZhCn.as_str(), "zh-CN");
        assert_eq!(UiLanguage::parse("zh-tw"), None, "語言代碼大小寫敏感");
        assert_eq!(UiLanguage::parse("zh-TW"), Some(UiLanguage::ZhTw));
        assert_eq!(ScreenPolicy::ScreenOffOnly.as_str(), "screen_off_only");
        assert_eq!(
            EnginePreference::CgroupV1Binder.as_str(),
            "cgroup_v1_binder"
        );
        assert_eq!(UnfreezeOrder::CgroupFirst.as_str(), "cgroup_first");
        assert_eq!(ReducedMotion::Off.as_str(), "off");
        assert_eq!(LogLevel::Debug.as_str(), "debug");
        assert_eq!(Mode::default(), Mode::MonitorOnly);
    }

    #[test]
    fn serde_uses_exact_strings_and_rejects_unknown() {
        let json = serde_json::to_string(&AppState::GraceCountdown).expect("序列化");
        assert_eq!(json, "\"grace_countdown\"");
        let back: AppState = serde_json::from_str("\"grace_countdown\"").expect("反序列化");
        assert_eq!(back, AppState::GraceCountdown);
        assert!(serde_json::from_str::<AppState>("\"nope\"").is_err());

        let m: Mode = serde_json::from_str("\"active\"").expect("mode");
        assert_eq!(m, Mode::Active);
        // 契約 §5.2 的 `none` 引擎值。
        let e: EngineKind = serde_json::from_str("\"none\"").expect("engine");
        assert_eq!(e, EngineKind::None);
    }

    #[test]
    fn uid_math_matches_android() {
        assert_eq!(app_id(10123), 10123);
        assert_eq!(app_id(101_0123), 10123);
        assert_eq!(user_id(10123), 0);
        assert_eq!(user_id(1_010_123), 10);
        assert_eq!(AppKey::new("com.example.app", 10234).app_id(), 10234);
        assert_eq!(AppKey::new("com.example.app", 1_010_234).user_id, 10);

        assert!(is_system_or_isolated_uid(1000));
        assert!(is_system_or_isolated_uid(1000 + 1_000_000));
        assert!(is_system_or_isolated_uid(90_000));
        assert!(is_system_or_isolated_uid(99_999));
        assert!(!is_system_or_isolated_uid(10_000));
        // user 1 的 app_id 1234 仍屬系統 UID 區間 → 視為不可凍結。
        assert!(is_system_or_isolated_uid(101_234));
        // user 10 的一般 App（app_id 10234）才是可處理對象。
        assert!(!is_system_or_isolated_uid(1_010_234));
    }

    #[test]
    fn fingerprint_ignores_order_but_not_starttime() {
        let a = fingerprint(&[(10, 100), (20, 200)]);
        let b = fingerprint(&[(20, 200), (10, 100)]);
        assert_eq!(a, b, "集合指紋不應受順序影響");
        let c = fingerprint(&[(10, 100), (20, 201)]);
        assert_ne!(a, c, "starttime 不同必須視為不同進程集合");
        let d = fingerprint(&[(11, 100), (20, 200)]);
        assert_ne!(a, d, "pid 不同必須視為不同");

        assert_eq!(fingerprint_hex(0xabc), "0000000000000abc");
        assert_eq!(parse_fingerprint_hex("0000000000000abc"), Some(0xabc));
        assert_eq!(parse_fingerprint_hex("abc"), None);
        assert_eq!(parse_fingerprint_hex("zzzzzzzzzzzzzzzz"), None);
    }

    #[test]
    fn snapshot_helpers() {
        let key = AppKey::new("com.example.app", 10234);
        let snap = AppSnapshot::new(
            key.clone(),
            Some("範例".into()),
            vec![
                proc(1, 10, 900, 1000, false, true),
                proc(2, 11, 950, 2000, false, true),
            ],
            5_000,
        );
        assert!(snap.all_cached());
        assert_eq!(snap.rss_kb_total(), 3000);
        assert_eq!(snap.pids(), vec![1, 2]);
        assert_eq!(snap.cpu_ms_total(), 20);
        assert!(!snap.any_in_top_app());
        assert_eq!(snap.min_adj(), Some(900));

        let one_fg = AppSnapshot::new(
            key.clone(),
            None,
            vec![
                proc(1, 10, 900, 1, false, true),
                proc(2, 11, 200, 1, true, true),
            ],
            5_000,
        );
        assert!(!one_fg.all_cached(), "任一進程 adj<900 就不可凍結（I7）");
        assert!(one_fg.any_in_top_app());

        let empty = AppSnapshot::empty(key, 0);
        assert!(!empty.all_cached(), "空集合不是候選");
        assert!(FreezePlan::from_snapshot(&empty, EngineKind::CgroupV2Binder).is_none());
        assert!(FreezePlan::from_snapshot(&snap, EngineKind::CgroupV2Binder).is_some());
    }

    #[test]
    fn backoff_sequence_follows_contract() {
        let policy = BackoffPolicy::default_policy();
        assert_eq!(policy.delay_ms(0), 0);
        assert_eq!(policy.delay_ms(1), 5_000);
        assert_eq!(policy.delay_ms(2), 15_000);
        assert_eq!(policy.delay_ms(3), 45_000);
        assert_eq!(policy.delay_ms(4), 135_000);
        assert_eq!(policy.delay_ms(5), 300_000, "上限 300s");
        assert_eq!(policy.delay_ms(99), 300_000);
        assert!(!policy.exhausted(4));
        assert!(policy.exhausted(5));
    }

    #[test]
    fn record_failure_then_success_clears() {
        let key = AppKey::new("com.example.app", 10234);
        let mut rec = AppRecord::new(key, None);
        let policy = BackoffPolicy::default_policy();
        rec.enter_grace(1_000);
        assert_eq!(rec.grace_remaining_ms(2_000, 10_000), 9_000);
        assert!(!rec.grace_met(2_000, 10_000));

        assert!(!rec.register_failure(10_000, FailStage::BinderPendingTxn, &policy));
        assert_eq!(rec.state, AppState::Backoff);
        assert_eq!(rec.fail_count, 1);
        assert_eq!(rec.backoff_until_ms, Some(15_000));
        assert!(rec.in_backoff(12_000));
        assert!(!rec.in_backoff(15_000));
        assert!(rec.grace_started_ms.is_none(), "失敗後必須重置寬限期");

        rec.clear_failures();
        assert_eq!(rec.fail_count, 0);
        assert!(rec.backoff_until_ms.is_none());
        assert!(rec.backoff_reason.is_none());

        // 連續失敗到上限 → blocked_this_boot。
        for i in 1..=5u32 {
            let blocked = rec.register_failure(20_000 * i as u64, FailStage::CgroupWrite, &policy);
            assert_eq!(blocked, i == 5, "第 5 次才進入 blocked_this_boot");
        }
        assert_eq!(rec.state, AppState::BlockedThisBoot);
        assert!(rec.backoff_until_ms.is_none());
    }

    #[test]
    fn view_shape_and_details() {
        let key = AppKey::new("com.example.app", 10234);
        let mut rec = AppRecord::new(key, Some("範例".into()));
        rec.state = AppState::Frozen;
        rec.frozen_since_ms = Some(1_000);
        rec.engine = Some(EngineKind::CgroupV2Binder);
        let stats = ViewStats {
            grace_ms: 10_000,
            wake_count_24h: 3,
            sync_recv_count: 1,
            is_whitelisted: false,
            root_inherit: true,
        };
        let view = rec.to_view(&[proc(7, 1, 950, 4096, false, true)], 2_500, &stats, &[7]);
        assert_eq!(view.package, "com.example.app");
        assert_eq!(view.app_id, 10234);
        assert_eq!(view.frozen_duration_ms, Some(1_500));
        assert_eq!(view.rss_kb_total, 4096);
        assert!(!view.would_freeze);
        assert!(view.state_detail.is_object());

        let value = serde_json::to_value(&view).expect("序列化");
        for key in [
            "package",
            "label",
            "uid",
            "user_id",
            "app_id",
            "pids",
            "processes",
            "process_count",
            "state",
            "state_detail",
            "protection_sources",
            "engine",
            "frozen_duration_ms",
            "grace_remaining_ms",
            "rss_kb_total",
            "wake_count_24h",
            "sync_recv_count",
            "is_whitelisted",
            "root_inherit",
            "would_freeze",
        ] {
            assert!(value.get(key).is_some(), "缺少欄位 {key}");
        }

        // processes[] 的每個元素都要有契約規定的欄位（§10.5.2）。
        let procs = value["processes"].as_array().expect("processes 必須是陣列");
        assert_eq!(procs.len(), 1);
        for key in ["pid", "process_name", "oom_score_adj", "rss_kb", "frozen"] {
            assert!(procs[0].get(key).is_some(), "processes[] 缺少欄位 {key}");
        }
        assert_eq!(procs[0]["frozen"], serde_json::json!(true));
        assert_eq!(value["process_count"], serde_json::json!(1));

        // 寬限期狀態要帶剩餘毫秒。
        let mut grace = AppRecord::new(AppKey::new("a.b", 10001), None);
        grace.state = AppState::GraceCountdown;
        grace.enter_grace(1_000);
        let v = grace.to_view(
            &[],
            4_000,
            &ViewStats {
                grace_ms: 10_000,
                ..ViewStats::default()
            },
            &[],
        );
        assert_eq!(v.state_detail["remaining_ms"], json!(7_000));

        // 退避狀態要帶原因與失敗次數。
        let mut off = AppRecord::new(AppKey::new("a.b", 10001), None);
        off.register_failure(
            1_000,
            FailStage::BinderIoctl,
            &BackoffPolicy::default_policy(),
        );
        let v = off.to_view(
            &[],
            2_000,
            &ViewStats {
                grace_ms: 10_000,
                ..ViewStats::default()
            },
            &[],
        );
        assert_eq!(v.state_detail["backoff_reason"], json!("binder_ioctl"));
        assert_eq!(v.state_detail["failure_count"], json!(1));
    }

    #[test]
    fn frozen_state_file_roundtrip() {
        let mut file = FrozenStateFile::empty("boot-uuid", 100, 4321);
        let entry = FrozenEntry {
            package: "com.example.app".into(),
            uid: 10234,
            engine: EngineKind::CgroupV2Binder,
            frozen_ts_ms: 90,
            fingerprint: fingerprint_hex(1234),
            procs: vec![FrozenProc {
                pid: 12001,
                starttime_ticks: 884422,
                binder_frozen: true,
                cgroup_frozen: true,
                sigstop: false,
            }],
            rss_kb: 98765,
            cpu_ms_before: 12800,
        };
        file.upsert(entry);
        let text = serde_json::to_string(&file).expect("序列化");
        let back: FrozenStateFile = serde_json::from_str(&text).expect("反序列化");
        assert_eq!(back.entries.len(), 1);
        assert_eq!(back.entries[0].fingerprint_value(), Some(1234));
        assert_eq!(back.effective_pids(), vec![(10234, 12001, 884422)]);
        assert!(back.find("com.example.app").is_some());
        assert!(back.find("nope").is_none());

        // upsert 同一套件不會重複。
        let mut file2 = back.clone();
        let mut again = file2.entries.remove(0);
        again.rss_kb = 1;
        file2.upsert(again);
        assert_eq!(file2.entries.len(), 1);
        assert_eq!(file2.entries[0].rss_kb, 1);
        let removed = file2.remove("com.example.app").expect("移除");
        assert_eq!(removed.package, "com.example.app");
        assert!(file2.entries.is_empty());
    }

    #[test]
    fn verdict_helpers() {
        let hit = Verdict::Hit {
            layer: Layer::L1System,
            reason: "core_package",
        };
        assert!(hit.blocks());
        assert!(!hit.is_pass());
        assert_eq!(hit.layer(), Some(Layer::L1System));
        assert_eq!(hit.reason(), Some("core_package"));
        let unknown = Verdict::Unknown {
            layer: Layer::L5Active,
        };
        assert!(unknown.blocks(), "未知必須視為阻擋（I2）");
        assert_eq!(unknown.reason(), None);
        assert!(Verdict::Pass.is_pass());
        assert_eq!(Verdict::Pass.layer(), None);
    }

    #[test]
    fn stat_counters() {
        let mut stat = AppStat::default();
        stat.record_freeze(1_000);
        stat.record_wake(WakeReason::T2AsyncRecv, 2_000);
        stat.record_wake(WakeReason::T1AdjDrop, 3_000);
        assert_eq!(stat.freeze_count, 1);
        assert_eq!(stat.wake_count_total, 2);
        assert_eq!(stat.wake_count_24h, 2);
        assert_eq!(stat.last_wake_ts_ms, Some(3_000));
        assert_eq!(stat.last_wake_reason, Some(WakeReason::T1AdjDrop));
        // 僅五個原因進桶。
        assert_eq!(WakeReason::T1AdjDrop.bucket(), Some("t1_adj_drop"));
        assert_eq!(WakeReason::Guardian.bucket(), None);
    }

    #[test]
    fn parse_state_error_is_usage() {
        let err = parse_app_state("보호").expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EUsage);
    }
}
