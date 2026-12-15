//! 指令分派：把 IPC 請求翻成 daemon 動作與 JSON（契約 §10.5）。
//!
//! 放在獨立檔案（而不是塞進已經 1400 行的 `daemon.rs`）的理由：分派層同時碰到
//! 「狀態查詢」與「設定寫入」，把它隔離出來比較好審查；`impl Daemon` 仍在本模組，
//! 對外就是 `Daemon::handle`。
//!
//! 一致性原則：
//! - 所有回應都走 [`crate::error::ok_envelope`]／`err_envelope`（由 `ipc` 負責外殼）。
//! - 寫入類指令都支援 `dry_run`：只回 `planned_actions`，不動任何檔案。
//! - `mode=active` 必須通過 [`crate::daemon::Daemon::can_activate`]（probe＋引擎＋七層完整）。
//! - `paused` 會先 `unfreeze_all`（D15：paused 是安全落點）。

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::config::SET_CONFIG_KEYS;
use crate::daemon::Daemon;
use crate::error::{AppError, ErrorCode, Result};
use crate::ipc::{Handler, Request};
use crate::model::{AppState, Mode, WakeReason};

/// `status` 用的固定文案（避免 UI 誤解「凍結＝節省記憶體」）。
pub const ESTIMATION_NOTE: &str =
    "估計值：以凍結前 CPU 速率移動平均 × 凍結時長估算，非實測；凍結不會釋放記憶體";

impl Daemon {
    /// 分派一個請求。
    pub fn handle(&mut self, request: &Request) -> Result<Value> {
        match request.cmd.as_str() {
            "status" => Ok(self.status_json()),
            "version" => Ok(crate::cli::offline_version()),
            "probe" => Ok(self.probe_json()),
            "list_apps" => Ok(self.list_apps_json(request)),
            "list_processes" => Ok(self.list_processes_json(request)),
            "list_protected" => Ok(self.list_protected_json()),
            "list_whitelist" => Ok(self.list_whitelist_json()),
            "list_candidates" => Ok(self.list_candidates_json(request)),
            "events_tail" => Ok(self.events_tail_json(request)),
            "get_config" => self.get_config_json(request),
            "toggle_whitelist" => self.toggle_whitelist_json(request),
            "toggle_root_inherit" => self.toggle_root_inherit_json(request),
            "set_mode" => self.set_mode_json(request),
            "set_config" => self.set_config_json(request),
            "unfreeze" => self.unfreeze_json(request),
            "unfreeze_all" => self.unfreeze_all_json(request),
            "reset_failures" => self.reset_failures_json(request),
            "export_logs" => self.export_logs_json(request),
            "reset_safe_mode" => self.reset_safe_mode_json(request),
            other => Err(AppError::new(
                ErrorCode::EUsage,
                format!("未知的指令：{other}"),
            )),
        }
    }

    fn now(&self) -> u64 {
        self.now_ms()
    }

    // ------------------------------------------------------------- status ---

    fn status_json(&self) -> Value {
        let now = self.now();
        let frozen_entries: Vec<Value> = self
            .frozen
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "package": entry.package,
                    "uid": entry.uid,
                    "pids": entry.pids(),
                    "engine": entry.engine,
                    "frozen_since_ts_ms": entry.frozen_ts_ms,
                    "frozen_duration_ms": now.saturating_sub(entry.frozen_ts_ms),
                })
            })
            .collect();
        let proc_count: usize = self.frozen.entries.iter().map(|e| e.procs.len()).sum();
        let rss_total: u64 = self.frozen.entries.iter().map(|e| e.rss_kb).sum();
        let would_freeze = self
            .records
            .values()
            .filter(|record| record.state == AppState::WouldFreeze)
            .count();
        let (core_n, vendor_n, _root_n, _self_n) = self.core.counts();
        let stats = &self.stats;

        json!({
            "daemon": {
                "pid": std::process::id(),
                "status": if self.shutting_down.is_some() {
                    "shutting_down"
                } else if self.is_safe_mode() {
                    "safe_mode"
                } else {
                    "running"
                },
                "version": env!("CARGO_PKG_VERSION"),
                "started_ts_ms": self.started_ms,
                "uptime_ms": now.saturating_sub(self.started_ms),
                "mode": self.mode.as_str(),
                "safe_mode": self.is_safe_mode(),
                "safe_mode_reason": self.safe_mode.map(|reason| reason.as_str()),
                "boot_guard_count": 0,
                "watchdog_ok": true,
                "guardian_alive": self.guardian_alive,
                "config_error": Value::Null,
            },
            "engine": {
                "kind": self.engine.kind(),
                "available": self.engine.kind().is_freezer(),
                "detail": { "freezer": self.engine.kind().as_str() },
            },
            "frozen": {
                "app_count": self.frozen.entries.len(),
                "proc_count": proc_count,
                "rss_kb_total": rss_total,
                "entries": frozen_entries,
            },
            "stats": {
                "freeze_count": stats.totals.freeze_count,
                "unfreeze_count": stats.totals.unfreeze_count,
                "freeze_fail_count": stats.totals.freeze_fail_count,
                "wake_count_total": stats.totals.wake_count,
                "wake_by_reason": {
                    "t1_adj_drop": stats.wake_by_reason.t1_adj_drop,
                    "t2_async_recv": stats.wake_by_reason.t2_async_recv,
                    "t2_sync_recv": stats.wake_by_reason.t2_sync_recv,
                    "t3_top_app": stats.wake_by_reason.t3_top_app,
                    "t4_event": stats.wake_by_reason.t4_event,
                },
                "est_saved_cpu_ms": stats.cpu_estimate.est_saved_cpu_ms,
                "estimation_note": ESTIMATION_NOTE,
            },
            "protection": {
                "root_provider": self.root.kind.as_str(),
                "root_inherit_count": self.root.granted.uids.len(),
                "root_list_unavailable": !self.root.is_available(),
                "root_list_error": self.root.unavailable,
                "user_whitelist_count": self.whitelist.count_whitelisted(),
                "core_protected_count": core_n,
                "vendor_protected_count": vendor_n,
            },
            "issues": self.issues,
            "monitor": { "would_freeze_count": would_freeze },
        })
    }

    fn probe_json(&self) -> Value {
        match &self.probe {
            Some(report) => serde_json::to_value(report).unwrap_or_else(|_| json!({})),
            None => json!({
                "performed": false,
                "note": "daemon 尚未執行 probe；請用 `itombstoned probe --json`",
            }),
        }
    }

    // ----------------------------------------------------------- listing ---

    fn app_view(&self, package: &str) -> Option<Value> {
        let snapshot = self.last_scan.get(package)?;
        let record = self.records.get(package)?;
        let stat = self.stats.app(package);
        let stats = crate::model::ViewStats {
            grace_ms: u64::from(self.settings.grace_seconds) * 1_000,
            wake_count_24h: stat.map(|s| s.wake_count_24h).unwrap_or(0),
            sync_recv_count: stat.map(|s| s.sync_recv_count).unwrap_or(0),
            is_whitelisted: self.whitelist.is_protected(package),
            root_inherit: self.whitelist.inherits_root_allowlist(package),
        };
        let frozen = self.frozen_pids_of(package);
        let view = record.to_view(&snapshot.procs, self.now(), &stats, &frozen);
        serde_json::to_value(&view).ok()
    }

    fn list_apps_json(&self, request: &Request) -> Value {
        let filter = request.arg_str("filter").unwrap_or("all");
        let mut entries: Vec<Value> = Vec::new();
        for package in self.last_scan.keys() {
            let Some(view) = self.app_view(package) else {
                continue;
            };
            let keep = match filter {
                "frozen" => view["state"] == json!("frozen"),
                "whitelist" => {
                    view["is_whitelisted"] == json!(true)
                        || view["protection_sources"]
                            .as_array()
                            .map(|sources| {
                                sources.iter().any(|s| {
                                    s == &json!("user_whitelist") || s == &json!("root_allowlist")
                                })
                            })
                            .unwrap_or(false)
                }
                _ => true,
            };
            if keep {
                entries.push(view);
            }
        }
        json!({
            "filter": filter,
            "total": entries.len(),
            "generated_ts_ms": self.now(),
            "entries": entries,
        })
    }

    fn list_processes_json(&self, request: &Request) -> Value {
        let filter = request.arg_str("filter").unwrap_or("all");
        let mut entries: Vec<Value> = Vec::new();
        for (package, snapshot) in &self.last_scan {
            let frozen = self.frozen_pids_of(package);
            for proc in &snapshot.procs {
                let is_frozen = frozen.contains(&proc.pid);
                if filter == "frozen" && !is_frozen {
                    continue;
                }
                entries.push(json!({
                    "package": package,
                    "uid": snapshot.key.uid,
                    "pid": proc.pid,
                    "process_name": proc.process_name,
                    "oom_score_adj": proc.oom_score_adj,
                    "rss_kb": proc.rss_kb,
                    "frozen": is_frozen,
                }));
            }
        }
        entries.sort_by(|a, b| {
            let key = |value: &Value| {
                (
                    value["package"].as_str().unwrap_or("").to_string(),
                    value["pid"].as_i64().unwrap_or(0),
                )
            };
            key(a).cmp(&key(b))
        });
        json!({
            "filter": filter,
            "total": entries.len(),
            "generated_ts_ms": self.now(),
            "entries": entries,
        })
    }

    fn list_protected_json(&self) -> Value {
        let core: Vec<Value> = self
            .core
            .core_packages
            .iter()
            .map(|package| json!({ "package": package, "reason": "core" }))
            .collect();
        let vendor: Vec<Value> = self
            .core
            .vendor_prefixes
            .iter()
            .map(|prefix| json!({ "prefix": prefix, "reason": "vendor_prefix" }))
            .collect();
        let root_eco: Vec<Value> = self
            .core
            .root_eco_packages
            .iter()
            .map(|package| json!({ "package": package }))
            .collect();
        let managers: Vec<Value> = self
            .root
            .managers
            .iter()
            .map(|manager| {
                json!({
                    "package": manager.package,
                    "kind": manager.kind.as_str(),
                    "source": manager.source.as_str(),
                })
            })
            .collect();
        json!({
            "readonly": true,
            "counts": {
                // 契約 §10.5.3：core / vendor / dynamic / root_eco / self
                "core": core.len(),
                "vendor": vendor.len(),
                "dynamic": self.core.dynamic_roles.len(),
                "root_eco": root_eco.len(),
                "self": self.core.self_packages.len(),
                "managers": managers.len(),
            },
            "core": core,
            "vendor": vendor,
            "root_eco": root_eco,
            "dynamic": self.core.dynamic_roles,
            "managers": managers,
            "self_packages": self.core.self_packages,
        })
    }

    /// 可加入白名單的候選（**已安裝的第三方 App**，不要求正在執行）。
    ///
    /// 實機回報：白名單頁只從 `list_apps`（掃描快照）取候選，所以沒在跑的 App
    /// （例如 LINE）完全搜不到。這裡改用安裝清單（`PkgIndex.third_party()`）。
    fn list_candidates_json(&self, request: &Request) -> Value {
        let query = request.arg_str("query").unwrap_or("").to_lowercase();
        let whitelisted: std::collections::HashSet<&str> = self
            .whitelist
            .apps
            .iter()
            .filter(|(_, entry)| entry.whitelist)
            .map(|(package, _)| package.as_str())
            .collect();
        let mut entries: Vec<Value> = Vec::new();
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut packages = self.pkg.third_party();
        packages.sort_by(|a, b| a.package.cmp(&b.package));
        for entry in packages {
            if !seen.insert(entry.package.as_str()) {
                continue;
            }
            if !query.is_empty() && !entry.package.to_lowercase().contains(&query) {
                continue;
            }
            let label = self
                .records
                .get(&entry.package)
                .and_then(|record| record.label.clone())
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| entry.package.clone());
            entries.push(json!({
                "package": entry.package,
                "label": label,
                "uid": entry.uid,
                "app_id": entry.app_id,
                "user_id": entry.user_id,
                "installed": true,
                "is_whitelisted": whitelisted.contains(entry.package.as_str()),
                "is_system": false,
            }));
            if entries.len() >= 500 {
                break;
            }
        }
        json!({
            "query": query,
            "total": entries.len(),
            "entries": entries,
            "source": "installed_third_party",
        })
    }

    fn list_whitelist_json(&self) -> Value {
        let mut custom: Vec<Value> = Vec::new();
        for (package, entry) in &self.whitelist.apps {
            if !entry.whitelist {
                continue;
            }
            custom.push(json!({
                "package": package,
                "installed": self.pkg.lookup(package).is_some(),
                "note": entry.note,
                "source": "user",
            }));
        }
        for package in &self.whitelist.extra_protect.packages {
            if self
                .whitelist
                .apps
                .get(package)
                .map(|e| e.whitelist)
                .unwrap_or(false)
            {
                continue;
            }
            custom.push(json!({
                "package": package,
                "installed": self.pkg.lookup(package).is_some(),
                "note": "",
                "source": "extra_package",
            }));
        }
        let root_inherit: Vec<Value> = self
            .root
            .granted
            .packages
            .iter()
            .map(|(package, uid)| {
                json!({
                    "package": package,
                    "uid": uid,
                    "installed": self.pkg.lookup(package).is_some(),
                    "inherit": self.whitelist.inherits_root_allowlist(package),
                    "waived": !self.whitelist.inherits_root_allowlist(package),
                })
            })
            .collect();
        let uid_only = self
            .root
            .granted
            .uids
            .len()
            .saturating_sub(self.root.granted.packages.len());
        let uninstalled = custom
            .iter()
            .filter(|entry| entry["installed"] == json!(false))
            .count();
        json!({
            "custom": custom,
            "root_inherit": root_inherit,
            "extra_protect": {
                "packages": self.whitelist.extra_protect.packages,
                "uids": self.whitelist.extra_protect.uids,
            },
            "vendor_waived": self.whitelist.vendor_waived_packages,
            "counts": {
                "custom": custom.len(),
                "root_inherit": root_inherit.len(),
                "uninstalled": uninstalled,
                "uid_only": uid_only,
            },
        })
    }

    fn events_tail_json(&self, request: &Request) -> Value {
        let lines = request
            .args
            .get("lines")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 500) as usize;
        let take = lines.min(self.events.len());
        let skip = self.events.len() - take;
        let events: Vec<Value> = self
            .events
            .iter()
            .skip(skip)
            .filter_map(|event| serde_json::to_value(event).ok())
            .collect();
        json!({ "count": events.len(), "truncated": take < self.events.len(), "lines": events })
    }

    // ------------------------------------------------------------ config ---

    fn get_config_json(&self, request: &Request) -> Result<Value> {
        match request.arg_str("key") {
            Some(key) => {
                let value = self.settings.get_flat(key).ok_or_else(|| {
                    AppError::new(
                        ErrorCode::EConfigUnknownKey,
                        format!("未知的設定 key：{key}"),
                    )
                    .with_detail("key", json!(key))
                })?;
                Ok(json!({ "key": key, "value": value }))
            }
            None => {
                let settings = serde_json::to_value(&self.settings).map_err(|err| {
                    AppError::new(ErrorCode::EInternal, format!("設定序列化失敗：{err}"))
                })?;
                Ok(json!({ "settings": settings }))
            }
        }
    }

    fn toggle_whitelist_json(&mut self, request: &Request) -> Result<Value> {
        let package = require_package(request)?;
        let before = self.whitelist.is_protected(&package);
        if request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "package": package,
                "whitelisted_before": before,
                "whitelisted_after": !before,
                "changed": false,
                "planned_actions": [{
                    "action": "toggle_whitelist",
                    "package": package,
                    "would_execute": true,
                }],
            }));
        }
        let after = self.whitelist.toggle(&package, self.now())?;
        self.whitelist
            .save_atomic(&self.paths.whitelist)
            .map_err(|err| {
                crate::log::error(
                    "config",
                    &format!(
                        "寫入 {} 失敗：{}",
                        self.paths.whitelist.display(),
                        err.message
                    ),
                );
                config_io("whitelist.json", err)
            })?;
        // 讀回驗證：若檔案系統沒真的寫進去（SELinux／唯讀掛載），這裡就失敗，
        // 而不是讓 UI 顯示成功、下次開機才發現不見。
        match crate::config::Whitelist::load(&self.paths.whitelist) {
            Ok(reloaded) if reloaded.is_protected(&package) == after => {
                crate::log::info(
                    "config",
                    &format!(
                        "白名單已儲存：{package}={after} → {}（共 {} 筆）",
                        self.paths.whitelist.display(),
                        reloaded.apps.len()
                    ),
                );
            }
            Ok(_) => {
                return Err(AppError::new(
                    ErrorCode::EConfigIo,
                    "whitelist.json 寫入後讀回不一致（檔案可能位於唯讀掛載）",
                ));
            }
            Err(err) => {
                return Err(AppError::new(
                    ErrorCode::EConfigIo,
                    format!("whitelist.json 寫入後無法讀回：{}", err.message),
                ));
            }
        }
        if after {
            self.record_event(
                crate::model::EventLine::new(
                    crate::model::LogLevel::Info,
                    crate::model::EventAction::Config,
                    self.now(),
                )
                .with_app(package.clone(), 0)
                .with_reason("whitelist_added"),
            );
        }
        Ok(json!({
            "dry_run": false,
            "package": package,
            "whitelisted_before": before,
            "whitelisted_after": after,
            "changed": before != after,
        }))
    }

    fn toggle_root_inherit_json(&mut self, request: &Request) -> Result<Value> {
        let package = require_package(request)?;
        let enabled = request
            .args
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| AppError::new(ErrorCode::EUsage, "缺少 enabled 參數"))?;
        let before = self.whitelist.inherits_root_allowlist(&package);
        if request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "package": package,
                "root_inherit_before": before,
                "root_inherit_after": enabled,
                "changed": false,
                "planned_actions": [{
                    "action": "toggle_root_inherit",
                    "package": package,
                    "would_execute": true,
                }],
            }));
        }
        let after = self
            .whitelist
            .set_root_inherit(&package, enabled, self.now())?;
        self.whitelist
            .save_atomic(&self.paths.whitelist)
            .map_err(|err| {
                crate::log::error(
                    "config",
                    &format!(
                        "寫入 {} 失敗：{}",
                        self.paths.whitelist.display(),
                        err.message
                    ),
                );
                config_io("whitelist.json", err)
            })?;
        crate::log::info(
            "config",
            &format!(
                "root 繼承已更新：{package}={after} → {}",
                self.paths.whitelist.display()
            ),
        );
        Ok(json!({
            "dry_run": false,
            "package": package,
            "root_inherit_before": before,
            "root_inherit_after": after,
            "changed": before != after,
            "warning": if enabled { Value::Null } else { json!("解除繼承後，root App 可能被凍結而失去背景能力") },
        }))
    }

    fn set_mode_json(&mut self, request: &Request) -> Result<Value> {
        let raw = request
            .arg_str("mode")
            .ok_or_else(|| AppError::new(ErrorCode::EUsage, "缺少 mode 參數"))?;
        let mode = Mode::parse(raw).ok_or_else(|| {
            AppError::new(
                ErrorCode::EConfigRange,
                format!("mode 只能是 active|monitor_only|paused，實際為 {raw}"),
            )
        })?;
        if mode == Mode::Active && self.is_safe_mode() {
            return Err(AppError::new(
                ErrorCode::ESafeMode,
                "安全模式中不可切到積極模式（請先排除問題並重新啟用）",
            )
            .with_detail("reason", json!(self.safe_mode.map(|r| r.as_str()))));
        }
        if mode == Mode::Active && !self.can_activate() {
            return Err(AppError::new(
                ErrorCode::EModeRejected,
                "尚未通過 probe／引擎不可用，不能切到積極模式",
            )
            .with_detail("reason", json!("can_activate_false")));
        }
        let before = self.mode;
        if request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "mode_before": before.as_str(),
                "mode_after": mode.as_str(),
                "changed": false,
                "unfrozen_count": 0,
                "planned_actions": [{ "action": "set_mode", "mode": mode.as_str(), "would_execute": true }],
            }));
        }
        let mut unfrozen = 0usize;
        if mode == Mode::Paused && before != Mode::Paused {
            let actions = self.unfreeze_all(WakeReason::ModeChange)?;
            unfrozen = actions
                .iter()
                .filter(|action| matches!(action, crate::daemon::DaemonAction::Unfreeze { .. }))
                .count();
        }
        self.mode = mode;
        self.settings.mode = mode;
        self.settings
            .save_atomic(&self.paths.settings)
            .map_err(|err| config_io("settings.json", err))?;
        Ok(json!({
            "dry_run": false,
            "mode_before": before.as_str(),
            "mode_after": mode.as_str(),
            "changed": before != mode,
            "unfrozen_count": unfrozen,
            "probe_required": false,
        }))
    }

    fn set_config_json(&mut self, request: &Request) -> Result<Value> {
        let key = request
            .arg_str("key")
            .ok_or_else(|| AppError::new(ErrorCode::EUsage, "缺少 key 參數"))?;
        let value = request
            .arg_str("value")
            .ok_or_else(|| AppError::new(ErrorCode::EUsage, "缺少 value 參數"))?;
        if !SET_CONFIG_KEYS.contains(&key) {
            return Err(AppError::new(
                ErrorCode::EConfigUnknownKey,
                format!("未知的設定 key：{key}"),
            )
            .with_detail("key", json!(key)));
        }
        // dry_run：在複本上驗證，不落地。
        if request.dry_run {
            let mut probe = self.settings.clone();
            let after = probe.set_flat(key, value)?;
            return Ok(json!({
                "dry_run": true,
                "key": key,
                "value_before": self.settings.get_flat(key),
                "value_after": after,
                "changed": false,
                "planned_actions": [{ "action": "set_config", "key": key, "would_execute": true }],
            }));
        }
        let before = self.settings.get_flat(key);
        let after = self.settings.set_flat(key, value)?;
        if key == "mode" {
            // `set-config mode …` 與 `set-mode` 必須走同一道守門。
            if let Some(mode) = after.as_str().and_then(Mode::parse) {
                if mode == Mode::Active && !self.can_activate() {
                    self.settings.mode = self.mode;
                    return Err(AppError::new(
                        ErrorCode::EModeRejected,
                        "尚未通過 probe／引擎不可用，不能切到積極模式",
                    ));
                }
                self.mode = mode;
            }
        }
        self.settings
            .save_atomic(&self.paths.settings)
            .map_err(|err| config_io("settings.json", err))?;
        Ok(json!({
            "dry_run": false,
            "key": key,
            "value_before": before,
            "value_after": after,
            "changed": before != Some(after.clone()),
        }))
    }

    // ---------------------------------------------------------- safe mode --

    /// 清除安全模式（使用者明確表示「我已排除問題」）。
    fn reset_safe_mode_json(&mut self, request: &Request) -> Result<Value> {
        if request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "safe_mode_before": self.safe_mode.map(|r| r.as_str()),
                "planned_actions": [{ "action": "reset_safe_mode", "would_execute": true }],
            }));
        }
        let before = self.safe_mode.map(|r| r.as_str());
        self.clear_safe_mode();
        // 標記檔與 boot_guard 計數一起清：否則下次開機又會進安全模式。
        let marker = crate::state::SafeModeMarker::new(self.paths.state_dir.join("safe_mode"));
        let _ = marker.clear();
        let mut guard = crate::state::BootGuard::load(self.paths.state_dir.join("boot_guard"));
        if let Err(err) = guard.clear() {
            crate::log::warn("daemon", &format!("boot_guard 清零失敗：{}", err.message));
        }
        crate::log::info(
            "daemon",
            &format!("使用者清除安全模式（原：{}）", before.unwrap_or("none")),
        );
        Ok(json!({
            "dry_run": false,
            "safe_mode_before": before,
            "safe_mode_after": Value::Null,
            "mode": self.mode.as_str(),
        }))
    }

    // -------------------------------------------------------------- export --

    /// 把事件、統計、凍結清單、設定與日誌檔尾端寫成一個文字檔到指定目錄。
    ///
    /// 安全性：路徑必須是絕對路徑、不得含 `..`，且只允許
    /// `/sdcard`、`/storage/emulated`、`/data/media/0`、`/data/local/tmp`
    /// 底下，或模組自己的目錄（測試與除錯用）。
    fn export_logs_json(&mut self, request: &Request) -> Result<Value> {
        let raw = request
            .arg_str("dir")
            .ok_or_else(|| AppError::new(ErrorCode::EUsage, "缺少 dir 參數"))?;
        let dir = sanitize_export_dir(raw, &self.paths.logs_dir)?;
        if request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "dir": dir.to_string_lossy(),
                "planned_actions": [{ "action": "export_logs", "dir": dir.to_string_lossy(), "would_execute": true }],
            }));
        }
        std::fs::create_dir_all(&dir)
            .map_err(|err| AppError::io(ErrorCode::EExportFailed, "create_dir", &dir, &err))?;
        let stamp = self.now();
        let file = dir.join(format!("itombstone-logs-{stamp}.txt"));
        let mut body = String::new();
        body.push_str(&format!(
            "iTombstone Pro {} 日誌匯出\n時間（epoch ms）：{stamp}\n模式：{}\n引擎：{}\n安全模式：{}\n\n",
            env!("CARGO_PKG_VERSION"),
            self.mode.as_str(),
            self.engine.kind().as_str(),
            self.safe_mode.map(|r| r.as_str()).unwrap_or("none"),
        ));
        body.push_str("=== 事件（舊→新）===\n");
        for event in &self.events {
            body.push_str(&format!(
                "{} | {:?} | {:?} | {} | {}\n",
                event.ts_ms,
                event.level,
                event.action,
                event.package.as_deref().unwrap_or("-"),
                event.reason.as_deref().unwrap_or("-")
            ));
        }
        body.push_str("\n=== 凍結清單 ===\n");
        for entry in &self.frozen.entries {
            body.push_str(&format!(
                "{} uid={} pids={:?} since={} rss_kb={} engine={:?}\n",
                entry.package,
                entry.uid,
                entry.pids(),
                entry.frozen_ts_ms,
                entry.rss_kb,
                entry.engine
            ));
        }
        body.push_str("\n=== 統計 ===\n");
        body.push_str(&format!(
            "freeze={} unfreeze={} fail={} wake={} est_cpu_ms={}\n",
            self.stats.totals.freeze_count,
            self.stats.totals.unfreeze_count,
            self.stats.totals.freeze_fail_count,
            self.stats.totals.wake_count,
            self.stats.cpu_estimate.est_saved_cpu_ms
        ));
        body.push_str("\n=== 設定 ===\n");
        if let Ok(text) = serde_json::to_string_pretty(&self.settings) {
            body.push_str(&text);
            body.push('\n');
        }
        if let Ok(log_tail) =
            crate::util::fs::read_string_capped(&self.paths.log_file, crate::util::fs::MAX_LARGE)
        {
            let tail: String = log_tail
                .chars()
                .rev()
                .take(128 * 1024)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            body.push_str("\n=== itombstoned.log（尾端 128KB）===\n");
            body.push_str(&tail);
            body.push('\n');
        }
        crate::util::fs::atomic_write_str(&file, &body).map_err(|err| {
            AppError::new(
                ErrorCode::EExportFailed,
                format!("寫入 {} 失敗：{}", file.display(), err.message),
            )
            .with_detail("dir", json!(dir.to_string_lossy()))
        })?;
        let bytes = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        Ok(json!({
            "dry_run": false,
            "dir": dir.to_string_lossy(),
            "path": file.to_string_lossy(),
            "bytes": bytes,
            "events": self.events.len(),
            "frozen_apps": self.frozen.entries.len(),
        }))
    }

    // ------------------------------------------------------------- actions --

    fn unfreeze_json(&mut self, request: &Request) -> Result<Value> {
        let package = require_package(request)?;
        let Some(entry) = self.frozen.find(&package).cloned() else {
            return Err(
                AppError::new(ErrorCode::ENotFrozen, "該 App 目前不在凍結清單中")
                    .with_detail("package", json!(package)),
            );
        };
        if request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "package": package,
                "pids": entry.pids(),
                "planned_actions": [{ "action": "unfreeze", "package": package, "pids": entry.pids(), "would_execute": true }],
            }));
        }
        let now = self.now();
        let duration_ms = now.saturating_sub(entry.frozen_ts_ms);
        let report = self.engine.unfreeze(&entry)?;
        self.stats.record_unfreeze(&package, now, duration_ms, 0);
        self.record_event(
            crate::model::EventLine::new(
                crate::model::LogLevel::Info,
                crate::model::EventAction::Unfreeze,
                now,
            )
            .with_app(package.clone(), entry.uid)
            .with_reason("user_cmd"),
        );
        self.frozen.remove(&package);
        self.persist_state()?;
        if let Some(record) = self.records.get_mut(&package) {
            record.state = AppState::Cooldown;
            record.frozen_since_ms = None;
            record.cooldown_until_ms = Some(
                now.saturating_add(u64::from(self.settings.grace.reentry_cooldown_seconds) * 1_000),
            );
        }
        self.watch.rebuild(&self.frozen);
        Ok(json!({
            "dry_run": false,
            "package": package,
            "unfrozen": true,
            "pids": report.unfrozen_pids,
            "failed_pids": report.failed.iter().map(|f| f.pid).collect::<Vec<_>>(),
            "elapsed_ms": report.elapsed_ms,
        }))
    }

    fn unfreeze_all_json(&mut self, request: &Request) -> Result<Value> {
        let force = request.arg_bool("force").unwrap_or(false);
        if request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "requested_apps": self.frozen.entries.len(),
                "planned_actions": [{ "action": "unfreeze_all", "requested_apps": self.frozen.entries.len(), "would_execute": true }],
            }));
        }
        let started = self.now();
        let requested_apps = self.frozen.entries.len();
        let requested_pids: usize = self.frozen.entries.iter().map(|e| e.procs.len()).sum();
        // 先記下每個 App 的 pid 數；entry 成功解凍後就會被移除，之後查不到。
        let pid_counts: std::collections::HashMap<String, usize> = self
            .frozen
            .entries
            .iter()
            .map(|entry| (entry.package.clone(), entry.procs.len()))
            .collect();
        let actions = self.unfreeze_all(WakeReason::UserCmd)?;
        let mut succeeded_apps = 0usize;
        let mut succeeded_pids = 0usize;
        let mut failed: Vec<Value> = Vec::new();
        let mut skipped: Vec<Value> = Vec::new();
        for action in &actions {
            match action {
                crate::daemon::DaemonAction::Unfreeze { package, .. } => {
                    succeeded_apps += 1;
                    succeeded_pids += pid_counts.get(package).copied().unwrap_or(0);
                }
                crate::daemon::DaemonAction::ThawFailed { package, code } => {
                    failed.push(json!({"package": package, "code": code}));
                }
                crate::daemon::DaemonAction::StateChanged { package, .. } => {
                    skipped.push(json!({"package": package, "reason": "state_changed"}));
                }
                _ => {}
            }
        }
        Ok(json!({
            "dry_run": false,
            "requested_apps": requested_apps,
            "requested_pids": requested_pids,
            "succeeded_apps": succeeded_apps,
            "succeeded_pids": succeeded_pids,
            "failed": failed,
            "skipped": skipped,
            "elapsed_ms": self.now().saturating_sub(started),
            "force": force,
            "mode_after": self.mode.as_str(),
        }))
    }

    fn reset_failures_json(&mut self, request: &Request) -> Result<Value> {
        let target = request.arg_str("package").map(str::to_string);
        if request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "package": target,
                "planned_actions": [{ "action": "reset_failures", "package": target, "would_execute": true }],
            }));
        }
        let mut reset = 0usize;
        for (package, record) in self.records.iter_mut() {
            if target.as_ref().map(|t| t == package).unwrap_or(true) {
                record.clear_failures();
                if record.state == AppState::BlockedThisBoot {
                    record.state = AppState::GraceCountdown;
                }
                reset += 1;
            }
        }
        Ok(json!({ "dry_run": false, "reset": reset, "package": target }))
    }
}

fn config_io(file: &str, err: AppError) -> AppError {
    AppError::new(
        ErrorCode::EConfigIo,
        format!("寫入 {file} 失敗：{}", err.message),
    )
    .with_detail("file", json!(file))
}

/// 匯出目錄的白名單與 `..` 檢查。
fn sanitize_export_dir(raw: &str, module_logs_dir: &std::path::Path) -> Result<std::path::PathBuf> {
    let path = std::path::Path::new(raw);
    if !path.is_absolute() {
        return Err(AppError::new(
            ErrorCode::EExportDirInvalid,
            "匯出目錄必須是絕對路徑",
        ));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(AppError::new(
            ErrorCode::EExportDirInvalid,
            "路徑不可包含 ..",
        ));
    }
    let module_root = module_logs_dir.parent().unwrap_or(module_logs_dir);
    let allow: [&std::path::Path; 4] = [
        std::path::Path::new("/sdcard"),
        std::path::Path::new("/storage/emulated"),
        std::path::Path::new("/data/media/0"),
        std::path::Path::new("/data/local/tmp"),
    ];
    let under = |base: &std::path::Path| path.starts_with(base);
    if under(module_root) || allow.iter().any(|base| under(base)) {
        Ok(path.to_path_buf())
    } else {
        Err(AppError::new(
            ErrorCode::EExportDirInvalid,
            format!("不允許匯出到 {raw}（只允許 sdcard/Download、/data/local/tmp 或模組目錄）"),
        )
        .with_detail("dir", json!(raw)))
    }
}

fn require_package(request: &Request) -> Result<String> {
    let raw = request
        .arg_str("package")
        .ok_or_else(|| AppError::new(ErrorCode::EUsage, "缺少 package 參數"))?;
    crate::cli::require_package(raw)
}

/// `ipc::Handler` 的實作：把 `Arc<Mutex<Daemon>>` 包成可放進 IPC 執行緒的物件。
pub struct DaemonHandler {
    pub daemon: Arc<Mutex<Daemon>>,
}

impl DaemonHandler {
    pub fn new(daemon: Arc<Mutex<Daemon>>) -> Self {
        DaemonHandler { daemon }
    }
}

impl Handler for DaemonHandler {
    fn handle(&mut self, request: &Request) -> Result<Value> {
        let mut guard = self
            .daemon
            .lock()
            .map_err(|_| AppError::new(ErrorCode::EInternal, "daemon 鎖中毒"))?;
        guard.handle(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProtectedCore, Settings, Whitelist};
    use crate::daemon::{Daemon, DaemonInit, DaemonPaths, DisablePaths, FreezeOps};
    use crate::filter::{L5Snapshot, SysFacts};
    use crate::model::{
        fingerprint_hex, AppKey, AppSnapshot, EngineKind, FreezePlan, FreezeReport, FrozenEntry,
        FrozenProc, FrozenStateFile, ProcInfo, UnfreezeReport,
    };
    use crate::pkg::PkgIndex;
    use crate::rootmgr::RootState;
    use crate::state::StateStore;
    use crate::util::FixedClock;
    use std::path::PathBuf;

    const UID: u32 = 10234;

    struct FakeFreezer {
        unfreezes: Vec<String>,
    }

    impl FreezeOps for FakeFreezer {
        fn kind(&self) -> EngineKind {
            EngineKind::CgroupV2Binder
        }

        fn freeze(
            &mut self,
            plan: &FreezePlan,
            _rss: u64,
            _cpu: u64,
            persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>,
        ) -> Result<FreezeReport> {
            let entry = FrozenEntry {
                package: plan.app.package.clone(),
                uid: plan.app.uid,
                engine: EngineKind::CgroupV2Binder,
                frozen_ts_ms: 1,
                fingerprint: fingerprint_hex(1),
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

    fn scratch(tag: &str) -> PathBuf {
        let _ = tag;
        crate::util::scratch_dir("handler")
    }

    fn index(list: &str) -> PkgIndex {
        PkgIndex::build(list, &[], 0, true)
    }

    fn snapshot(package: &str, uid: u32, pids: &[(i32, i32)]) -> AppSnapshot {
        AppSnapshot::new(
            AppKey::new(package, uid),
            None,
            pids.iter()
                .map(|(pid, adj)| ProcInfo {
                    pid: *pid,
                    starttime_ticks: 1,
                    oom_score_adj: *adj,
                    rss_kb: 1024,
                    cpu_ms: 0,
                    in_top_app_cpuset: false,
                    has_binder: true,
                    process_name: format!("{package}:{pid}"),
                    runtime_protected: None,
                })
                .collect(),
            0,
        )
    }

    fn daemon(tag: &str, list: &str, stats_setup: impl FnOnce(&mut Daemon)) -> (Daemon, PathBuf) {
        let dir = scratch(tag);
        let mut d = Daemon::new(DaemonInit {
            settings: Settings::default(),
            whitelist: Whitelist::default(),
            core: ProtectedCore::builtin(),
            root: RootState::none(),
            pkg: index(list),
            frozen: FrozenStateFile::empty("boot", 0, 1),
            store: StateStore::new(dir.join("state/frozen.state")),
            engine: Box::new(FakeFreezer {
                unfreezes: Vec::new(),
            }),
            clock: Box::new(FixedClock::new(1_000_000)),
            disable_paths: DisablePaths {
                disable: dir.join("disable"),
                remove: dir.join("remove"),
            },
            l5: L5Snapshot::unavailable(),
            sys: SysFacts::empty(),
        });
        d.set_paths(DaemonPaths::under(&dir));
        d.started_ms = 500_000;
        stats_setup(&mut d);
        (d, dir)
    }

    fn request(cmd: &str, args: Value) -> Request {
        Request::new("test", cmd, args)
    }

    #[test]
    fn status_contains_every_contract_section() {
        let (mut daemon, dir) = daemon("status", "com.example.app 10234 0 /data 3003\n", |_| {});
        let value = daemon.handle(&request("status", json!({}))).expect("狀態");
        for key in [
            "daemon",
            "engine",
            "frozen",
            "stats",
            "protection",
            "issues",
            "monitor",
        ] {
            assert!(value.get(key).is_some(), "缺少 {key}");
        }
        assert_eq!(value["daemon"]["mode"], json!("monitor_only"));
        assert_eq!(value["engine"]["kind"], json!("cgroup_v2_binder"));
        assert_eq!(value["stats"]["freeze_count"], json!(0));
        assert!(value["stats"]["estimation_note"]
            .as_str()
            .unwrap_or("")
            .contains("估計"));
        assert!(
            value["protection"]["core_protected_count"]
                .as_u64()
                .unwrap_or(0)
                > 0
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_apps_uses_last_scan_and_filters() {
        let list = "com.example.app 10234 0 /data 3003\ncom.example.other 10235 0 /data 3003\n";
        let (mut daemon, dir) = daemon("list", list, |d| {
            let snap = snapshot("com.example.app", UID, &[(12001, 950), (12002, 950)]);
            d.last_scan.insert("com.example.app".into(), snap);
            let other = snapshot("com.example.other", 10235, &[(12003, 950)]);
            d.last_scan.insert("com.example.other".into(), other);
            d.records.insert(
                "com.example.app".to_string(),
                crate::model::AppRecord::new(AppKey::new("com.example.app", UID), None),
            );
            d.records.insert(
                "com.example.other".to_string(),
                crate::model::AppRecord::new(AppKey::new("com.example.other", 10235), None),
            );
            d.records.get_mut("com.example.app").expect("record").state =
                crate::model::AppState::Frozen;
        });

        let all = daemon
            .handle(&request("list_apps", json!({"filter":"all"})))
            .expect("all");
        assert_eq!(all["total"], json!(2));
        let entry = &all["entries"][0];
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
            assert!(entry.get(key).is_some(), "缺少欄位 {key}");
        }
        assert_eq!(entry["process_count"], json!(2));
        assert!(entry["processes"][0]["process_name"]
            .as_str()
            .unwrap_or("")
            .contains(":12001"));

        let frozen = daemon
            .handle(&request("list_apps", json!({"filter":"frozen"})))
            .expect("frozen");
        assert_eq!(frozen["total"], json!(1));
        assert_eq!(frozen["entries"][0]["package"], json!("com.example.app"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_whitelist_persists_and_supports_dry_run() {
        let (mut daemon, dir) = daemon("wl", "com.example.app 10234 0 /data 3003\n", |_| {});
        // 先跑 dry_run：不得落盤。
        let mut req = request("toggle_whitelist", json!({"package":"com.example.app"}));
        req.dry_run = true;
        let value = daemon.handle(&req).expect("dry");
        assert_eq!(value["dry_run"], json!(true));
        assert_eq!(value["whitelisted_after"], json!(true));
        assert!(!daemon.paths.whitelist.exists(), "dry_run 不得落盤");

        let req = request("toggle_whitelist", json!({"package":"com.example.app"}));
        let value = daemon.handle(&req).expect("寫入");
        assert_eq!(value["whitelisted_after"], json!(true));
        assert!(daemon.paths.whitelist.exists(), "必須落盤");

        // 寫回的檔案可被重新載入。
        let reloaded = Whitelist::load(&daemon.paths.whitelist).expect("重載");
        assert!(reloaded.is_protected("com.example.app"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_mode_active_is_rejected_without_probe() {
        let (mut daemon, dir) = daemon("mode", "", |_| {});
        let err = daemon
            .handle(&request("set_mode", json!({"mode":"active"})))
            .expect_err("必須拒絕");
        assert_eq!(err.code, ErrorCode::EModeRejected);

        // monitor_only 可以切。
        let value = daemon
            .handle(&request("set_mode", json!({"mode":"monitor_only"})))
            .expect("切換");
        assert_eq!(value["mode_after"], json!("monitor_only"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_config_validates_and_dry_run_does_not_persist() {
        let (mut daemon, dir) = daemon("config", "", |_| {});
        let err = daemon
            .handle(&request(
                "set_config",
                json!({"key":"grace_seconds","value":"2"}),
            ))
            .expect_err("超出範圍");
        assert_eq!(err.code, ErrorCode::EConfigRange);

        let mut req = request("set_config", json!({"key":"grace_seconds","value":"20"}));
        req.dry_run = true;
        let value = daemon.handle(&req).expect("dry");
        assert_eq!(value["value_after"], json!(20));
        assert_eq!(daemon.settings.grace_seconds, 10);
        assert!(!daemon.paths.settings.exists());

        let value = daemon
            .handle(&request(
                "set_config",
                json!({"key":"grace_seconds","value":"20"}),
            ))
            .expect("寫入");
        assert_eq!(value["value_after"], json!(20));
        assert_eq!(daemon.settings.grace_seconds, 20);
        assert!(daemon.paths.settings.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unfreeze_removes_entry_and_sets_cooldown() {
        let (mut daemon, dir) = daemon("unfreeze", "com.example.app 10234 0 /data 3003\n", |d| {
            let entry = FrozenEntry {
                package: "com.example.app".into(),
                uid: UID,
                engine: EngineKind::CgroupV2Binder,
                frozen_ts_ms: 1,
                fingerprint: String::new(),
                procs: vec![FrozenProc {
                    pid: 12001,
                    starttime_ticks: 1,
                    binder_frozen: true,
                    cgroup_frozen: true,
                    sigstop: false,
                }],
                rss_kb: 0,
                cpu_ms_before: 0,
            };
            d.frozen.upsert(entry);
            d.records.insert(
                "com.example.app".to_string(),
                crate::model::AppRecord::new(AppKey::new("com.example.app", UID), None),
            );
        });

        let value = daemon
            .handle(&request("unfreeze", json!({"package":"com.example.app"})))
            .expect("解凍");
        assert_eq!(value["unfrozen"], json!(true));
        assert_eq!(value["pids"], json!([12001]));
        assert!(daemon.frozen.entries.is_empty());
        assert_eq!(
            daemon.records.get("com.example.app").map(|r| r.state),
            Some(AppState::Cooldown)
        );

        // 再解凍一次 → E_NOT_FROZEN。
        let err = daemon
            .handle(&request("unfreeze", json!({"package":"com.example.app"})))
            .expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ENotFrozen);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn events_tail_returns_recent_events() {
        let (mut daemon, dir) = daemon("events", "", |d| {
            for i in 0..5 {
                d.record_event(
                    crate::model::EventLine::new(
                        crate::model::LogLevel::Info,
                        crate::model::EventAction::Freeze,
                        i,
                    )
                    .with_app(format!("com.example.a{i}"), 10000 + i as u32),
                );
            }
        });
        let value = daemon
            .handle(&request("events_tail", json!({"lines": 3})))
            .expect("事件");
        assert_eq!(value["count"], json!(3));
        assert_eq!(value["lines"][2]["ts_ms"], json!(4));
        assert_eq!(value["truncated"], json!(true), "5 筆只回 3 筆 → 有截斷");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_candidates_includes_installed_but_not_running() {
        // 沒有任何 last_scan 資料（App 沒在跑）也要搜得到。
        let (mut daemon, dir) = daemon(
            "cands",
            "com.example.app 10234 0 /data 3003\njp.naver.line.android 10236 0 /data 3003\n",
            |_| {},
        );
        let all = daemon
            .handle(&request("list_candidates", json!({})))
            .expect("全部");
        assert_eq!(all["total"], json!(2), "{}", all);
        let jp = daemon
            .handle(&request("list_candidates", json!({"query":"jp"})))
            .expect("搜尋");
        assert_eq!(jp["total"], json!(1));
        assert_eq!(jp["entries"][0]["package"], json!("jp.naver.line.android"));
        assert_eq!(jp["entries"][0]["is_whitelisted"], json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_logs_writes_file_and_rejects_bad_dirs() {
        let (mut daemon, dir) = daemon("export", "", |d| {
            d.record_event(
                crate::model::EventLine::new(
                    crate::model::LogLevel::Info,
                    crate::model::EventAction::Freeze,
                    42,
                )
                .with_app("com.example.app", 10234)
                .with_reason("test"),
            );
        });
        let out = dir.join("exports");
        let value = daemon
            .handle(&request(
                "export_logs",
                json!({"dir": out.to_string_lossy()}),
            ))
            .expect("匯出");
        let path = std::path::PathBuf::from(value["path"].as_str().expect("path"));
        assert!(path.exists(), "檔案必須存在");
        let text = std::fs::read_to_string(&path).expect("讀回");
        assert!(
            text.contains("iTombstone Pro"),
            "{}",
            &text[..80.min(text.len())]
        );
        assert!(text.contains("com.example.app"), "事件要寫進去");
        assert!(value["bytes"].as_u64().unwrap_or(0) > 0);

        // 相對路徑與 .. 都要拒絕
        for bad in ["relative/dir", "/sdcard/../data"] {
            let err = daemon
                .handle(&request("export_logs", json!({"dir": bad})))
                .expect_err("應拒絕");
            assert_eq!(err.code, ErrorCode::EExportDirInvalid);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_safe_mode_clears_flags_and_files() {
        let (mut daemon, dir) = daemon("reset_safe", "", |_| {});
        let marker = dir.join("state/safe_mode");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        std::fs::write(&marker, "watchdog").expect("marker");
        std::fs::write(dir.join("state/boot_guard"), "3|1|2.0.6").expect("guard");
        daemon.enter_safe_mode(crate::state::SafeModeReason::Watchdog);
        assert!(daemon.is_safe_mode());
        let err = daemon
            .handle(&request("set_mode", json!({"mode":"active"})))
            .expect_err("安全模式必須拒絕");
        assert_eq!(err.code, ErrorCode::ESafeMode);

        let value = daemon
            .handle(&request("reset_safe_mode", json!({})))
            .expect("清除");
        assert_eq!(value["safe_mode_after"], Value::Null);
        assert!(!daemon.is_safe_mode());
        assert!(!marker.exists(), "標記檔要一起清掉");
        let guard = crate::state::BootGuard::load(dir.join("state/boot_guard"));
        assert_eq!(guard.count(), 0, "boot_guard 要清零");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_command_is_usage_error() {
        let (mut daemon, dir) = daemon("unknown", "", |_| {});
        let err = daemon
            .handle(&request("nope", json!({})))
            .expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EUsage);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_handler_lock_and_dispatch() {
        let (mut daemon, dir) = daemon("adapter", "", |_| {});
        daemon.stats.record_freeze("com.example.app", 1);
        let shared = Arc::new(Mutex::new(daemon));
        let mut handler = DaemonHandler::new(shared.clone());
        let value = handler.handle(&request("status", json!({}))).expect("狀態");
        assert_eq!(value["stats"]["freeze_count"], json!(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
