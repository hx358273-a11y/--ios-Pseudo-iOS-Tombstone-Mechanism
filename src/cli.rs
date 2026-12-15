//! CLI：薄的命令列客戶端（契約 §10.4～§10.7）。
//!
//! 三個責任，刻意分開以方便測試：
//! 1. **解析**：[`parse`] 把 argv 變成 [`Command`]，所有校驗都在這裡（`E_USAGE`／
//!    `E_CONFIG_RANGE`），不把未校驗的字串帶到後面。
//! 2. **轉換**：[`to_request`] 把 `Command` 變成 IPC 請求；離線指令回 `None`。
//! 3. **呈現**：[`render`]＋[`exit_code`] 把回應印成 JSON 並決定退出碼。
//!
//! 離線指令（不需要 daemon）：`version`、`probe`、`unfreeze-all --force`。
//! 其餘指令在 daemon 未運行時回 `E_DAEMON_DOWN`（退出碼 3）。
//!
//! 本檔不直接碰 socket／檔案：`ipc` 與 `state` 由呼叫端（`main.rs`）注入，
//! 因此 `parse`／`exit_code`／離線報告都能在電腦上完整測試。

use serde_json::{json, Value};

use crate::config::{Settings, SET_CONFIG_KEYS};
use crate::error::{AppError, ErrorCode, Result};
use crate::freezer::binder::Binder;
use crate::freezer::cgroup_v2::{CgroupIo, CgroupV2};
use crate::ipc::Request;
use crate::model::{FrozenEntry, FrozenStateFile, Mode};
use crate::util::valid_package;

/// `list-apps` 的篩選。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppFilter {
    All,
    Frozen,
    Whitelist,
}

impl AppFilter {
    pub fn as_str(self) -> &'static str {
        match self {
            AppFilter::All => "all",
            AppFilter::Frozen => "frozen",
            AppFilter::Whitelist => "whitelist",
        }
    }
}

/// `list-processes` 的篩選。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcFilter {
    All,
    Frozen,
}

impl ProcFilter {
    pub fn as_str(self) -> &'static str {
        match self {
            ProcFilter::All => "all",
            ProcFilter::Frozen => "frozen",
        }
    }
}

/// 解析後的指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Status,
    ListApps { filter: AppFilter },
    ListProcesses { filter: ProcFilter },
    ListProtected,
    ListWhitelist,
    ListCandidates { query: Option<String> },
    ToggleWhitelist { package: String },
    ToggleRootInherit { package: String, enabled: bool },
    SetMode { mode: Mode },
    SetConfig { key: String, value: String },
    GetConfig { key: Option<String> },
    Unfreeze { package: String },
    UnfreezeAll { force: bool },
    EventsTail { lines: usize },
    Probe { deep: bool },
    Version,
    ResetFailures { package: Option<String> },
    ExportLogs { dir: String },
    ResetSafeMode,
}

impl Command {
    /// IPC 指令名（契約 §10.4）。
    pub fn cmd_name(&self) -> &'static str {
        match self {
            Command::Status => "status",
            Command::ListApps { .. } => "list_apps",
            Command::ListProcesses { .. } => "list_processes",
            Command::ListProtected => "list_protected",
            Command::ListWhitelist => "list_whitelist",
            Command::ListCandidates { .. } => "list_candidates",
            Command::ToggleWhitelist { .. } => "toggle_whitelist",
            Command::ToggleRootInherit { .. } => "toggle_root_inherit",
            Command::SetMode { .. } => "set_mode",
            Command::SetConfig { .. } => "set_config",
            Command::GetConfig { .. } => "get_config",
            Command::Unfreeze { .. } => "unfreeze",
            Command::UnfreezeAll { .. } => "unfreeze_all",
            Command::EventsTail { .. } => "events_tail",
            Command::Probe { .. } => "probe",
            Command::Version => "version",
            Command::ResetFailures { .. } => "reset_failures",
            Command::ExportLogs { .. } => "export_logs",
            Command::ResetSafeMode => "reset_safe_mode",
        }
    }

    /// 是否可在 daemon 未運行時執行（契約 §10.6）。
    pub fn is_offline(&self) -> bool {
        matches!(
            self,
            Command::Version | Command::Probe { .. } | Command::UnfreezeAll { force: true }
        )
    }

    /// 是否為寫入類指令（`dry_run` 只對這些有意義）。
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Command::ToggleWhitelist { .. }
                | Command::ToggleRootInherit { .. }
                | Command::SetMode { .. }
                | Command::SetConfig { .. }
                | Command::Unfreeze { .. }
                | Command::UnfreezeAll { .. }
                | Command::ResetFailures { .. }
        )
    }
}

/// CLI 全域選項。
#[derive(Debug, Clone, Default)]
pub struct GlobalFlags {
    pub pretty: bool,
    pub dry_run: bool,
    /// `--verbose`：錯誤訊息多帶 detail（印到 stderr，不影響 stdout JSON）。
    pub verbose: bool,
}

/// 解析結果。
#[derive(Debug, Clone)]
pub struct Parsed {
    pub command: Command,
    pub flags: GlobalFlags,
}

/// 用法說明（錯誤訊息用）。
pub const USAGE: &str = "\
用法：itombstoned <command> [args] [--pretty] [--dry-run]
  status
  list-apps [--filter all|frozen|whitelist]
  list-processes [--filter all|frozen]
  list-protected | list-whitelist
  list-candidates [query]
  toggle-whitelist <package>
  toggle-root-inherit <package> <true|false>
  set-mode <active|monitor_only|paused>
  set-config <key> <value> | get-config [key]
  unfreeze <package> | unfreeze-all [--force]
  events tail [--lines N]
  probe [--deep] | version | reset-failures [package]
  export-logs <dir>            # 匯出事件/統計/凍結清單/設定到指定目錄
  reset-safe-mode              # 清除安全模式（watchdog／boot_guard 標記）
  dry-run <command> …（等同 --dry-run）";

fn usage_error(message: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::EUsage, message).with_detail("usage", json!(USAGE))
}

/// 解析 argv（不含 argv[0]）。
pub fn parse(args: &[String]) -> Result<Parsed> {
    let mut flags = GlobalFlags::default();
    let mut words: Vec<&str> = Vec::new();
    let mut dry_run_prefix = false;

    for arg in args {
        match arg.as_str() {
            "--pretty" => flags.pretty = true,
            "--dry-run" => flags.dry_run = true,
            "--verbose" => flags.verbose = true,
            "--json" => {}
            // `dry-run <cmd>` 寫法（契約 §10.6）。
            "dry-run" if words.is_empty() => {
                dry_run_prefix = true;
                flags.dry_run = true;
            }
            // 各指令自己比對自己接受的旗標；未知旗標會落到「參數數量不符」的錯誤。
            other => words.push(other),
        }
    }
    if dry_run_prefix && words.is_empty() {
        return Err(usage_error("dry-run 需要接一個指令"));
    }

    let Some(head) = words.first().copied() else {
        return Err(usage_error("缺少指令"));
    };
    let rest = &words[1..];

    let command = match head {
        "status" => {
            expect_no_args(rest, "status")?;
            Command::Status
        }
        "list-apps" => Command::ListApps {
            filter: parse_app_filter(rest)?,
        },
        "list-processes" => Command::ListProcesses {
            filter: parse_proc_filter(rest)?,
        },
        "list-protected" => {
            expect_no_args(rest, "list-protected")?;
            Command::ListProtected
        }
        "list-whitelist" => {
            expect_no_args(rest, "list-whitelist")?;
            Command::ListWhitelist
        }
        "reset-safe-mode" => {
            expect_no_args(rest, "reset-safe-mode")?;
            Command::ResetSafeMode
        }
        "export-logs" => {
            let dir = one_arg(rest, "export-logs")?;
            Command::ExportLogs {
                dir: dir.to_string(),
            }
        }
        "list-candidates" => {
            if rest.len() > 1 {
                return Err(usage_error("list-candidates 最多一個查詢字串"));
            }
            Command::ListCandidates {
                query: rest.first().map(|value| (*value).to_string()),
            }
        }
        "toggle-whitelist" => {
            let package = one_arg(rest, "toggle-whitelist")?;
            Command::ToggleWhitelist {
                package: require_package(package)?,
            }
        }
        "toggle-root-inherit" => {
            let package = rest
                .first()
                .copied()
                .ok_or_else(|| usage_error("toggle-root-inherit 需要 <package>"))?;
            let enabled = rest
                .get(1)
                .copied()
                .and_then(crate::util::parse_bool)
                .ok_or_else(|| usage_error("第二個參數必須是 true 或 false"))?;
            if rest.len() > 2 {
                return Err(usage_error("toggle-root-inherit 參數過多"));
            }
            Command::ToggleRootInherit {
                package: require_package(package)?,
                enabled,
            }
        }
        "set-mode" => {
            let raw = one_arg(rest, "set-mode")?;
            let mode = Mode::parse(raw).ok_or_else(|| {
                AppError::new(
                    ErrorCode::EConfigRange,
                    format!("mode 只能是 active|monitor_only|paused，實際為 {raw}"),
                )
                .with_detail("key", json!("mode"))
                .with_detail("allowed", json!("active|monitor_only|paused"))
            })?;
            Command::SetMode { mode }
        }
        "set-config" => {
            let key = rest
                .first()
                .copied()
                .ok_or_else(|| usage_error("set-config 需要 <key> <value>"))?;
            let value = rest
                .get(1)
                .copied()
                .ok_or_else(|| usage_error("set-config 需要 <key> <value>"))?;
            if rest.len() > 2 {
                return Err(usage_error("set-config 參數過多（值含空白請加引號）"));
            }
            if !SET_CONFIG_KEYS.contains(&key) {
                return Err(AppError::new(
                    ErrorCode::EConfigUnknownKey,
                    format!("未知的設定 key：{key}"),
                )
                .with_detail("key", json!(key))
                .with_detail("allowed", json!(SET_CONFIG_KEYS)));
            }
            if value.is_empty() {
                return Err(usage_error("set-config 的值不可為空"));
            }
            Command::SetConfig {
                key: key.to_string(),
                value: value.to_string(),
            }
        }
        "get-config" => {
            if rest.len() > 1 {
                return Err(usage_error("get-config 最多一個參數"));
            }
            let key = rest.first().map(|key| (*key).to_string());
            if let Some(key) = &key {
                if !SET_CONFIG_KEYS.contains(&key.as_str()) {
                    return Err(AppError::new(
                        ErrorCode::EConfigUnknownKey,
                        format!("未知的設定 key：{key}"),
                    ));
                }
            }
            Command::GetConfig { key }
        }
        "unfreeze" => Command::Unfreeze {
            package: require_package(one_arg(rest, "unfreeze")?)?,
        },
        "unfreeze-all" => {
            let force = match rest {
                [] => false,
                ["--force"] => true,
                _ => return Err(usage_error("unfreeze-all 只接受 --force")),
            };
            Command::UnfreezeAll { force }
        }
        "events" => match rest {
            ["tail"] => Command::EventsTail { lines: 50 },
            ["tail", "--lines", n] => Command::EventsTail {
                lines: parse_lines(n)?,
            },
            _ => return Err(usage_error("用法：events tail [--lines N]")),
        },
        "probe" => {
            let deep = match rest {
                [] => false,
                ["--deep"] => true,
                _ => return Err(usage_error("probe 只接受 --deep")),
            };
            Command::Probe { deep }
        }
        "version" => {
            expect_no_args(rest, "version")?;
            Command::Version
        }
        "reset-failures" => {
            if rest.len() > 1 {
                return Err(usage_error("reset-failures 最多一個參數"));
            }
            let package = match rest.first() {
                Some(package) => Some(require_package(package)?),
                None => None,
            };
            Command::ResetFailures { package }
        }
        other => return Err(usage_error(format!("未知的指令：{other}"))),
    };

    Ok(Parsed { command, flags })
}

fn expect_no_args(rest: &[&str], name: &str) -> Result<()> {
    if rest.is_empty() {
        Ok(())
    } else {
        Err(usage_error(format!("{name} 不接受參數")))
    }
}

fn one_arg<'a>(rest: &[&'a str], name: &str) -> Result<&'a str> {
    match rest {
        [arg] => Ok(*arg),
        [] => Err(usage_error(format!("{name} 需要一個參數"))),
        _ => Err(usage_error(format!("{name} 參數過多"))),
    }
}

/// 套件名校驗（`E_USAGE`）。
pub fn require_package(package: &str) -> Result<String> {
    if valid_package(package) {
        Ok(package.to_string())
    } else {
        Err(
            AppError::new(ErrorCode::EUsage, format!("非法套件名：{package}"))
                .with_detail("package", json!(package)),
        )
    }
}

fn parse_app_filter(rest: &[&str]) -> Result<AppFilter> {
    match rest {
        [] => Ok(AppFilter::All),
        ["--filter", value] => match *value {
            "all" => Ok(AppFilter::All),
            "frozen" => Ok(AppFilter::Frozen),
            "whitelist" => Ok(AppFilter::Whitelist),
            other => Err(usage_error(format!(
                "--filter 只能是 all|frozen|whitelist，實際為 {other}"
            ))),
        },
        _ => Err(usage_error(
            "用法：list-apps [--filter all|frozen|whitelist]",
        )),
    }
}

fn parse_proc_filter(rest: &[&str]) -> Result<ProcFilter> {
    match rest {
        [] => Ok(ProcFilter::All),
        ["--filter", value] => match *value {
            "all" => Ok(ProcFilter::All),
            "frozen" => Ok(ProcFilter::Frozen),
            other => Err(usage_error(format!(
                "--filter 只能是 all|frozen，實際為 {other}"
            ))),
        },
        _ => Err(usage_error("用法：list-processes [--filter all|frozen]")),
    }
}

fn parse_lines(raw: &str) -> Result<usize> {
    let value: usize = raw
        .parse()
        .map_err(|_| usage_error(format!("--lines 必須是正整數，實際為 {raw}")))?;
    if !(1..=500).contains(&value) {
        return Err(AppError::new(
            ErrorCode::EConfigRange,
            format!("--lines 必須介於 1~500，實際為 {value}"),
        )
        .with_detail("key", json!("lines"))
        .with_detail("min", json!(1))
        .with_detail("max", json!(500))
        .with_detail("got", json!(value)));
    }
    Ok(value)
}

/// 把指令轉成 IPC 請求；離線指令回 `None`。
pub fn to_request(command: &Command, id: &str, dry_run: bool) -> Option<Request> {
    if command.is_offline() {
        return None;
    }
    let args = match command {
        Command::Status
        | Command::ListProtected
        | Command::ListWhitelist
        | Command::Version
        | Command::Probe { .. } => json!({}),
        Command::ExportLogs { dir } => json!({ "dir": dir }),
        Command::ResetSafeMode => json!({}),
        Command::ListCandidates { query } => match query {
            Some(query) => json!({ "query": query }),
            None => json!({}),
        },
        Command::ListApps { filter } => json!({ "filter": filter.as_str() }),
        Command::ListProcesses { filter } => json!({ "filter": filter.as_str() }),
        Command::ToggleWhitelist { package } => json!({ "package": package }),
        Command::ToggleRootInherit { package, enabled } => {
            json!({ "package": package, "enabled": enabled })
        }
        Command::SetMode { mode } => json!({ "mode": mode.as_str() }),
        Command::SetConfig { key, value } => json!({ "key": key, "value": value }),
        Command::GetConfig { key } => match key {
            Some(key) => json!({ "key": key }),
            None => json!({}),
        },
        Command::Unfreeze { package } => json!({ "package": package }),
        Command::UnfreezeAll { force } => json!({ "force": force }),
        Command::EventsTail { lines } => json!({ "lines": lines }),
        Command::ResetFailures { package } => match package {
            Some(package) => json!({ "package": package }),
            None => json!({}),
        },
    };
    Some(Request {
        schema_version: crate::error::SCHEMA_VERSION,
        id: id.to_string(),
        cmd: command.cmd_name().to_string(),
        args,
        dry_run: dry_run && command.is_mutating(),
    })
}

/// 由回應 JSON 決定退出碼（契約 §10.7）。
pub fn exit_code(response: &Value) -> i32 {
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        return 0;
    }
    response
        .pointer("/error/code")
        .and_then(Value::as_str)
        .and_then(ErrorCode::from_str)
        .map(|code| code.exit_code())
        .unwrap_or(5)
}

/// 印出用的 JSON 字串（`--pretty` 才縮排）。
pub fn render(response: &Value, pretty: bool) -> String {
    if pretty {
        serde_json::to_string_pretty(response).unwrap_or_else(|_| "{}".to_string())
    } else {
        serde_json::to_string(response).unwrap_or_else(|_| "{}".to_string())
    }
}

/// 把「可能被包了兩層」的回應還原成真正的 `data`。
///
/// 背景（實機回報）：`main.rs` 的 `ipc_call` 曾把 daemon 回傳的完整 envelope
/// 當成 `data` 再包一層，前端看到 `{"data":{"data":{...}}}`，於是
/// `status.daemon` 是 `undefined`，WebUI 直接拋 `Cannot read properties of
/// undefined (reading 'mode')`。
///
/// 這裡做的是**容錯**：不論回傳的是 envelope 還是裸資料，都回傳內層 `data`；
/// 而 `ok:false` 會轉成 `AppError`（讓 CLI 的 exit code 正確，而不是永遠 0）。
pub fn unwrap_envelope(value: Value) -> std::result::Result<Value, AppError> {
    let flag = value.get("ok").and_then(Value::as_bool);
    match flag {
        Some(false) => {
            let error = value.get("error").cloned().unwrap_or_else(|| json!({}));
            let code = error
                .get("code")
                .and_then(Value::as_str)
                .and_then(ErrorCode::from_str)
                .unwrap_or(ErrorCode::EInternal);
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("daemon 回報錯誤")
                .to_string();
            let mut err = AppError::new(code, message);
            if let Some(detail) = error.get("detail") {
                err = err.with_detail("detail", detail.clone());
            }
            Err(err)
        }
        Some(true) => Ok(value.get("data").cloned().unwrap_or(Value::Null)),
        None => Ok(value),
    }
}

/// 離線 `version` 回應（對齊契約 §10.5.10）。
pub fn offline_version() -> Value {
    json!({
        "name": "iTombstone Pro",
        "version": env!("CARGO_PKG_VERSION"),
        "version_code": version_code(),
        "build_target": build_target(),
        "git_sha": option_env!("GIT_SHA"),
        "daemon_schema_version": crate::error::SCHEMA_VERSION,
        "rules_version": 3,
    })
}

fn version_code() -> u32 {
    let mut parts = env!("CARGO_PKG_VERSION").split('.');
    let major: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let patch: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    major
        .saturating_mul(10_000)
        .saturating_add(minor.saturating_mul(100))
        .saturating_add(patch)
}

fn build_target() -> &'static str {
    if cfg!(target_env = "musl") {
        "aarch64-unknown-linux-musl"
    } else if cfg!(target_os = "android") {
        "aarch64-linux-android"
    } else {
        "host"
    }
}

/// 離線 `unfreeze-all --force` 的報告（契約 §10.5.7）。
///
/// 不依賴 daemon：直接依 `frozen.state` 解凍，逐項容錯、最後輸出完整報告。
/// `binder` 可為 `None`（沒有 /dev/binder 時只做 cgroup thaw，這也正是
/// `uninstall.sh` 的後備路徑）。
pub fn offline_unfreeze_all(
    frozen: &FrozenStateFile,
    cgroup: &CgroupV2,
    binder: Option<&Binder>,
    elapsed_ms: u64,
) -> Value {
    let mut succeeded: Vec<i32> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut requested_pids = 0usize;

    for entry in &frozen.entries {
        for proc in &entry.procs {
            requested_pids += 1;
            // 1. binder unfreeze（best effort）。
            let mut binder_error: Option<AppError> = None;
            if let Some(binder) = binder {
                if proc.binder_frozen {
                    if let Err(err) = binder.freeze(proc.pid, false, 0) {
                        if err.code != ErrorCode::EBinderNoProc {
                            binder_error = Some(err);
                        }
                    }
                }
            }
            // 2. cgroup thaw（真正的解凍）。
            match cgroup.set_frozen(entry.uid, proc.pid, false) {
                Ok(()) => {
                    // 3. 驗證（短等待，避免拖太久）。
                    if cgroup
                        .wait_frozen(entry.uid, proc.pid, false, 300)
                        .unwrap_or(false)
                        || cgroup
                            .is_frozen(entry.uid, proc.pid)
                            .ok()
                            .flatten()
                            .is_none()
                    {
                        succeeded.push(proc.pid);
                    } else {
                        failed.push(json!({
                            "package": entry.package,
                            "pid": proc.pid,
                            "code": ErrorCode::ECgroupVerifyTimeout.as_str(),
                            "message": "解凍後仍是 frozen",
                        }));
                    }
                }
                Err(err) if err.code == ErrorCode::ECgroupNotFound => {
                    skipped.push(json!({
                        "package": entry.package,
                        "pid": proc.pid,
                        "reason": "pid_dir_gone",
                    }));
                }
                Err(err) => {
                    failed.push(json!({
                        "package": entry.package,
                        "pid": proc.pid,
                        "code": err.code_str(),
                        "message": err.message,
                    }));
                }
            }
            if let Some(err) = binder_error {
                // binder 失敗不影響 cgroup 解凍結果，但要讓使用者看到。
                failed.push(json!({
                    "package": entry.package,
                    "pid": proc.pid,
                    "code": err.code_str(),
                    "message": format!("binder unfreeze 失敗：{}", err.message),
                }));
            }
        }
    }

    json!({
        "requested_apps": frozen.entries.len(),
        "requested_pids": requested_pids,
        "succeeded_pids": succeeded,
        "failed": failed,
        "skipped": skipped,
        "elapsed_ms": elapsed_ms,
        "force": true,
        "mode_after": Mode::Paused.as_str(),
    })
}

/// 離線 `probe`：收集事實並產生報告。
pub fn offline_probe(
    shell: &dyn crate::util::shell::Shell,
    root: &crate::rootmgr::RootState,
    deep: bool,
) -> Value {
    let facts = crate::probe::collect(shell, root);
    let selftest = if deep {
        let device = facts
            .binder_opened
            .clone()
            .unwrap_or_else(|| "/dev/binder".to_string());
        crate::probe::deep_self_test(&device)
    } else {
        crate::probe::SelfTest::not_performed()
    };
    let report = crate::probe::build_report(&facts, &selftest, crate::util::now_ms());
    serde_json::to_value(&report).unwrap_or_else(|_| json!({}))
}

/// 建立真實現（`main.rs` 用；測試會改注入假物件）。
pub struct RealUnfreezer {
    pub cgroup: CgroupV2,
    pub binder: Option<Binder>,
}

impl RealUnfreezer {
    /// 預設：cgroup v2 + 嘗試開 binder（失敗就只做 cgroup）。
    pub fn android() -> Self {
        RealUnfreezer {
            cgroup: CgroupV2::android(),
            binder: Binder::default_open(),
        }
    }

    /// 測試／替代 I/O。
    pub fn new(cgroup: CgroupV2, binder: Option<Binder>) -> Self {
        RealUnfreezer { cgroup, binder }
    }

    /// 執行離線解凍。
    pub fn run(&self, frozen: &FrozenStateFile, elapsed_ms: u64) -> Value {
        offline_unfreeze_all(frozen, &self.cgroup, self.binder.as_ref(), elapsed_ms)
    }
}

impl Binder {
    /// 嘗試開預設裝置；失敗回 `None`（離線解凍不需要 binder 也能 thaw）。
    pub fn default_open() -> Option<Binder> {
        Binder::open_default().ok()
    }
}

/// 讀取 `settings.json` 失敗時的預設值（CLI 顯示用）。
pub fn settings_or_default(path: &std::path::Path) -> Settings {
    Settings::load(path).unwrap_or_default()
}

/// 從 `FrozenEntry` 取 pid 清單（測試友善）。
pub fn entry_pids(entry: &FrozenEntry) -> Vec<i32> {
    entry.procs.iter().map(|proc| proc.pid).collect()
}

/// `CgroupIo` 的型別別名（避免呼叫端到處 import）。
pub type BoxedCgroupIo = Box<dyn CgroupIo>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freezer::binder::{FakeBinder, FREEZE_PRIMARY, INFO_PRIMARY};
    use crate::freezer::cgroup_v2::FakeCgroupIo;
    use crate::model::{EngineKind, FrozenProc};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    fn parse_ok(list: &[&str]) -> Parsed {
        parse(&args(list)).expect("解析成功")
    }

    #[test]
    fn parses_every_command() {
        assert_eq!(parse_ok(&["status"]).command, Command::Status);
        assert_eq!(
            parse_ok(&["list-apps"]).command,
            Command::ListApps {
                filter: AppFilter::All
            }
        );
        assert_eq!(
            parse_ok(&["list-apps", "--filter", "frozen"]).command,
            Command::ListApps {
                filter: AppFilter::Frozen
            }
        );
        assert_eq!(
            parse_ok(&["list-processes", "--filter", "frozen"]).command,
            Command::ListProcesses {
                filter: ProcFilter::Frozen
            }
        );
        assert_eq!(
            parse_ok(&["list-protected"]).command,
            Command::ListProtected
        );
        assert_eq!(
            parse_ok(&["list-whitelist"]).command,
            Command::ListWhitelist
        );
        assert_eq!(
            parse_ok(&["toggle-whitelist", "com.example.app"]).command,
            Command::ToggleWhitelist {
                package: "com.example.app".into()
            }
        );
        assert_eq!(
            parse_ok(&["toggle-root-inherit", "com.example.app", "false"]).command,
            Command::ToggleRootInherit {
                package: "com.example.app".into(),
                enabled: false
            }
        );
        assert_eq!(
            parse_ok(&["set-mode", "active"]).command,
            Command::SetMode { mode: Mode::Active }
        );
        assert_eq!(
            parse_ok(&["set-config", "grace_seconds", "20"]).command,
            Command::SetConfig {
                key: "grace_seconds".into(),
                value: "20".into()
            }
        );
        assert_eq!(
            parse_ok(&["get-config"]).command,
            Command::GetConfig { key: None }
        );
        assert_eq!(
            parse_ok(&["get-config", "mode"]).command,
            Command::GetConfig {
                key: Some("mode".into())
            }
        );
        assert_eq!(
            parse_ok(&["unfreeze", "com.example.app"]).command,
            Command::Unfreeze {
                package: "com.example.app".into()
            }
        );
        assert_eq!(
            parse_ok(&["unfreeze-all"]).command,
            Command::UnfreezeAll { force: false }
        );
        assert_eq!(
            parse_ok(&["unfreeze-all", "--force"]).command,
            Command::UnfreezeAll { force: true }
        );
        assert_eq!(
            parse_ok(&["events", "tail"]).command,
            Command::EventsTail { lines: 50 }
        );
        assert_eq!(
            parse_ok(&["events", "tail", "--lines", "10"]).command,
            Command::EventsTail { lines: 10 }
        );
        assert_eq!(parse_ok(&["probe"]).command, Command::Probe { deep: false });
        assert_eq!(
            parse_ok(&["probe", "--deep"]).command,
            Command::Probe { deep: true }
        );
        assert_eq!(parse_ok(&["version"]).command, Command::Version);
        assert_eq!(
            parse_ok(&["reset-failures"]).command,
            Command::ResetFailures { package: None }
        );
        assert_eq!(
            parse_ok(&["reset-failures", "com.example.app"]).command,
            Command::ResetFailures {
                package: Some("com.example.app".into())
            }
        );
    }

    #[test]
    fn global_flags() {
        let parsed = parse_ok(&["status", "--pretty", "--dry-run", "--verbose"]);
        assert!(parsed.flags.pretty);
        assert!(parsed.flags.dry_run);
        assert!(parsed.flags.verbose);
        // `--json` 不影響任何東西。
        assert_eq!(parse_ok(&["status", "--json"]).command, Command::Status);
        // `dry-run <cmd>` 前綴。
        let parsed = parse_ok(&["dry-run", "set-mode", "active"]);
        assert!(parsed.flags.dry_run);
        assert_eq!(parsed.command, Command::SetMode { mode: Mode::Active });
    }

    #[test]
    fn rejects_bad_input() {
        let cases: Vec<Vec<&str>> = vec![
            vec![],
            vec!["nope"],
            vec!["status", "extra"],
            vec!["list-apps", "--filter", "weird"],
            vec!["toggle-whitelist"],
            vec!["toggle-whitelist", "bad name"],
            vec!["toggle-root-inherit", "com.example.app"],
            vec!["toggle-root-inherit", "com.example.app", "maybe"],
            vec!["set-mode", "sleep"],
            vec!["set-config", "wat", "1"],
            vec!["set-config", "grace_seconds"],
            vec!["events", "tail", "--lines", "0"],
            vec!["events", "tail", "--lines", "501"],
            vec!["events", "tail", "--lines", "abc"],
            vec!["probe", "--shallow"],
            vec!["unfreeze-all", "--all"],
            vec!["--bogus"],
            vec!["status", "--bogus"],
        ];
        for case in cases {
            let err = parse(&args(&case)).expect_err(&format!("應拒絕：{case:?}"));
            assert!(
                matches!(
                    err.code,
                    ErrorCode::EUsage | ErrorCode::EConfigRange | ErrorCode::EConfigUnknownKey
                ),
                "{case:?} → {:?}",
                err.code
            );
        }
    }

    #[test]
    fn offline_classification() {
        assert!(Command::Version.is_offline());
        assert!(Command::Probe { deep: false }.is_offline());
        assert!(Command::UnfreezeAll { force: true }.is_offline());
        assert!(!Command::UnfreezeAll { force: false }.is_offline());
        assert!(!Command::Status.is_offline());
    }

    #[test]
    fn mutating_classification() {
        assert!(Command::SetMode { mode: Mode::Active }.is_mutating());
        assert!(Command::ToggleWhitelist {
            package: "a.b".into()
        }
        .is_mutating());
        assert!(!Command::Status.is_mutating());
        assert!(!Command::ListApps {
            filter: AppFilter::All
        }
        .is_mutating());
        // dry_run 只對寫入類指令生效。
        let request = to_request(&Command::Status, "r-1", true).expect("請求");
        assert!(!request.dry_run);
        let request =
            to_request(&Command::SetMode { mode: Mode::Active }, "r-2", true).expect("請求");
        assert!(request.dry_run);
        assert_eq!(request.cmd, "set_mode");
        assert_eq!(request.args["mode"], json!("active"));
    }

    #[test]
    fn list_candidates_builds_request() {
        let parsed = parse_ok(&["list-candidates", "jp"]);
        assert_eq!(
            parsed.command,
            Command::ListCandidates {
                query: Some("jp".to_string())
            }
        );
        let request = to_request(&parsed.command, "t", false).expect("請求");
        assert_eq!(request.cmd, "list_candidates");
        assert_eq!(request.args["query"], json!("jp"));
        // 沒給查詢字串 → 空 args
        let parsed = parse_ok(&["list-candidates"]);
        let request = to_request(&parsed.command, "t", false).expect("請求");
        assert_eq!(request.args, json!({}));
    }

    #[test]
    fn export_logs_builds_request() {
        let parsed = parse_ok(&["export-logs", "/sdcard/Download"]);
        assert_eq!(
            parsed.command,
            Command::ExportLogs {
                dir: "/sdcard/Download".to_string()
            }
        );
        let request = to_request(&parsed.command, "t", false).expect("請求");
        assert_eq!(request.cmd, "export_logs");
        assert_eq!(request.args["dir"], json!("/sdcard/Download"));
    }

    #[test]
    fn offline_commands_have_no_request() {
        assert!(to_request(&Command::Version, "r", false).is_none());
        assert!(to_request(&Command::Probe { deep: false }, "r", false).is_none());
        assert!(to_request(&Command::UnfreezeAll { force: true }, "r", false).is_none());
        assert!(to_request(&Command::UnfreezeAll { force: false }, "r", false).is_some());
    }

    #[test]
    fn request_args_match_contract() {
        let request = to_request(&Command::EventsTail { lines: 10 }, "r-3", false).expect("請求");
        assert_eq!(request.cmd, "events_tail");
        assert_eq!(request.args["lines"], json!(10));

        let request = to_request(
            &Command::ToggleRootInherit {
                package: "com.example.app".into(),
                enabled: false,
            },
            "r-4",
            false,
        )
        .expect("請求");
        assert_eq!(request.args["enabled"], json!(false));
    }

    #[test]
    fn exit_codes_follow_contract() {
        assert_eq!(exit_code(&json!({"ok": true})), 0);
        assert_eq!(
            exit_code(&json!({"ok": false, "error": {"code": "E_USAGE"}})),
            2
        );
        assert_eq!(
            exit_code(&json!({"ok": false, "error": {"code": "E_DAEMON_DOWN"}})),
            3
        );
        assert_eq!(
            exit_code(&json!({"ok": false, "error": {"code": "E_PLATFORM_UNSUPPORTED"}})),
            4
        );
        assert_eq!(
            exit_code(&json!({"ok": false, "error": {"code": "E_INTERNAL"}})),
            1
        );
        assert_eq!(
            exit_code(&json!({"ok": false, "error": {"code": "E_BUSY"}})),
            5
        );
        // 未知／缺欄位 → 5（不猜）。
        assert_eq!(exit_code(&json!({"ok": false})), 5);
        assert_eq!(
            exit_code(&json!({"ok": false, "error": {"code": "E_WAT"}})),
            5
        );
    }

    #[test]
    fn render_respects_pretty() {
        let value = json!({"a": 1, "b": [1, 2]});
        assert!(!render(&value, false).contains('\n'));
        assert!(render(&value, true).contains('\n'));
        // 兩種都必須是合法 JSON。
        assert!(serde_json::from_str::<Value>(&render(&value, true)).is_ok());
    }

    #[test]
    fn unwrap_envelope_handles_nesting_and_errors() {
        let good = json!({"ok": true, "schema_version": 2, "data": {"a": 1}});
        assert_eq!(unwrap_envelope(good).expect("ok"), json!({"a": 1}));

        let nested = json!({
            "ok": true,
            "data": {"ok": true, "data": {"daemon": {"mode": "monitor_only"}}}
        });
        let inner = unwrap_envelope(nested).expect("nested");
        assert_eq!(inner["data"]["daemon"]["mode"], json!("monitor_only"));

        let plain = json!({"daemon": {"mode": "paused"}});
        assert_eq!(unwrap_envelope(plain.clone()).expect("plain"), plain);

        let bad = json!({
            "ok": false,
            "error": {"code": "E_NOT_FROZEN", "message": "不在凍結清單", "detail": {"package": "x"}}
        });
        let err = unwrap_envelope(bad).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ENotFrozen);
        assert_eq!(err.message, "不在凍結清單");
    }

    #[test]
    fn version_payload_shape() {
        let value = offline_version();
        for key in [
            "name",
            "version",
            "version_code",
            "build_target",
            "daemon_schema_version",
            "rules_version",
        ] {
            assert!(value.get(key).is_some(), "缺少 {key}");
        }
        assert_eq!(value["version"], json!(env!("CARGO_PKG_VERSION")));
        assert_eq!(value["version_code"], json!(20_006u32));
        assert_eq!(value["daemon_schema_version"], json!(2));
    }

    #[test]
    fn offline_unfreeze_all_reports_each_step() {
        let fake = FakeCgroupIo::new()
            .with_pid_dir(10234, 12001)
            .with_pid_dir(10234, 12002);
        let cgroup = CgroupV2::new("/sys/fs/cgroup", Box::new(fake));
        // 先讓它們處於凍結狀態。
        cgroup.set_frozen(10234, 12001, true).expect("freeze");
        cgroup.set_frozen(10234, 12002, true).expect("freeze");

        let frozen = FrozenStateFile {
            schema_version: 2,
            boot_id: "boot".into(),
            written_ts_ms: 0,
            daemon_pid: 1,
            entries: vec![FrozenEntry {
                package: "com.example.app".into(),
                uid: 10234,
                engine: EngineKind::CgroupV2Binder,
                frozen_ts_ms: 0,
                fingerprint: String::new(),
                procs: vec![
                    FrozenProc {
                        pid: 12001,
                        starttime_ticks: 1,
                        binder_frozen: true,
                        cgroup_frozen: true,
                        sigstop: false,
                    },
                    FrozenProc {
                        pid: 12002,
                        starttime_ticks: 2,
                        binder_frozen: true,
                        cgroup_frozen: true,
                        sigstop: false,
                    },
                ],
                rss_kb: 0,
                cpu_ms_before: 0,
            }],
        };

        let fake_binder = FakeBinder::new();
        let binder = Binder::new(
            Box::new(fake_binder.clone()),
            FREEZE_PRIMARY,
            INFO_PRIMARY,
            "/dev/binder",
        );
        let report = offline_unfreeze_all(&frozen, &cgroup, Some(&binder), 12);
        assert_eq!(report["requested_apps"], json!(1));
        assert_eq!(report["requested_pids"], json!(2));
        assert_eq!(report["succeeded_pids"], json!([12001, 12002]));
        assert_eq!(report["failed"], json!([]));
        assert_eq!(report["force"], json!(true));
        assert_eq!(report["elapsed_ms"], json!(12));
        // 全部確實被 thaw。
        assert_eq!(cgroup.is_frozen(10234, 12001).expect("read"), Some(false));
        // binder unfreeze 也送出了。
        assert_eq!(fake_binder.pids_with_enable(false).len(), 2);
    }

    #[test]
    fn offline_unfreeze_skips_vanished_processes() {
        let cgroup = CgroupV2::new("/sys/fs/cgroup", Box::new(FakeCgroupIo::new()));
        let frozen = FrozenStateFile {
            schema_version: 2,
            boot_id: "boot".into(),
            written_ts_ms: 0,
            daemon_pid: 1,
            entries: vec![FrozenEntry {
                package: "com.example.app".into(),
                uid: 10234,
                engine: EngineKind::CgroupV2Binder,
                frozen_ts_ms: 0,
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
            }],
        };
        let report = offline_unfreeze_all(&frozen, &cgroup, None, 0);
        assert_eq!(report["requested_pids"], json!(1));
        assert_eq!(report["succeeded_pids"], json!([]));
        assert_eq!(report["skipped"][0]["reason"], json!("pid_dir_gone"));
        assert!(report["failed"]
            .as_array()
            .map(Vec::is_empty)
            .unwrap_or(false));
    }
}
