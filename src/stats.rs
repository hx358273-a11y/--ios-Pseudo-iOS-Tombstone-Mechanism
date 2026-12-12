//! 統計（契約 §12.3）：總量、喚醒原因分桶、每個 App 的數據、CPU 估計。
//!
//! 設計原則：
//! 1. **統計永不影響決策**：這裡的資料只用於 UI，壞掉也不能讓 daemon 停擺。
//!    `record_*` 不失敗、不 panic；落盤失敗只回 `Err` 給呼叫端記日誌。
//! 2. **24h 滾動窗是真的滾動**：每個 App 存最近 `MAX_WAKE_TS` 筆喚醒時間戳，
//!    修剪後重算 `wake_count_24h`（不是「一天重置一次」的固定窗）。
//! 3. **CPU 是估計**：`est_saved_cpu_ms = Σ(凍結時長 × CPU 速率)`，UI 文案固定寫
//!    「估計避免的背景 CPU 時間」，不得說成「節省」（契約 I10）。
//!
//! 單位：時間毫秒、記憶體 KB、`cpu_rate_milli_pct` 為千分之一百分比（`5000` = 5%）。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, ErrorCode, Result, SCHEMA_VERSION};
use crate::model::{AppStat, WakeReason};
use crate::util::json;

/// 24 小時窗（固定）。
pub const WINDOW_MS: u64 = 86_400_000;
/// 每個 App 最多保留幾筆喚醒時間戳。
pub const MAX_WAKE_TS: usize = 200;
/// `per_app` 最多幾個 App（超過丟棄最久沒更新的）。
pub const MAX_APPS: usize = 500;
/// 預設落盤間隔。
pub const DEFAULT_FLUSH_MS: u64 = 60_000;
/// 讀取上限。
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// 總量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Totals {
    pub freeze_count: u64,
    pub unfreeze_count: u64,
    pub freeze_fail_count: u64,
    pub wake_count: u64,
}

/// 喚醒原因分桶（只有 T1~T4 有桶）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeByReason {
    pub t1_adj_drop: u64,
    pub t2_async_recv: u64,
    pub t2_sync_recv: u64,
    pub t3_top_app: u64,
    pub t4_event: u64,
}

impl WakeByReason {
    /// 依原因累加；沒有桶的原因回 `false`。
    pub fn bump(&mut self, reason: WakeReason) -> bool {
        match reason.bucket() {
            Some("t1_adj_drop") => self.t1_adj_drop = self.t1_adj_drop.saturating_add(1),
            Some("t2_async_recv") => self.t2_async_recv = self.t2_async_recv.saturating_add(1),
            Some("t2_sync_recv") => self.t2_sync_recv = self.t2_sync_recv.saturating_add(1),
            Some("t3_top_app") => self.t3_top_app = self.t3_top_app.saturating_add(1),
            Some("t4_event") => self.t4_event = self.t4_event.saturating_add(1),
            _ => return false,
        }
        true
    }
}

/// CPU 估計。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuEstimate {
    pub window_ms: u64,
    pub est_saved_cpu_ms: u64,
}

impl Default for CpuEstimate {
    fn default() -> Self {
        CpuEstimate {
            window_ms: WINDOW_MS,
            est_saved_cpu_ms: 0,
        }
    }
}

/// `state/stats.json`。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub schema_version: u32,
    pub generated_ts_ms: u64,
    pub totals: Totals,
    pub wake_by_reason: WakeByReason,
    pub per_app: BTreeMap<String, AppStat>,
    pub cpu_estimate: CpuEstimate,
    /// 上次落盤時間（不寫進 JSON 的執行期狀態）。
    #[serde(skip)]
    pub last_flush_ms: u64,
}

impl Default for Stats {
    fn default() -> Self {
        Stats {
            schema_version: SCHEMA_VERSION,
            generated_ts_ms: 0,
            totals: Totals::default(),
            wake_by_reason: WakeByReason::default(),
            per_app: BTreeMap::new(),
            cpu_estimate: CpuEstimate::default(),
            last_flush_ms: 0,
        }
    }
}

impl Stats {
    /// 新的統計（`now_ms` 用於 24h 窗與落盤節奏）。
    pub fn new(now_ms: u64) -> Self {
        Stats {
            generated_ts_ms: now_ms,
            last_flush_ms: now_ms,
            ..Stats::default()
        }
    }

    fn app_mut(&mut self, package: &str, now_ms: u64) -> &mut AppStat {
        if !self.per_app.contains_key(package) && self.per_app.len() >= MAX_APPS {
            // 丟掉最久沒更新的那個 App。
            if let Some(oldest) = self
                .per_app
                .iter()
                .min_by_key(|(_, stat)| {
                    stat.last_wake_ts_ms
                        .unwrap_or(0)
                        .max(stat.last_freeze_ts_ms.unwrap_or(0))
                })
                .map(|(name, _)| name.clone())
            {
                self.per_app.remove(&oldest);
            }
        }
        self.per_app.entry(package.to_string()).or_insert_with(|| {
            let _ = now_ms;
            AppStat::default()
        })
    }

    /// 登記一次凍結。
    pub fn record_freeze(&mut self, package: &str, now_ms: u64) {
        self.totals.freeze_count = self.totals.freeze_count.saturating_add(1);
        self.app_mut(package, now_ms).record_freeze(now_ms);
    }

    /// 登記一次解凍。
    ///
    /// `duration_ms` = 這次凍結持續多久；`rate_milli_pct` = 凍結前該 App 的 CPU 速率
    /// （千分之一百分比）。CPU 估計 = `duration × rate / 100_000`（毫秒）。
    pub fn record_unfreeze(
        &mut self,
        package: &str,
        now_ms: u64,
        duration_ms: u64,
        rate_milli_pct: u32,
    ) {
        self.totals.unfreeze_count = self.totals.unfreeze_count.saturating_add(1);
        {
            let stat = self.app_mut(package, now_ms);
            stat.cpu_rate_milli_pct = rate_milli_pct;
            stat.last_wake_ts_ms = Some(now_ms);
        }
        let saved_ms = (u128::from(duration_ms) * u128::from(rate_milli_pct) / 100_000) as u64;
        self.cpu_estimate.est_saved_cpu_ms =
            self.cpu_estimate.est_saved_cpu_ms.saturating_add(saved_ms);
    }

    /// 登記一次喚醒（統計分桶 + per_app 時間戳）。
    pub fn record_wake(&mut self, package: &str, reason: WakeReason, now_ms: u64) {
        self.totals.wake_count = self.totals.wake_count.saturating_add(1);
        self.wake_by_reason.bump(reason);
        let stat = self.app_mut(package, now_ms);
        stat.record_wake(reason, now_ms);
        if stat.wake_ts.len() > MAX_WAKE_TS {
            let overflow = stat.wake_ts.len() - MAX_WAKE_TS;
            stat.wake_ts.drain(0..overflow);
        }
    }

    /// 登記一次凍結失敗。
    pub fn record_fail(&mut self) {
        self.totals.freeze_fail_count = self.totals.freeze_fail_count.saturating_add(1);
    }

    /// 修剪所有 App 的 24h 窗（每輪 tick 呼叫，成本 O(App 數)）。
    pub fn roll_24h(&mut self, now_ms: u64) {
        for stat in self.per_app.values_mut() {
            stat.prune_wakes(now_ms, WINDOW_MS, MAX_WAKE_TS);
        }
    }

    /// 是否該落盤。
    pub fn should_flush(&self, now_ms: u64, interval_ms: u64) -> bool {
        now_ms.saturating_sub(self.last_flush_ms) >= interval_ms
    }

    /// 標記已落盤。
    pub fn mark_flushed(&mut self, now_ms: u64) {
        self.last_flush_ms = now_ms;
        self.generated_ts_ms = now_ms;
    }

    /// 原子寫入 `stats.json`。
    pub fn save(&self, path: &Path) -> Result<()> {
        let value = json::to_value(self).map_err(|err| {
            AppError::new(
                ErrorCode::EInternal,
                format!("統計序列化失敗：{}", err.message),
            )
        })?;
        json::write_json_file(path, &value)
    }

    /// 載入；缺檔回預設值。壞檔回 `E_STATE_CORRUPT`（呼叫端可選擇重建）。
    pub fn load(path: &Path, now_ms: u64) -> Result<Stats> {
        let Some(value) = json::read_json_file(path, MAX_BYTES, ErrorCode::EStateCorrupt)? else {
            return Ok(Stats::new(now_ms));
        };
        let stats: Stats = json::from_value(value, ErrorCode::EStateCorrupt, "stats.json")?;
        if stats.schema_version != SCHEMA_VERSION {
            return Err(AppError::new(
                ErrorCode::EStateCorrupt,
                format!("stats.schema_version 必須是 {SCHEMA_VERSION}"),
            )
            .with_detail("got", serde_json::json!(stats.schema_version)));
        }
        Ok(stats)
    }

    /// 目前記錄了幾個 App。
    pub fn app_count(&self) -> usize {
        self.per_app.len()
    }

    /// 某個 App 的統計（UI／測試）。
    pub fn app(&self, package: &str) -> Option<&AppStat> {
        self.per_app.get(package)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let _ = tag;
        crate::util::scratch_dir("stats")
    }

    #[test]
    fn counts_and_per_app() {
        let mut stats = Stats::new(0);
        stats.record_freeze("com.example.app", 1_000);
        stats.record_freeze("com.example.app", 2_000);
        stats.record_wake("com.example.app", WakeReason::T1AdjDrop, 3_000);
        stats.record_unfreeze("com.example.app", 3_000, 1_000, 5_000);
        stats.record_fail();

        assert_eq!(stats.totals.freeze_count, 2);
        assert_eq!(stats.totals.unfreeze_count, 1);
        assert_eq!(stats.totals.wake_count, 1);
        assert_eq!(stats.totals.freeze_fail_count, 1);
        let app = stats.app("com.example.app").expect("存在");
        assert_eq!(app.freeze_count, 2);
        assert_eq!(app.wake_count_total, 1);
        assert_eq!(app.wake_count_24h, 1);
        assert_eq!(app.last_freeze_ts_ms, Some(2_000));
        assert_eq!(app.cpu_rate_milli_pct, 5_000);
        assert_eq!(stats.app_count(), 1);
    }

    #[test]
    fn wake_buckets() {
        let mut stats = Stats::new(0);
        for reason in [
            WakeReason::T1AdjDrop,
            WakeReason::T2AsyncRecv,
            WakeReason::T2SyncRecv,
            WakeReason::T3TopApp,
            WakeReason::T4Event,
            // 以下兩個沒有桶，只計入總數。
            WakeReason::UserCmd,
            WakeReason::Guardian,
        ] {
            stats.record_wake("com.example.app", reason, 0);
        }
        assert_eq!(stats.totals.wake_count, 7);
        assert_eq!(stats.wake_by_reason.t1_adj_drop, 1);
        assert_eq!(stats.wake_by_reason.t2_async_recv, 1);
        assert_eq!(stats.wake_by_reason.t2_sync_recv, 1);
        assert_eq!(stats.wake_by_reason.t3_top_app, 1);
        assert_eq!(stats.wake_by_reason.t4_event, 1);
    }

    #[test]
    fn cpu_estimate_math() {
        let mut stats = Stats::new(0);
        // 凍結 60s、CPU 5% → 3s。
        stats.record_unfreeze("com.example.app", 0, 60_000, 5_000);
        assert_eq!(stats.cpu_estimate.est_saved_cpu_ms, 3_000);
        assert_eq!(stats.cpu_estimate.window_ms, WINDOW_MS);
        // 0% 的 App 不貢獻任何節省。
        stats.record_unfreeze("com.example.other", 0, 60_000, 0);
        assert_eq!(stats.cpu_estimate.est_saved_cpu_ms, 3_000);
    }

    #[test]
    fn twenty_four_hour_window_prunes() {
        let mut stats = Stats::new(0);
        // 三次喚醒：t=1h、t=2h、t=25h。
        stats.record_wake("com.example.app", WakeReason::T1AdjDrop, 3_600_000);
        stats.record_wake("com.example.app", WakeReason::T1AdjDrop, 7_200_000);
        stats.record_wake("com.example.app", WakeReason::T1AdjDrop, 90_000_000);
        assert_eq!(stats.app("com.example.app").expect("app").wake_count_24h, 3);

        // 在 t=26h 修剪：cutoff = 2h，2h 那筆「剛好 24h 前」仍算窗內。
        stats.roll_24h(93_600_000);
        let app = stats.app("com.example.app").expect("app");
        assert_eq!(app.wake_count_24h, 2, "邊界值（剛好 24h）必須保留");
        assert_eq!(app.wake_count_total, 3, "總數不受窗影響");

        // 再過一小時：只剩 25h 那筆。
        stats.roll_24h(97_200_000);
        let app = stats.app("com.example.app").expect("app");
        assert_eq!(app.wake_count_24h, 1);
        assert_eq!(app.wake_ts.len(), 1);
    }

    #[test]
    fn wake_ring_is_capped() {
        let mut stats = Stats::new(0);
        for i in 0..(MAX_WAKE_TS + 50) {
            stats.record_wake("com.example.app", WakeReason::T2AsyncRecv, i as u64);
        }
        let app = stats.app("com.example.app").expect("app");
        assert_eq!(app.wake_ts.len(), MAX_WAKE_TS);
        assert_eq!(app.wake_count_total, (MAX_WAKE_TS + 50) as u64);
    }

    #[test]
    fn per_app_cap_drops_oldest() {
        let mut stats = Stats::new(0);
        for i in 0..(MAX_APPS + 5) {
            stats.record_freeze(&format!("com.example.a{i}"), i as u64);
        }
        assert_eq!(stats.app_count(), MAX_APPS);
        // 最早的那些應該被丟掉。
        assert!(stats.app("com.example.a0").is_none());
        assert!(stats
            .app(&format!("com.example.a{}", MAX_APPS + 4))
            .is_some());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = scratch("save");
        let path = dir.join("stats.json");
        let mut stats = Stats::new(1_000);
        stats.record_freeze("com.example.app", 2_000);
        stats.record_wake("com.example.app", WakeReason::T3TopApp, 3_000);
        stats.save(&path).expect("存檔");

        let back = Stats::load(&path, 5_000).expect("載入");
        assert_eq!(back.totals, stats.totals);
        assert_eq!(back.wake_by_reason, stats.wake_by_reason);
        assert_eq!(
            back.app("com.example.app").expect("app").wake_ts,
            vec![3_000]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_returns_fresh_stats() {
        let dir = scratch("missing");
        let stats = Stats::load(&dir.join("nope.json"), 777).expect("載入");
        assert_eq!(stats.schema_version, SCHEMA_VERSION);
        assert_eq!(stats.generated_ts_ms, 777);
        assert!(stats.per_app.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_reported() {
        let dir = scratch("corrupt");
        let path = dir.join("stats.json");
        std::fs::write(&path, br#"{"schema_version":1}"#).expect("寫入");
        let err = Stats::load(&path, 0).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EStateCorrupt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flush_schedule() {
        let mut stats = Stats::new(1_000);
        assert!(!stats.should_flush(1_500, DEFAULT_FLUSH_MS));
        assert!(stats.should_flush(61_000, DEFAULT_FLUSH_MS));
        stats.mark_flushed(61_000);
        assert_eq!(stats.last_flush_ms, 61_000);
        assert_eq!(stats.generated_ts_ms, 61_000);
        assert!(!stats.should_flush(61_500, DEFAULT_FLUSH_MS));
    }
}
