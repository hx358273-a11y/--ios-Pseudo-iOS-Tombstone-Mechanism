//! 設定檔與保護清單：`settings.json`、`whitelist.json`、`protected_core.json`。
//!
//! 契約對照：§6.1（whitelist）、§6.2（settings）、§6.3（protected_core）、§6.4（扁平 key）。
//!
//! 三條設計原則：
//! 1. **缺檔 = 用預設**（第一次安裝），並由呼叫端決定要不要寫回。
//! 2. **壞檔 = 錯誤**（`E_CONFIG_INVALID`），由 daemon 用 last-known-good 或進安全模式
//!    （契約 D4）。這裡不吞錯，因為「默默用預設值」會讓使用者以為設定生效了。
//! 3. **範圍檢查集中在 `validate()`**：`set-config` 與載入走同一套規則，避免
//!    「CLI 可以設 100、UI 只能設 60」這種不一致。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

use crate::error::{AppError, ErrorCode, Result, SCHEMA_VERSION};
use crate::model::{
    EnginePreference, LogLevel, Mode, ReducedMotion, ScreenPolicy, UiLanguage, UnfreezeOrder,
};
use crate::util::json;
use crate::util::valid_package;

/// `settings.json` 用不到這麼大的檔案；上限同時擋住惡意／損壞的大檔。
pub const SETTINGS_MAX_BYTES: u64 = 256 * 1024;
/// `whitelist.json` 上限（2000 筆 × 約 120 bytes 仍遠小於此）。
pub const WHITELIST_MAX_BYTES: u64 = 512 * 1024;
/// `protected_core.json` 上限。
pub const PROTECTED_CORE_MAX_BYTES: u64 = 256 * 1024;

// ---------------------------------------------------------------- settings --

/// 智慧豁免的各個子開關（契約 §6.2 `smart_exemption`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartExemption {
    pub enabled: bool,
    pub audio_playing: bool,
    pub media_session: bool,
    pub call_active: bool,
    pub camera_or_mic: bool,
    pub overlay_or_pip: bool,
    pub wakelock_held: bool,
    pub download_active: bool,
    pub bound_service: bool,
    pub accessibility_service: bool,
    pub notification_listener: bool,
    pub device_admin: bool,
    pub vpn_active: bool,
    pub fg_service_with_notification: bool,
}

impl SmartExemption {
    /// 某個豁免原因是否「目前啟用」。
    ///
    /// `ime_active`／`wallpaper`／`app_widget_host` 沒有獨立開關：輸入法與桌布
    /// 一旦被凍結會直接讓使用者無法操作，永遠視為啟用（契約 §7.4）。
    pub fn allows(&self, reason: crate::model::ExemptReason) -> bool {
        use crate::model::ExemptReason as R;
        if !self.enabled {
            return false;
        }
        match reason {
            R::AudioActive => self.audio_playing,
            R::MediaSessionActive => self.media_session,
            R::CallActive => self.call_active,
            R::CameraActive | R::MicActive => self.camera_or_mic,
            R::OverlayWindow => self.overlay_or_pip,
            R::WakelockHeld => self.wakelock_held,
            R::DownloadActive => self.download_active,
            R::BoundService => self.bound_service,
            R::AccessibilityService => self.accessibility_service,
            R::NotificationListener => self.notification_listener,
            R::DeviceAdmin => self.device_admin,
            R::VpnActive => self.vpn_active,
            R::FgServiceWithNotification => self.fg_service_with_notification,
            R::ImeActive | R::Wallpaper | R::AppWidgetHost => true,
        }
    }
}

impl Default for SmartExemption {
    fn default() -> Self {
        SmartExemption {
            enabled: true,
            audio_playing: true,
            media_session: true,
            call_active: true,
            camera_or_mic: true,
            overlay_or_pip: true,
            wakelock_held: true,
            download_active: true,
            bound_service: true,
            accessibility_service: true,
            notification_listener: true,
            device_admin: true,
            vpn_active: true,
            fg_service_with_notification: true,
        }
    }
}

/// T2 非同步交易的暫時喚醒（契約 §4.5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeOnAsync {
    pub enabled: bool,
    pub duration_seconds: u32,
    pub max_per_hour: u32,
}

impl Default for WakeOnAsync {
    fn default() -> Self {
        WakeOnAsync {
            enabled: true,
            duration_seconds: 5,
            max_per_hour: 30,
        }
    }
}

/// SIGSTOP 相容模式（契約 D10）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SigstopCfg {
    pub enabled: bool,
    pub ack_risk: bool,
}

/// 輪詢週期（契約 §6.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PollingCfg {
    pub main_tick_ms: u32,
    pub frozen_poll_ms: u32,
    pub idle_poll_ms: u32,
    pub screen_off_tick_ms: u32,
}

impl Default for PollingCfg {
    fn default() -> Self {
        PollingCfg {
            main_tick_ms: 1_000,
            frozen_poll_ms: 50,
            idle_poll_ms: 1_000,
            screen_off_tick_ms: 2_000,
        }
    }
}

/// 寬限期與再進入（契約 L6）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraceCfg {
    pub reentry_cooldown_seconds: u32,
}

impl Default for GraceCfg {
    fn default() -> Self {
        GraceCfg {
            reentry_cooldown_seconds: 10,
        }
    }
}

/// 退避（契約 §9.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackoffCfg {
    pub base_seconds: u32,
    pub multiplier: u32,
    pub max_seconds: u32,
    pub max_failures_per_boot: u32,
}

impl Default for BackoffCfg {
    fn default() -> Self {
        BackoffCfg {
            base_seconds: 5,
            multiplier: 3,
            max_seconds: 300,
            max_failures_per_boot: 5,
        }
    }
}

impl BackoffCfg {
    /// 轉成 [`crate::model::BackoffPolicy`]（毫秒）。
    pub fn to_policy(&self) -> crate::model::BackoffPolicy {
        crate::model::BackoffPolicy {
            base_ms: u64::from(self.base_seconds) * 1_000,
            multiplier: u64::from(self.multiplier),
            max_ms: u64::from(self.max_seconds) * 1_000,
            max_failures: self.max_failures_per_boot,
        }
    }
}

/// 凍結流程參數（契約 §9.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FreezerCfg {
    pub binder_timeout_ms: u32,
    pub verify_timeout_ms: u32,
    pub unfreeze_order: UnfreezeOrder,
}

impl Default for FreezerCfg {
    fn default() -> Self {
        FreezerCfg {
            binder_timeout_ms: 200,
            verify_timeout_ms: 200,
            unfreeze_order: UnfreezeOrder::BinderFirst,
        }
    }
}

/// L5 collector 參數（契約 D25）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct L5Cfg {
    pub ttl_ms: u32,
    pub min_interval_ms: u32,
    pub stale_ms: u32,
    pub dumpsys_timeout_ms: u32,
}

impl Default for L5Cfg {
    fn default() -> Self {
        L5Cfg {
            ttl_ms: 2_000,
            min_interval_ms: 2_000,
            stale_ms: 6_000,
            dumpsys_timeout_ms: 3_000,
        }
    }
}

/// Boot guard（契約 §8.4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BootGuardCfg {
    pub stable_seconds: u32,
    pub max_strikes: u32,
}

impl Default for BootGuardCfg {
    fn default() -> Self {
        BootGuardCfg {
            stable_seconds: 120,
            max_strikes: 3,
        }
    }
}

/// 灰度（契約 §6.2：只對清單內的 App 啟用凍結）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GrayscaleCfg {
    pub enabled: bool,
    pub packages: Vec<String>,
}

/// UI 設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiCfg {
    pub language: UiLanguage,
    pub liquid_glass: bool,
    pub reduced_motion: ReducedMotion,
}

impl Default for UiCfg {
    fn default() -> Self {
        UiCfg {
            language: UiLanguage::Auto,
            liquid_glass: true,
            reduced_motion: ReducedMotion::Auto,
        }
    }
}

/// 日誌設定（契約 §12.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogCfg {
    pub level: LogLevel,
    pub max_bytes: u64,
    pub max_files: u32,
}

impl Default for LogCfg {
    fn default() -> Self {
        LogCfg {
            level: LogLevel::Info,
            max_bytes: 524_288,
            max_files: 3,
        }
    }
}

/// IPC 設定（契約 D13）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct IpcCfg {
    pub allow_shell_uid: bool,
}

/// 統計設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatsCfg {
    pub flush_interval_ms: u32,
    pub window_ms: u64,
}

impl Default for StatsCfg {
    fn default() -> Self {
        StatsCfg {
            flush_interval_ms: 60_000,
            window_ms: 86_400_000,
        }
    }
}

/// `config/settings.json` 的完整內容（契約 §6.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema_version: u32,
    pub mode: Mode,
    pub grace_seconds: u32,
    pub smart_exemption: SmartExemption,
    pub exemption_delay_seconds: u32,
    pub wake_on_async: WakeOnAsync,
    pub screen_policy: ScreenPolicy,
    pub screen_off_delay_minutes: u32,
    pub engine_preference: EnginePreference,
    pub sigstop: SigstopCfg,
    pub polling: PollingCfg,
    pub grace: GraceCfg,
    pub backoff: BackoffCfg,
    pub freezer: FreezerCfg,
    pub l5: L5Cfg,
    pub boot_guard: BootGuardCfg,
    pub grayscale: GrayscaleCfg,
    pub ui: UiCfg,
    pub log: LogCfg,
    pub ipc: IpcCfg,
    pub stats: StatsCfg,
}

impl Default for Settings {
    /// 契約 §6.2 的預設值；`mode` 必須是 `monitor_only`（I5）。
    fn default() -> Self {
        Settings {
            schema_version: SCHEMA_VERSION,
            mode: Mode::MonitorOnly,
            grace_seconds: 10,
            smart_exemption: SmartExemption::default(),
            exemption_delay_seconds: 30,
            wake_on_async: WakeOnAsync::default(),
            screen_policy: ScreenPolicy::FreezeAlways,
            screen_off_delay_minutes: 5,
            engine_preference: EnginePreference::Auto,
            sigstop: SigstopCfg::default(),
            polling: PollingCfg::default(),
            grace: GraceCfg::default(),
            backoff: BackoffCfg::default(),
            freezer: FreezerCfg::default(),
            l5: L5Cfg::default(),
            boot_guard: BootGuardCfg::default(),
            grayscale: GrayscaleCfg::default(),
            ui: UiCfg::default(),
            log: LogCfg::default(),
            ipc: IpcCfg::default(),
            stats: StatsCfg::default(),
        }
    }
}

/// 建立 `E_CONFIG_RANGE` 錯誤（附 key／min／max／got）。
fn range_error(key: &str, min: u64, max: u64, got: u64) -> AppError {
    AppError::new(
        ErrorCode::EConfigRange,
        format!("{key} 必須介於 {min}~{max}，實際為 {got}"),
    )
    .with_detail("key", json!(key))
    .with_detail("min", json!(min))
    .with_detail("max", json!(max))
    .with_detail("got", json!(got))
}

/// 檢查 `[lo, hi]`；成功回原值。
fn in_range(key: &str, value: u64, lo: u64, hi: u64) -> Result<u64> {
    if value < lo || value > hi {
        return Err(range_error(key, lo, hi, value));
    }
    Ok(value)
}

fn parse_enum<T>(
    key: &str,
    raw: &str,
    parse: impl Fn(&str) -> Option<T>,
    allowed: &str,
) -> Result<T> {
    parse(raw).ok_or_else(|| {
        AppError::new(
            ErrorCode::EConfigRange,
            format!("{key} 只能是 {allowed}，實際為 {raw}"),
        )
        .with_detail("key", json!(key))
        .with_detail("allowed", json!(allowed))
        .with_detail("got", json!(raw))
    })
}

fn parse_bool_value(key: &str, raw: &str) -> Result<bool> {
    crate::util::parse_bool(raw).ok_or_else(|| {
        AppError::new(
            ErrorCode::EConfigRange,
            format!("{key} 必須是 true/false，實際為 {raw}"),
        )
        .with_detail("key", json!(key))
        .with_detail("got", json!(raw))
    })
}

fn parse_int_value(key: &str, raw: &str) -> Result<u64> {
    crate::util::parse_u64(raw).ok_or_else(|| {
        AppError::new(
            ErrorCode::EConfigRange,
            format!("{key} 必須是非負整數，實際為 {raw}"),
        )
        .with_detail("key", json!(key))
        .with_detail("got", json!(raw))
    })
}

impl Settings {
    /// 載入；缺檔回預設值。
    ///
    /// 缺 `schema_version` 或版本不符 → `E_CONFIG_INVALID`（不猜）。
    pub fn load(path: &Path) -> Result<Settings> {
        let Some(value) =
            json::read_json_file(path, SETTINGS_MAX_BYTES, ErrorCode::EConfigInvalid)?
        else {
            return Ok(Settings::default());
        };
        json::require_schema(&value, SCHEMA_VERSION)?;
        let settings: Settings =
            json::from_value(value, ErrorCode::EConfigInvalid, "settings.json")?;
        settings.validate()?;
        Ok(settings)
    }

    /// 原子寫入（權限 0600、縮排 2、結尾換行）。
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        let value = json::to_value(self)?;
        json::write_json_file(path, &value)
    }

    /// 完整範圍檢查。任何一項不合格即 `E_CONFIG_RANGE` / `E_SIGSTOP_NEED_ACK`。
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(AppError::new(
                ErrorCode::EConfigInvalid,
                format!("settings.schema_version 必須是 {SCHEMA_VERSION}"),
            )
            .with_detail("got", json!(self.schema_version)));
        }
        in_range("grace_seconds", u64::from(self.grace_seconds), 3, 60)?;
        in_range(
            "exemption_delay_seconds",
            u64::from(self.exemption_delay_seconds),
            0,
            600,
        )?;
        in_range(
            "wake_on_async.duration_seconds",
            u64::from(self.wake_on_async.duration_seconds),
            1,
            60,
        )?;
        in_range(
            "wake_on_async.max_per_hour",
            u64::from(self.wake_on_async.max_per_hour),
            1,
            600,
        )?;
        in_range(
            "screen_off_delay_minutes",
            u64::from(self.screen_off_delay_minutes),
            0,
            60,
        )?;
        in_range(
            "polling.main_tick_ms",
            u64::from(self.polling.main_tick_ms),
            500,
            5_000,
        )?;
        in_range(
            "polling.frozen_poll_ms",
            u64::from(self.polling.frozen_poll_ms),
            20,
            1_000,
        )?;
        in_range(
            "polling.idle_poll_ms",
            u64::from(self.polling.idle_poll_ms),
            500,
            5_000,
        )?;
        in_range(
            "polling.screen_off_tick_ms",
            u64::from(self.polling.screen_off_tick_ms),
            1_000,
            10_000,
        )?;
        in_range(
            "grace.reentry_cooldown_seconds",
            u64::from(self.grace.reentry_cooldown_seconds),
            0,
            600,
        )?;
        in_range(
            "backoff.base_seconds",
            u64::from(self.backoff.base_seconds),
            1,
            60,
        )?;
        in_range(
            "backoff.multiplier",
            u64::from(self.backoff.multiplier),
            2,
            5,
        )?;
        in_range(
            "backoff.max_seconds",
            u64::from(self.backoff.max_seconds),
            10,
            3_600,
        )?;
        in_range(
            "backoff.max_failures_per_boot",
            u64::from(self.backoff.max_failures_per_boot),
            1,
            20,
        )?;
        in_range(
            "freezer.binder_timeout_ms",
            u64::from(self.freezer.binder_timeout_ms),
            0,
            2_000,
        )?;
        in_range(
            "freezer.verify_timeout_ms",
            u64::from(self.freezer.verify_timeout_ms),
            50,
            2_000,
        )?;
        // L5：ttl >= 1000、interval >= 2000、stale >= ttl（契約 §6.2 的「固定下限」）。
        in_range("l5.ttl_ms", u64::from(self.l5.ttl_ms), 1_000, 60_000)?;
        in_range(
            "l5.min_interval_ms",
            u64::from(self.l5.min_interval_ms),
            2_000,
            60_000,
        )?;
        in_range("l5.stale_ms", u64::from(self.l5.stale_ms), 1_000, 120_000)?;
        if self.l5.stale_ms < self.l5.ttl_ms {
            return Err(AppError::new(
                ErrorCode::EConfigRange,
                "l5.stale_ms 必須不小於 l5.ttl_ms（否則快照會一產生就過期）",
            )
            .with_detail("stale_ms", json!(self.l5.stale_ms))
            .with_detail("ttl_ms", json!(self.l5.ttl_ms)));
        }
        in_range(
            "l5.dumpsys_timeout_ms",
            u64::from(self.l5.dumpsys_timeout_ms),
            500,
            8_000,
        )?;
        in_range(
            "boot_guard.stable_seconds",
            u64::from(self.boot_guard.stable_seconds),
            30,
            600,
        )?;
        in_range(
            "boot_guard.max_strikes",
            u64::from(self.boot_guard.max_strikes),
            1,
            10,
        )?;
        in_range("log.max_bytes", self.log.max_bytes, 65_536, 4_194_304)?;
        in_range("log.max_files", u64::from(self.log.max_files), 1, 5)?;
        in_range(
            "stats.flush_interval_ms",
            u64::from(self.stats.flush_interval_ms),
            10_000,
            600_000,
        )?;
        if self.stats.window_ms != 86_400_000 {
            return Err(range_error(
                "stats.window_ms",
                86_400_000,
                86_400_000,
                self.stats.window_ms,
            )
            .with_detail("note", json!("24 小時窗固定")));
        }
        if self.grayscale.enabled {
            if self.grayscale.packages.len() > 50 {
                return Err(AppError::new(
                    ErrorCode::EConfigRange,
                    "grayscale.packages 最多 50 個套件",
                )
                .with_detail("count", json!(self.grayscale.packages.len())));
            }
            for pkg in &self.grayscale.packages {
                if !valid_package(pkg) {
                    return Err(AppError::new(
                        ErrorCode::EConfigRange,
                        format!("grayscale.packages 內有非法套件名：{pkg}"),
                    )
                    .with_detail("package", json!(pkg)));
                }
            }
        }
        // SIGSTOP：開啟必須同時完成風險確認（D10）。
        if self.sigstop.enabled && !self.sigstop.ack_risk {
            return Err(AppError::new(
                ErrorCode::ESigstopNeedAck,
                "啟用 SIGSTOP 相容模式前必須先完成風險確認（ack_risk）",
            ));
        }
        Ok(())
    }

    /// 由扁平 key 取值（契約 §6.4）。未知 key 回 `None`。
    pub fn get_flat(&self, key: &str) -> Option<Value> {
        Some(match key {
            "mode" => json!(self.mode.as_str()),
            "grace_seconds" => json!(self.grace_seconds),
            "smart_exemption_enabled" => json!(self.smart_exemption.enabled),
            "smart_exemption_audio" => json!(self.smart_exemption.audio_playing),
            "smart_exemption_wakelock" => json!(self.smart_exemption.wakelock_held),
            "smart_exemption_overlay" => json!(self.smart_exemption.overlay_or_pip),
            "exemption_delay_seconds" => json!(self.exemption_delay_seconds),
            "wake_duration_seconds" => json!(self.wake_on_async.duration_seconds),
            "screen_policy" => json!(self.screen_policy.as_str()),
            "screen_off_delay_minutes" => json!(self.screen_off_delay_minutes),
            "engine_preference" => json!(self.engine_preference.as_str()),
            "sigstop_enabled" => json!(self.sigstop.enabled),
            "main_tick_ms" => json!(self.polling.main_tick_ms),
            "frozen_poll_ms" => json!(self.polling.frozen_poll_ms),
            "ui_language" => json!(self.ui.language.as_str()),
            "liquid_glass" => json!(self.ui.liquid_glass),
            "log_level" => json!(self.log.level.as_str()),
            "grayscale_enabled" => json!(self.grayscale.enabled),
            _ => return None,
        })
    }

    /// 由扁平 key 設值（契約 §6.4）：回傳**變更後**的 JSON 值。
    ///
    /// 未知 key → `E_CONFIG_UNKNOWN_KEY`；值非法 → `E_CONFIG_RANGE`；
    /// SIGSTOP 未確認 → `E_SIGSTOP_NEED_ACK`。`mode` 的守門（probe/清空凍結）
    /// 在 daemon 層做，本層只負責格式與範圍。
    pub fn set_flat(&mut self, key: &str, raw: &str) -> Result<Value> {
        // 有些組合是「單項合法、整體非法」（例如 grayscale 開關 + 超量清單），
        // 因此先寫入再整體驗證；失敗時必須**完整回滾**，不能留下半套設定。
        let snapshot = self.clone();
        let updated = self.set_flat_inner(key, raw)?;
        if let Err(err) = self.validate() {
            *self = snapshot;
            return Err(err);
        }
        Ok(updated)
    }

    fn set_flat_inner(&mut self, key: &str, raw: &str) -> Result<Value> {
        match key {
            "mode" => {
                self.mode = parse_enum("mode", raw, Mode::parse, "active|monitor_only|paused")?;
                Ok(json!(self.mode.as_str()))
            }
            "grace_seconds" => {
                let v = parse_int_value(key, raw)?;
                in_range(key, v, 3, 60)?;
                self.grace_seconds = v as u32;
                Ok(json!(self.grace_seconds))
            }
            "smart_exemption_enabled" => {
                self.smart_exemption.enabled = parse_bool_value(key, raw)?;
                Ok(json!(self.smart_exemption.enabled))
            }
            "smart_exemption_audio" => {
                self.smart_exemption.audio_playing = parse_bool_value(key, raw)?;
                Ok(json!(self.smart_exemption.audio_playing))
            }
            "smart_exemption_wakelock" => {
                self.smart_exemption.wakelock_held = parse_bool_value(key, raw)?;
                Ok(json!(self.smart_exemption.wakelock_held))
            }
            "smart_exemption_overlay" => {
                self.smart_exemption.overlay_or_pip = parse_bool_value(key, raw)?;
                Ok(json!(self.smart_exemption.overlay_or_pip))
            }
            "exemption_delay_seconds" => {
                let v = parse_int_value(key, raw)?;
                in_range(key, v, 0, 600)?;
                self.exemption_delay_seconds = v as u32;
                Ok(json!(self.exemption_delay_seconds))
            }
            "wake_duration_seconds" => {
                let v = parse_int_value(key, raw)?;
                in_range(key, v, 1, 60)?;
                self.wake_on_async.duration_seconds = v as u32;
                Ok(json!(self.wake_on_async.duration_seconds))
            }
            "screen_policy" => {
                self.screen_policy = parse_enum(
                    key,
                    raw,
                    ScreenPolicy::parse,
                    "freeze_always|screen_off_only",
                )?;
                Ok(json!(self.screen_policy.as_str()))
            }
            "screen_off_delay_minutes" => {
                let v = parse_int_value(key, raw)?;
                in_range(key, v, 0, 60)?;
                self.screen_off_delay_minutes = v as u32;
                Ok(json!(self.screen_off_delay_minutes))
            }
            "engine_preference" => {
                self.engine_preference = parse_enum(
                    key,
                    raw,
                    EnginePreference::parse,
                    "auto|cgroup_v2_binder|cgroup_v1_binder|framework_assist",
                )?;
                Ok(json!(self.engine_preference.as_str()))
            }
            "sigstop_enabled" => {
                let v = parse_bool_value(key, raw)?;
                if v && !self.sigstop.ack_risk {
                    return Err(AppError::new(
                        ErrorCode::ESigstopNeedAck,
                        "啟用 SIGSTOP 前必須先完成風險確認",
                    )
                    .with_detail("key", json!(key)));
                }
                self.sigstop.enabled = v;
                Ok(json!(self.sigstop.enabled))
            }
            "main_tick_ms" => {
                let v = parse_int_value(key, raw)?;
                in_range(key, v, 500, 5_000)?;
                self.polling.main_tick_ms = v as u32;
                Ok(json!(self.polling.main_tick_ms))
            }
            "frozen_poll_ms" => {
                let v = parse_int_value(key, raw)?;
                in_range(key, v, 20, 1_000)?;
                self.polling.frozen_poll_ms = v as u32;
                Ok(json!(self.polling.frozen_poll_ms))
            }
            "ui_language" => {
                self.ui.language = parse_enum(key, raw, UiLanguage::parse, "auto|zh-TW|zh-CN|en")?;
                Ok(json!(self.ui.language.as_str()))
            }
            "liquid_glass" => {
                self.ui.liquid_glass = parse_bool_value(key, raw)?;
                Ok(json!(self.ui.liquid_glass))
            }
            "log_level" => {
                self.log.level = parse_enum(key, raw, LogLevel::parse, "error|warn|info|debug")?;
                Ok(json!(self.log.level.as_str()))
            }
            "grayscale_enabled" => {
                self.grayscale.enabled = parse_bool_value(key, raw)?;
                Ok(json!(self.grayscale.enabled))
            }
            _ => Err(AppError::new(
                ErrorCode::EConfigUnknownKey,
                format!("未知的設定 key：{key}"),
            )
            .with_detail("key", json!(key))
            .with_detail("allowed", json!(SET_CONFIG_KEYS))),
        }
    }
}

/// `set-config` 允許的扁平 key（契約 §6.4）。前端也用這份清單做 UI。
pub const SET_CONFIG_KEYS: &[&str] = &[
    "mode",
    "grace_seconds",
    "smart_exemption_enabled",
    "smart_exemption_audio",
    "smart_exemption_wakelock",
    "smart_exemption_overlay",
    "exemption_delay_seconds",
    "wake_duration_seconds",
    "screen_policy",
    "screen_off_delay_minutes",
    "engine_preference",
    "sigstop_enabled",
    "main_tick_ms",
    "frozen_poll_ms",
    "ui_language",
    "liquid_glass",
    "log_level",
    "grayscale_enabled",
];

// --------------------------------------------------------------- whitelist --

/// 單一 App 的白名單設定（契約 §6.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WhitelistApp {
    pub whitelist: bool,
    /// 是否繼承 root 授權保護；`false` 代表使用者已二次確認「解除繼承」。
    pub root_inherit: bool,
    /// 只在 `root_list_unavailable` 時有意義（契約 L2 / D4）。
    pub allow_freeze_confirmed: bool,
    pub note: String,
}

impl Default for WhitelistApp {
    fn default() -> Self {
        WhitelistApp {
            whitelist: false,
            root_inherit: true,
            allow_freeze_confirmed: false,
            note: String::new(),
        }
    }
}

/// 額外保護（永不凍結）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ExtraProtect {
    pub packages: Vec<String>,
    pub uids: Vec<u32>,
}

/// 白名單建議精靈狀態（僅 UI）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Suggestions {
    pub dismissed_categories: Vec<String>,
    pub accepted_packages: Vec<String>,
}

/// `config/whitelist.json`（契約 §6.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Whitelist {
    pub schema_version: u32,
    pub updated_ts_ms: u64,
    pub inherit_root_allowlist: bool,
    pub apps: BTreeMap<String, WhitelistApp>,
    pub extra_protect: ExtraProtect,
    pub vendor_waived_packages: Vec<String>,
    pub suggestions: Suggestions,
}

impl Default for Whitelist {
    fn default() -> Self {
        Whitelist {
            schema_version: SCHEMA_VERSION,
            updated_ts_ms: 0,
            inherit_root_allowlist: true,
            apps: BTreeMap::new(),
            extra_protect: ExtraProtect::default(),
            vendor_waived_packages: Vec::new(),
            suggestions: Suggestions::default(),
        }
    }
}

/// 單一 App 的數量上限（契約 §6.1）。
pub const MAX_WHITELIST_APPS: usize = 2_000;
/// `note` 長度上限（字元數）。
pub const MAX_NOTE_CHARS: usize = 200;

impl Whitelist {
    /// 載入；缺檔回預設值。
    pub fn load(path: &Path) -> Result<Whitelist> {
        let Some(value) =
            json::read_json_file(path, WHITELIST_MAX_BYTES, ErrorCode::EConfigInvalid)?
        else {
            return Ok(Whitelist::default());
        };
        json::require_schema(&value, SCHEMA_VERSION)?;
        let wl: Whitelist = json::from_value(value, ErrorCode::EConfigInvalid, "whitelist.json")?;
        wl.validate()?;
        Ok(wl)
    }

    /// 原子寫入。
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        let value = json::to_value(self)?;
        json::write_json_file(path, &value)
    }

    /// 結構驗證（契約 §6.1 的「範圍／驗證」欄）。
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(AppError::new(
                ErrorCode::EConfigInvalid,
                format!("whitelist.schema_version 必須是 {SCHEMA_VERSION}"),
            )
            .with_detail("got", json!(self.schema_version)));
        }
        if self.apps.len() > MAX_WHITELIST_APPS {
            return Err(AppError::new(
                ErrorCode::EConfigInvalid,
                format!("whitelist.apps 最多 {MAX_WHITELIST_APPS} 筆"),
            )
            .with_detail("count", json!(self.apps.len())));
        }
        for (pkg, entry) in &self.apps {
            if !valid_package(pkg) {
                return Err(AppError::new(
                    ErrorCode::EConfigInvalid,
                    format!("whitelist.apps 有非法套件名：{pkg}"),
                )
                .with_detail("package", json!(pkg)));
            }
            if entry.note.chars().count() > MAX_NOTE_CHARS {
                return Err(AppError::new(
                    ErrorCode::EConfigInvalid,
                    format!("{pkg} 的 note 超過 {MAX_NOTE_CHARS} 字元"),
                )
                .with_detail("package", json!(pkg)));
            }
        }
        for pkg in &self.extra_protect.packages {
            if !valid_package(pkg) {
                return Err(AppError::new(
                    ErrorCode::EConfigInvalid,
                    format!("extra_protect.packages 有非法套件名：{pkg}"),
                )
                .with_detail("package", json!(pkg)));
            }
        }
        for uid in &self.extra_protect.uids {
            if !(10_000..=199_999).contains(uid) {
                return Err(AppError::new(
                    ErrorCode::EConfigInvalid,
                    format!("extra_protect.uids 的 uid 超出範圍：{uid}"),
                )
                .with_detail("uid", json!(uid)));
            }
        }
        for pkg in &self.vendor_waived_packages {
            if !valid_package(pkg) {
                return Err(AppError::new(
                    ErrorCode::EConfigInvalid,
                    format!("vendor_waived_packages 有非法套件名：{pkg}"),
                )
                .with_detail("package", json!(pkg)));
            }
        }
        Ok(())
    }

    /// 是否受使用者保護（白名單或額外保護清單）。
    pub fn is_protected(&self, package: &str) -> bool {
        self.apps.get(package).map(|e| e.whitelist).unwrap_or(false)
            || self.extra_protect.packages.iter().any(|p| p == package)
    }

    /// 額外保護的 uid 是否包含此 uid。
    pub fn protects_uid(&self, uid: u32) -> bool {
        self.extra_protect.uids.contains(&uid)
    }

    /// 廠商前綴保護是否已被使用者豁免。
    pub fn vendor_waived(&self, package: &str) -> bool {
        self.vendor_waived_packages.iter().any(|p| p == package)
    }

    /// 是否「因為 root 授權而繼承保護」（需 `inherit_root_allowlist` 且該 App 未解除）。
    pub fn inherits_root_allowlist(&self, package: &str) -> bool {
        if !self.inherit_root_allowlist {
            return false;
        }
        self.apps
            .get(package)
            .map(|e| e.root_inherit)
            .unwrap_or(true)
    }

    /// 掃描時要跳過的使用者白名單數量（UI 顯示用）。
    pub fn count_whitelisted(&self) -> usize {
        self.apps.values().filter(|e| e.whitelist).count() + self.extra_protect.packages.len()
    }

    /// 切換白名單，回傳**切換後**的狀態。
    pub fn toggle(&mut self, package: &str, now_ms: u64) -> Result<bool> {
        Self::require_package(package)?;
        let entry = self.apps.entry(package.to_string()).or_default();
        entry.whitelist = !entry.whitelist;
        let state = entry.whitelist;
        self.updated_ts_ms = now_ms;
        Ok(state)
    }

    /// 設定 root 繼承（`false` 需由 UI 二次確認後才呼叫）。
    pub fn set_root_inherit(&mut self, package: &str, enabled: bool, now_ms: u64) -> Result<bool> {
        Self::require_package(package)?;
        let entry = self.apps.entry(package.to_string()).or_default();
        entry.root_inherit = enabled;
        self.updated_ts_ms = now_ms;
        Ok(entry.root_inherit)
    }

    /// 設定「root 清單不可用時仍允許凍結」（僅供明確授權使用）。
    pub fn set_allow_freeze_confirmed(
        &mut self,
        package: &str,
        allowed: bool,
        now_ms: u64,
    ) -> Result<bool> {
        Self::require_package(package)?;
        let entry = self.apps.entry(package.to_string()).or_default();
        entry.allow_freeze_confirmed = allowed;
        self.updated_ts_ms = now_ms;
        Ok(entry.allow_freeze_confirmed)
    }

    fn require_package(package: &str) -> Result<()> {
        if valid_package(package) {
            Ok(())
        } else {
            Err(
                AppError::new(ErrorCode::EUsage, format!("非法套件名：{package}"))
                    .with_detail("package", json!(package)),
            )
        }
    }
}

// ---------------------------------------------------------- protected_core --

/// 命中核心保護的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreReason {
    /// 精確套件名（例如 `android`）。
    ExactPackage,
    /// 前綴（例如 `com.android.`）。
    CorePrefix,
    /// 本模組自身。
    SelfPkg,
    /// Root 生態工具（管理器、Shizuku、LSPosed…）。
    RootEco,
}

impl CoreReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            CoreReason::ExactPackage => "exact_package",
            CoreReason::CorePrefix => "core_prefix",
            CoreReason::SelfPkg => "self",
            CoreReason::RootEco => "root_eco",
        }
    }
}

/// `config/protected_core.json`（契約 §6.3，唯讀）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProtectedCore {
    pub schema_version: u32,
    pub core_packages: Vec<String>,
    pub core_prefixes: Vec<String>,
    pub vendor_prefixes: Vec<String>,
    pub root_eco_packages: Vec<String>,
    pub self_packages: Vec<String>,
    pub dynamic_roles: Vec<String>,
}

impl Default for ProtectedCore {
    /// 內建清單（契約 §6.3）。daemon 在檔案缺失／損壞時直接用它，
    /// 確保「保護清單永遠不會因為一個壞 JSON 而變成空的」。
    fn default() -> Self {
        ProtectedCore {
            schema_version: SCHEMA_VERSION,
            core_packages: [
                "android",
                "com.android.systemui",
                "com.android.phone",
                "com.android.server.telecom",
                "com.android.bluetooth",
                "com.android.nfc",
                "com.android.shell",
                "com.android.providers.settings",
                "com.android.settings",
                "com.android.packageinstaller",
                "com.android.permissioncontroller",
                "com.google.android.gms",
                "com.google.android.gsf",
                "com.google.android.vending",
                "com.android.vending",
                "com.google.android.webview",
                "com.android.webview",
                "com.google.android.trichromelibrary",
            ]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
            core_prefixes: [
                "com.android.",
                "com.google.android.gms.",
                "com.google.android.trichromelibrary",
            ]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
            vendor_prefixes: [
                "com.xiaomi.",
                "com.miui.",
                "com.mi.",
                "com.oplus.",
                "com.coloros.",
                "com.heytap.",
                "com.vivo.",
                "com.samsung.",
                "com.huawei.",
                "com.hihonor.",
                "com.transsion.",
                "com.oneplus.",
            ]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
            root_eco_packages: [
                "me.weishu.kernelsu",
                "me.bmax.apatch",
                "com.topjohnwu.magisk",
                "com.rifsxd.ksunext",
                "moe.shizuku.privileged.api",
                "org.lsposed.manager",
            ]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
            self_packages: vec!["com.itombstone.pro".to_string()],
            dynamic_roles: ["ime", "launcher", "dialer", "sms", "contacts", "home"]
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

impl ProtectedCore {
    /// 內建清單。
    pub fn builtin() -> Self {
        ProtectedCore::default()
    }

    /// 載入；缺檔回內建清單。檔案存在但不合法 → 錯誤（由呼叫端用內建 + issue）。
    pub fn load(path: &Path) -> Result<ProtectedCore> {
        let Some(value) =
            json::read_json_file(path, PROTECTED_CORE_MAX_BYTES, ErrorCode::EConfigInvalid)?
        else {
            return Ok(ProtectedCore::builtin());
        };
        json::require_schema(&value, SCHEMA_VERSION)?;
        let core: ProtectedCore =
            json::from_value(value, ErrorCode::EConfigInvalid, "protected_core.json")?;
        core.validate()?;
        Ok(core)
    }

    /// 驗證：清單不得為空、不得有非法條目（空字串、空白、非法套件名前綴）。
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(AppError::new(
                ErrorCode::EConfigInvalid,
                format!("protected_core.schema_version 必須是 {SCHEMA_VERSION}"),
            )
            .with_detail("got", json!(self.schema_version)));
        }
        if self.core_packages.is_empty() {
            return Err(AppError::new(
                ErrorCode::EConfigInvalid,
                "protected_core 的 core_packages 不得為空（否則系統保護形同關閉）",
            ));
        }
        for pkg in self
            .core_packages
            .iter()
            .chain(&self.root_eco_packages)
            .chain(&self.self_packages)
        {
            // `android` 是合法的單段套件名（framework 本身），其餘必須符合 Android 規則。
            if pkg != "android" && !valid_package(pkg) {
                return Err(AppError::new(
                    ErrorCode::EConfigInvalid,
                    format!("protected_core 有非法套件名：{pkg}"),
                )
                .with_detail("package", json!(pkg)));
            }
        }
        for prefix in self.core_prefixes.iter().chain(&self.vendor_prefixes) {
            if prefix.is_empty() || prefix.len() > 64 || prefix.contains(char::is_whitespace) {
                return Err(AppError::new(
                    ErrorCode::EConfigInvalid,
                    format!("protected_core 有非法前綴：{prefix:?}"),
                )
                .with_detail("prefix", json!(prefix)));
            }
        }
        Ok(())
    }

    /// 是否受核心保護（core / prefix / self / root 生態）。
    pub fn is_core(&self, package: &str) -> Option<CoreReason> {
        if self.core_packages.iter().any(|p| p == package) {
            return Some(CoreReason::ExactPackage);
        }
        if self.self_packages.iter().any(|p| p == package) {
            return Some(CoreReason::SelfPkg);
        }
        if self.root_eco_packages.iter().any(|p| p == package) {
            return Some(CoreReason::RootEco);
        }
        if self
            .core_prefixes
            .iter()
            .any(|prefix| package.starts_with(prefix.as_str()))
        {
            return Some(CoreReason::CorePrefix);
        }
        None
    }

    /// 命中的廠商前綴（沒有則 `None`）。
    pub fn matched_vendor_prefix(&self, package: &str) -> Option<&str> {
        self.vendor_prefixes
            .iter()
            .find(|prefix| package.starts_with(prefix.as_str()))
            .map(String::as_str)
    }

    /// 是否為本模組自身。
    pub fn is_self(&self, package: &str) -> bool {
        self.self_packages.iter().any(|p| p == package)
    }

    /// 唯讀清單總數（UI「系統鐵律保護牆」顯示用）。
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        (
            self.core_packages.len(),
            self.vendor_prefixes.len(),
            self.root_eco_packages.len(),
            self.self_packages.len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as stdfs;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "itomb_cfg_{}_{}_{}",
            tag,
            std::process::id(),
            crate::util::now_ms()
        ));
        let _ = stdfs::remove_dir_all(&dir);
        stdfs::create_dir_all(&dir).expect("測試目錄");
        dir
    }

    #[test]
    fn default_settings_match_contract() {
        let s = Settings::default();
        assert_eq!(s.schema_version, 2);
        assert_eq!(s.mode, Mode::MonitorOnly, "I5：預設僅監控");
        assert_eq!(s.grace_seconds, 10);
        assert_eq!(s.exemption_delay_seconds, 30);
        assert_eq!(s.wake_on_async.duration_seconds, 5);
        assert_eq!(s.wake_on_async.max_per_hour, 30);
        assert_eq!(s.screen_policy, ScreenPolicy::FreezeAlways);
        assert_eq!(s.screen_off_delay_minutes, 5);
        assert_eq!(s.engine_preference, EnginePreference::Auto);
        assert!(!s.sigstop.enabled);
        assert_eq!(s.polling.main_tick_ms, 1_000);
        assert_eq!(s.polling.frozen_poll_ms, 50);
        assert_eq!(s.polling.idle_poll_ms, 1_000);
        assert_eq!(s.polling.screen_off_tick_ms, 2_000);
        assert_eq!(s.grace.reentry_cooldown_seconds, 10);
        assert_eq!(s.backoff.base_seconds, 5);
        assert_eq!(s.backoff.multiplier, 3);
        assert_eq!(s.backoff.max_seconds, 300);
        assert_eq!(s.backoff.max_failures_per_boot, 5);
        assert_eq!(s.freezer.binder_timeout_ms, 200);
        assert_eq!(s.freezer.verify_timeout_ms, 200);
        assert_eq!(s.freezer.unfreeze_order, UnfreezeOrder::BinderFirst);
        assert_eq!(s.l5.ttl_ms, 2_000);
        assert_eq!(s.l5.min_interval_ms, 2_000);
        assert_eq!(s.l5.stale_ms, 6_000);
        assert_eq!(s.l5.dumpsys_timeout_ms, 3_000);
        assert_eq!(s.boot_guard.stable_seconds, 120);
        assert_eq!(s.boot_guard.max_strikes, 3);
        assert!(!s.grayscale.enabled);
        assert!(s.ui.liquid_glass);
        assert_eq!(s.log.max_bytes, 524_288);
        assert_eq!(s.log.max_files, 3);
        assert!(!s.ipc.allow_shell_uid);
        assert_eq!(s.stats.flush_interval_ms, 60_000);
        assert_eq!(s.stats.window_ms, 86_400_000);
        assert!(s.validate().is_ok(), "預設值必須通過驗證");

        // 預設值 → JSON → 讀回，必須完全相同。
        let value = serde_json::to_value(&s).expect("序列化");
        let back: Settings = serde_json::from_value(value).expect("反序列化");
        assert_eq!(back, s);
    }

    #[test]
    fn smart_exemption_switch_mapping() {
        use crate::model::ExemptReason as R;
        let mut smart = SmartExemption::default();
        assert!(smart.allows(R::AudioActive));
        assert!(smart.allows(R::WakelockHeld));
        assert!(smart.allows(R::ImeActive), "IME 永遠啟用");

        smart.enabled = false;
        assert!(!smart.allows(R::AudioActive), "總開關關閉後全部不啟用");
        assert!(!smart.allows(R::ImeActive), "總開關關閉後連固定項也不啟用");

        let smart = SmartExemption {
            enabled: true,
            audio_playing: false,
            ..SmartExemption::default()
        };
        assert!(!smart.allows(R::AudioActive));
        assert!(smart.allows(R::MediaSessionActive));

        let smart = SmartExemption {
            enabled: true,
            camera_or_mic: false,
            ..SmartExemption::default()
        };
        assert!(!smart.allows(R::CameraActive));
        assert!(!smart.allows(R::MicActive));
    }

    #[test]
    fn partial_json_fills_defaults() {
        let dir = scratch("partial");
        let path = dir.join("settings.json");
        stdfs::write(&path, br#"{"schema_version":2,"grace_seconds":20}"#).expect("寫入");
        let s = Settings::load(&path).expect("載入");
        assert_eq!(s.grace_seconds, 20);
        assert_eq!(s.mode, Mode::MonitorOnly, "缺的欄位用預設");
        assert_eq!(s.backoff.multiplier, 3);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_missing_file_returns_default() {
        let dir = scratch("missing");
        let s = Settings::load(&dir.join("nope.json")).expect("載入");
        assert_eq!(s, Settings::default());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_catches_out_of_range() {
        let cases: Vec<(&str, u64, &str)> = vec![
            ("grace_seconds", 2, "grace_seconds"),
            ("grace_seconds", 61, "grace_seconds"),
            ("main_tick_ms", 100, "polling.main_tick_ms"),
            ("frozen_poll_ms", 1, "polling.frozen_poll_ms"),
            ("backoff.multiplier", 9, "backoff.multiplier"),
            ("log.max_bytes", 1_000, "log.max_bytes"),
            ("boot_guard.max_strikes", 0, "boot_guard.max_strikes"),
        ];
        for (field, value, expect_key) in cases {
            let mut s = Settings::default();
            match field {
                "grace_seconds" => s.grace_seconds = value as u32,
                "main_tick_ms" => s.polling.main_tick_ms = value as u32,
                "frozen_poll_ms" => s.polling.frozen_poll_ms = value as u32,
                "backoff.multiplier" => s.backoff.multiplier = value as u32,
                "log.max_bytes" => s.log.max_bytes = value,
                "boot_guard.max_strikes" => s.boot_guard.max_strikes = value as u32,
                other => panic!("測試案例未處理 {other}"),
            }
            let err = s.validate().expect_err("應失敗");
            assert_eq!(err.code, ErrorCode::EConfigRange);
            assert_eq!(err.detail["key"], json!(expect_key));
        }

        // stale < ttl
        let mut s = Settings::default();
        s.l5.stale_ms = 1_500;
        s.l5.ttl_ms = 2_000;
        let err = s.validate().expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigRange);

        // stats.window 固定
        let mut s = Settings::default();
        s.stats.window_ms = 1;
        assert_eq!(
            s.validate().expect_err("應失敗").code,
            ErrorCode::EConfigRange
        );

        // SIGSTOP 未確認
        let mut s = Settings::default();
        s.sigstop.enabled = true;
        assert_eq!(
            s.validate().expect_err("應失敗").code,
            ErrorCode::ESigstopNeedAck
        );

        // 灰度清單上限
        let mut s = Settings::default();
        s.grayscale.enabled = true;
        s.grayscale.packages = (0..51).map(|i| format!("com.example.a{i}")).collect();
        assert_eq!(
            s.validate().expect_err("應失敗").code,
            ErrorCode::EConfigRange
        );
    }

    #[test]
    fn flat_keys_roundtrip_and_errors() {
        let mut s = Settings::default();
        for key in SET_CONFIG_KEYS {
            assert!(s.get_flat(key).is_some(), "get_flat 少了 {key}");
            assert!(Settings::default().get_flat(key).is_some());
        }
        assert!(s.get_flat("nope").is_none());
        assert_eq!(
            SET_CONFIG_KEYS.len(),
            18,
            "契約 §6.4 共 18 個 key（15 + 3 個個別豁免）"
        );

        assert_eq!(s.set_flat("grace_seconds", "20").expect("設定"), json!(20));
        assert_eq!(s.grace_seconds, 20);
        assert_eq!(s.get_flat("grace_seconds"), Some(json!(20)));

        assert_eq!(s.set_flat("mode", "active").expect("設定"), json!("active"));
        assert_eq!(s.mode, Mode::Active);
        assert_eq!(
            s.set_flat("screen_policy", "screen_off_only")
                .expect("設定"),
            json!("screen_off_only")
        );
        assert_eq!(
            s.set_flat("ui_language", "zh-TW").expect("設定"),
            json!("zh-TW")
        );
        assert_eq!(
            s.set_flat("liquid_glass", "false").expect("設定"),
            json!(false)
        );
        assert_eq!(
            s.set_flat("log_level", "debug").expect("設定"),
            json!("debug")
        );
        assert_eq!(
            s.set_flat("smart_exemption_enabled", "no").expect("設定"),
            json!(false)
        );

        // 未知 key
        let err = s.set_flat("wat", "1").expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigUnknownKey);

        // 範圍
        let err = s.set_flat("grace_seconds", "2").expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigRange);
        assert_eq!(err.detail["min"], json!(3));
        assert_eq!(err.detail["got"], json!(2));

        // 型別
        assert_eq!(
            s.set_flat("grace_seconds", "abc").expect_err("應失敗").code,
            ErrorCode::EConfigRange
        );
        assert_eq!(
            s.set_flat("liquid_glass", "maybe")
                .expect_err("應失敗")
                .code,
            ErrorCode::EConfigRange
        );
        assert_eq!(
            s.set_flat("mode", "on").expect_err("應失敗").code,
            ErrorCode::EConfigRange
        );

        // SIGSTOP：未確認不可開啟
        assert_eq!(
            s.set_flat("sigstop_enabled", "true")
                .expect_err("應失敗")
                .code,
            ErrorCode::ESigstopNeedAck
        );
        // 設定失敗不應污染原值
        assert_eq!(s.grace_seconds, 20);
    }

    #[test]
    fn failed_set_flat_rolls_back() {
        // 準備一個「單項合法但整體非法」的狀態：清單超量但灰度未開啟。
        let mut s = Settings::default();
        s.grayscale.enabled = false;
        s.grayscale.packages = (0..51).map(|i| format!("com.example.a{i}")).collect();
        let before = s.clone();

        let err = s.set_flat("grayscale_enabled", "true").expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigRange);
        assert_eq!(s, before, "驗證失敗必須完整回滾");
        assert!(!s.grayscale.enabled);
    }

    #[test]
    fn settings_save_and_load_roundtrip() {
        let dir = scratch("save");
        let path = dir.join("settings.json");
        let mut s = Settings {
            grace_seconds: 33,
            ..Settings::default()
        };
        s.ui.language = UiLanguage::ZhCn;
        s.save_atomic(&path).expect("存檔");
        let back = Settings::load(&path).expect("載入");
        assert_eq!(back, s);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn whitelist_toggle_and_persist() {
        let dir = scratch("wl");
        let path = dir.join("whitelist.json");
        let mut wl = Whitelist::default();
        assert!(wl.inherit_root_allowlist);
        assert!(!wl.is_protected("com.example.app"));

        assert!(wl.toggle("com.example.app", 1_000).expect("切換"));
        assert!(wl.is_protected("com.example.app"));
        assert_eq!(wl.updated_ts_ms, 1_000);
        assert!(!wl.toggle("com.example.app", 2_000).expect("再切換"));
        assert!(!wl.is_protected("com.example.app"));

        // root_inherit 預設 true，可個別解除。
        assert!(wl.inherits_root_allowlist("com.example.app"));
        assert!(!wl
            .set_root_inherit("com.example.app", false, 3_000)
            .expect("設定"));
        assert!(!wl.inherits_root_allowlist("com.example.app"));
        assert_eq!(wl.updated_ts_ms, 3_000);

        // 非法套件名
        assert_eq!(
            wl.toggle("bad name", 4_000).expect_err("應失敗").code,
            ErrorCode::EUsage
        );
        assert_eq!(
            wl.set_root_inherit("../x", true, 4_000)
                .expect_err("應失敗")
                .code,
            ErrorCode::EUsage
        );

        // extra_protect
        wl.extra_protect.packages.push("com.example.bank".into());
        assert!(wl.is_protected("com.example.bank"));
        wl.extra_protect.uids.push(10123);
        assert!(wl.protects_uid(10123));
        assert!(!wl.protects_uid(10124));

        wl.save_atomic(&path).expect("存檔");
        let back = Whitelist::load(&path).expect("載入");
        assert_eq!(back, wl);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn whitelist_validation_rejects_bad_data() {
        let mut wl = Whitelist::default();
        wl.apps
            .insert("not a package".into(), WhitelistApp::default());
        assert_eq!(
            wl.validate().expect_err("應失敗").code,
            ErrorCode::EConfigInvalid
        );

        let mut wl = Whitelist::default();
        wl.apps.insert(
            "com.example.app".into(),
            WhitelistApp {
                note: "x".repeat(MAX_NOTE_CHARS + 1),
                ..Default::default()
            },
        );
        assert_eq!(
            wl.validate().expect_err("應失敗").code,
            ErrorCode::EConfigInvalid
        );

        let mut wl = Whitelist::default();
        wl.extra_protect.uids.push(5);
        assert_eq!(
            wl.validate().expect_err("應失敗").code,
            ErrorCode::EConfigInvalid
        );

        let mut wl = Whitelist::default();
        wl.vendor_waived_packages.push("".into());
        assert_eq!(
            wl.validate().expect_err("應失敗").code,
            ErrorCode::EConfigInvalid
        );

        // 剛好 2000 筆可接受，2001 筆拒絕。
        let mut wl = Whitelist::default();
        for i in 0..MAX_WHITELIST_APPS {
            wl.apps
                .insert(format!("com.example.a{i}"), WhitelistApp::default());
        }
        assert!(wl.validate().is_ok());
        wl.apps
            .insert("com.example.over".into(), WhitelistApp::default());
        assert_eq!(
            wl.validate().expect_err("應失敗").code,
            ErrorCode::EConfigInvalid
        );
    }

    #[test]
    fn whitelist_schema_version_is_enforced() {
        let dir = scratch("wlschema");
        let path = dir.join("whitelist.json");
        stdfs::write(&path, br#"{"schema_version":1,"apps":{}}"#).expect("寫入");
        let err = Whitelist::load(&path).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigInvalid);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn protected_core_builtin_covers_key_packages() {
        let core = ProtectedCore::builtin();
        assert_eq!(core.is_core("android"), Some(CoreReason::ExactPackage));
        assert_eq!(
            core.is_core("com.android.systemui"),
            Some(CoreReason::ExactPackage)
        );
        assert_eq!(
            core.is_core("com.android.settings"),
            Some(CoreReason::ExactPackage)
        );
        assert_eq!(
            core.is_core("com.android.providers.telephony"),
            Some(CoreReason::CorePrefix)
        );
        assert_eq!(
            core.is_core("com.itombstone.pro"),
            Some(CoreReason::SelfPkg)
        );
        assert_eq!(
            core.is_core("me.weishu.kernelsu"),
            Some(CoreReason::RootEco)
        );
        assert_eq!(core.is_core("com.example.app"), None);

        assert_eq!(
            core.matched_vendor_prefix("com.xiaomi.mihome"),
            Some("com.xiaomi.")
        );
        assert_eq!(core.matched_vendor_prefix("com.example.app"), None);
        assert!(core.is_self("com.itombstone.pro"));
        let (core_n, vendor_n, root_n, self_n) = core.counts();
        assert!(core_n >= 10 && vendor_n >= 8 && root_n >= 5 && self_n >= 1);
        assert!(core.validate().is_ok());
    }

    #[test]
    fn protected_core_load_falls_back_and_rejects_broken() {
        let dir = scratch("core");
        // 缺檔 → 內建清單（不是空清單）。
        let core = ProtectedCore::load(&dir.join("missing.json")).expect("載入");
        assert_eq!(core.is_core("android"), Some(CoreReason::ExactPackage));

        // 壞檔 → 錯誤（呼叫端用內建 + issue，不得變成空清單）。
        let broken = dir.join("broken.json");
        stdfs::write(&broken, b"{\"schema_version\":2,\"core_packages\":[]}").expect("寫入");
        let err = ProtectedCore::load(&broken).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigInvalid);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn backoff_policy_conversion() {
        let cfg = BackoffCfg::default();
        let policy = cfg.to_policy();
        assert_eq!(policy.base_ms, 5_000);
        assert_eq!(policy.max_ms, 300_000);
        assert_eq!(policy.max_failures, 5);
        assert_eq!(policy.delay_ms(1), 5_000);
        assert_eq!(policy.delay_ms(5), 300_000);
    }
}
