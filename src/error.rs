//! 錯誤碼與錯誤型別（契約：CONTRACT.md 第 11 章）。
//!
//! 設計要點：
//! 1. 錯誤碼是唯一真相。JSON 的 `error.code`、CLI 退出碼、UI 文案都由
//!    [`ErrorCode`] 推導，避免 daemon / CLI / 前端各寫一份對照表而漂移。
//! 2. [`AppError`] 一律帶繁體中文 `message`（可直接顯示給使用者）與可選的
//!    `detail`（除錯用：errno / path / pid / stage）。前端只用 textContent
//!    注入，不解析 HTML。
//! 3. `NotFound`（ENOENT / ESRCH）在凍結流程中是**正常情況**：`/proc/<pid>`、
//!    `uid_X/pid_Y` 隨時會消失。因此呼叫端必須把 [`ErrorCode::ENotFound`]
//!    視為「可忽略事件」，不得當成失敗累計退避。

use serde_json::{json, Value};
use std::fmt;
use std::io;
use std::path::Path;

/// 本版 JSON 契約版本；所有回應外殼與設定檔都必須帶此值。
pub const SCHEMA_VERSION: u32 = 2;

/// 全部錯誤碼。`as_str()` 產生的字串即契約中的 `error.code`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// CLI 參數數量或格式錯誤。
    EUsage,
    /// 請求的 `schema_version` 不是 2。
    ESchemaMismatch,
    /// 請求或設定檔 JSON 解析失敗。
    EJsonParse,
    /// IPC 幀長度非法／超過上限／非 UTF-8。
    EIpcProtocol,
    /// `SO_PEERCRED` 的 uid 不符。
    EIpcAuth,
    /// 客戶端等待回應逾時。
    EIpcTimeout,
    /// 需要 daemon 但 socket 不存在或拒絕連線。
    EDaemonDown,
    /// 單例鎖已被持有。
    EDaemonAlreadyRunning,
    /// 非 aarch64／API < 31／缺 cgroup 等平台限制。
    EPlatformUnsupported,
    /// 引擎不可用（binder freeze 或 cgroup freezer 缺失）。
    EEngineUnavailable,
    /// 開啟 `/dev/binder` 失敗。
    EBinderOpen,
    /// `BINDER_FREEZE` 回非預期 errno。
    EBinderIoctl,
    /// `BINDER_FREEZE` 回 `EAGAIN`（有未完成同步交易）。
    EBinderPendingTxn,
    /// `BINDER_GET_FROZEN_INFO` 回 `EINVAL`（該 pid 無 binder proc）。
    EBinderNoProc,
    /// 找不到 `uid_X/pid_Y/cgroup.freeze`。
    ECgroupNotFound,
    /// 寫入 `cgroup.freeze` 失敗（含 EACCES / EROFS）。
    ECgroupWrite,
    /// 在 `verify_timeout_ms` 內未觀察到 `frozen` 值變化。
    ECgroupVerifyTimeout,
    /// 目標進程在流程中消失。
    EProcGone,
    /// 凍結中進程集合指紋改變。
    EProcsetChanged,
    /// `frozen.state` 原子寫入失敗。
    EStateWrite,
    /// `frozen.state` 無法解析且無法安全略過。
    EStateCorrupt,
    /// 套件／uid／pid 不存在（流程中通常可忽略）。
    ENotFound,
    /// 對未凍結的 App 執行 `unfreeze`。
    ENotFrozen,
    /// 對受保護 App 要求凍結。
    EProtected,
    /// 模式切換被拒。
    EModeRejected,
    /// 匯出日誌失敗（建立目錄或寫檔）。
    EExportFailed,
    /// 匯出目錄不合法（相對路徑、含 `..`、或不在允許位置）。
    EExportDirInvalid,
    /// 未完成 SIGSTOP 風險確認。
    ESigstopNeedAck,
    /// 設定檔結構或 `schema_version` 錯誤。
    EConfigInvalid,
    /// `set-config` 的 key 不在允許清單。
    EConfigUnknownKey,
    /// 值超出合法範圍或型別錯誤。
    EConfigRange,
    /// 設定檔讀寫失敗。
    EConfigIo,
    /// root 授權清單不可解析（fail-closed）。
    ERootListUnavailable,
    /// 套件索引重建中或不可用。
    EPkgCacheStale,
    /// L5 快照過期且決策需要它。
    EL5Unavailable,
    /// 安全模式下拒絕變更性操作。
    ESafeMode,
    /// 同一 App 的狀態轉換進行中。
    EBusy,
    /// 一般逾時（外部指令）。
    ETimeout,
    /// 一般 I/O 失敗（開啟／讀寫／stat）。
    EIo,
    /// 檔案超過讀取上限。
    EFileTooLarge,
    /// 未預期錯誤（含 `catch_unwind` 捕捉到的 panic）。
    EInternal,
}

impl ErrorCode {
    /// 契約 §11 的 `error.code` 字串。
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::EUsage => "E_USAGE",
            ErrorCode::ESchemaMismatch => "E_SCHEMA_MISMATCH",
            ErrorCode::EJsonParse => "E_JSON_PARSE",
            ErrorCode::EIpcProtocol => "E_IPC_PROTOCOL",
            ErrorCode::EIpcAuth => "E_IPC_AUTH",
            ErrorCode::EIpcTimeout => "E_IPC_TIMEOUT",
            ErrorCode::EDaemonDown => "E_DAEMON_DOWN",
            ErrorCode::EDaemonAlreadyRunning => "E_DAEMON_ALREADY_RUNNING",
            ErrorCode::EPlatformUnsupported => "E_PLATFORM_UNSUPPORTED",
            ErrorCode::EEngineUnavailable => "E_ENGINE_UNAVAILABLE",
            ErrorCode::EBinderOpen => "E_BINDER_OPEN",
            ErrorCode::EBinderIoctl => "E_BINDER_IOCTL",
            ErrorCode::EBinderPendingTxn => "E_BINDER_PENDING_TXN",
            ErrorCode::EBinderNoProc => "E_BINDER_NO_PROC",
            ErrorCode::ECgroupNotFound => "E_CGROUP_NOT_FOUND",
            ErrorCode::ECgroupWrite => "E_CGROUP_WRITE",
            ErrorCode::ECgroupVerifyTimeout => "E_CGROUP_VERIFY_TIMEOUT",
            ErrorCode::EProcGone => "E_PROC_GONE",
            ErrorCode::EProcsetChanged => "E_PROCSET_CHANGED",
            ErrorCode::EStateWrite => "E_STATE_WRITE",
            ErrorCode::EStateCorrupt => "E_STATE_CORRUPT",
            ErrorCode::ENotFound => "E_NOT_FOUND",
            ErrorCode::ENotFrozen => "E_NOT_FROZEN",
            ErrorCode::EProtected => "E_PROTECTED",
            ErrorCode::EModeRejected => "E_MODE_REJECTED",
            ErrorCode::EExportFailed => "E_EXPORT_FAILED",
            ErrorCode::EExportDirInvalid => "E_EXPORT_DIR_INVALID",
            ErrorCode::ESigstopNeedAck => "E_SIGSTOP_NEED_ACK",
            ErrorCode::EConfigInvalid => "E_CONFIG_INVALID",
            ErrorCode::EConfigUnknownKey => "E_CONFIG_UNKNOWN_KEY",
            ErrorCode::EConfigRange => "E_CONFIG_RANGE",
            ErrorCode::EConfigIo => "E_CONFIG_IO",
            ErrorCode::ERootListUnavailable => "E_ROOT_LIST_UNAVAILABLE",
            ErrorCode::EPkgCacheStale => "E_PKG_CACHE_STALE",
            ErrorCode::EL5Unavailable => "E_L5_UNAVAILABLE",
            ErrorCode::ESafeMode => "E_SAFE_MODE",
            ErrorCode::EBusy => "E_BUSY",
            ErrorCode::ETimeout => "E_TIMEOUT",
            ErrorCode::EIo => "E_IO",
            ErrorCode::EFileTooLarge => "E_FILE_TOO_LARGE",
            ErrorCode::EInternal => "E_INTERNAL",
        }
    }

    /// CLI 退出碼（契約 §10.7）：0 成功、1 內部錯誤、2 參數、3 daemon 未運行、
    /// 4 平台不支援、5 操作失敗。
    pub const fn exit_code(self) -> i32 {
        match self {
            ErrorCode::EInternal => 1,
            ErrorCode::EUsage
            | ErrorCode::ESchemaMismatch
            | ErrorCode::EJsonParse
            | ErrorCode::EConfigInvalid
            | ErrorCode::EConfigUnknownKey
            | ErrorCode::EConfigRange
            | ErrorCode::EExportDirInvalid => 2,
            ErrorCode::EExportFailed => 5,
            ErrorCode::EDaemonDown => 3,
            ErrorCode::EPlatformUnsupported | ErrorCode::EEngineUnavailable => 4,
            _ => 5,
        }
    }

    /// 由契約字串反查錯誤碼（供前端／測試／跨進程比對）。
    pub fn from_str(s: &str) -> Option<ErrorCode> {
        ErrorCode::ALL.iter().copied().find(|c| c.as_str() == s)
    }

    /// 所有錯誤碼，順序與契約 §11 表格一致。
    pub const ALL: &'static [ErrorCode] = &[
        ErrorCode::EUsage,
        ErrorCode::ESchemaMismatch,
        ErrorCode::EJsonParse,
        ErrorCode::EIpcProtocol,
        ErrorCode::EIpcAuth,
        ErrorCode::EIpcTimeout,
        ErrorCode::EDaemonDown,
        ErrorCode::EDaemonAlreadyRunning,
        ErrorCode::EPlatformUnsupported,
        ErrorCode::EEngineUnavailable,
        ErrorCode::EBinderOpen,
        ErrorCode::EBinderIoctl,
        ErrorCode::EBinderPendingTxn,
        ErrorCode::EBinderNoProc,
        ErrorCode::ECgroupNotFound,
        ErrorCode::ECgroupWrite,
        ErrorCode::ECgroupVerifyTimeout,
        ErrorCode::EProcGone,
        ErrorCode::EProcsetChanged,
        ErrorCode::EStateWrite,
        ErrorCode::EStateCorrupt,
        ErrorCode::ENotFound,
        ErrorCode::ENotFrozen,
        ErrorCode::EProtected,
        ErrorCode::EModeRejected,
        ErrorCode::EExportFailed,
        ErrorCode::EExportDirInvalid,
        ErrorCode::ESigstopNeedAck,
        ErrorCode::EConfigInvalid,
        ErrorCode::EConfigUnknownKey,
        ErrorCode::EConfigRange,
        ErrorCode::EConfigIo,
        ErrorCode::ERootListUnavailable,
        ErrorCode::EPkgCacheStale,
        ErrorCode::EL5Unavailable,
        ErrorCode::ESafeMode,
        ErrorCode::EBusy,
        ErrorCode::ETimeout,
        ErrorCode::EIo,
        ErrorCode::EFileTooLarge,
        ErrorCode::EInternal,
    ];
}

/// 統一的錯誤型別。所有對外函式都回傳 `Result<T, AppError>`。
#[derive(Debug, Clone)]
pub struct AppError {
    pub code: ErrorCode,
    pub message: String,
    pub detail: Value,
}

impl AppError {
    /// 建立錯誤；`detail` 初始為空物件（契約要求 `detail` 一定是物件）。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        AppError {
            code,
            message: message.into(),
            detail: Value::Object(serde_json::Map::new()),
        }
    }

    /// 附加一個除錯欄位；同名鍵會被覆蓋。
    pub fn with_detail(mut self, key: &str, value: Value) -> Self {
        if let Value::Object(map) = &mut self.detail {
            let _ = map.insert(key.to_string(), value);
        }
        self
    }

    /// 附上 errno（整數）。
    pub fn with_errno(self, errno: i32) -> Self {
        self.with_detail("errno", json!(errno))
    }

    /// 由 errno 建立，`detail` 帶 `errno` 與 `stage`。
    pub fn from_errno(code: ErrorCode, errno: i32, stage: &str) -> Self {
        AppError::new(code, format!("{stage} 失敗（errno {errno}）"))
            .with_detail("errno", json!(errno))
            .with_detail("stage", json!(stage))
    }

    /// 由 [`io::Error`] 建立，`detail` 帶 `path`／`errno`／`stage`。
    pub fn io(code: ErrorCode, stage: &str, path: &Path, err: &io::Error) -> Self {
        let errno = err.raw_os_error().unwrap_or(-1);
        AppError::new(code, format!("{stage} {} 失敗：{err}", path.display()))
            .with_detail("path", json!(path.to_string_lossy()))
            .with_detail("errno", json!(errno))
            .with_detail("stage", json!(stage))
    }

    /// 取 errno（若有的話）。
    pub fn errno(&self) -> Option<i32> {
        self.detail
            .get("errno")
            .and_then(Value::as_i64)
            .map(|v| v as i32)
    }

    /// 契約的 CLI 退出碼。
    pub fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    /// 契約的 `error.code` 字串。
    pub fn code_str(&self) -> &'static str {
        self.code.as_str()
    }

    /// `{"code","message","detail"}`，供回應外殼使用。
    pub fn to_error_json(&self) -> Value {
        json!({
            "code": self.code_str(),
            "message": self.message,
            "detail": self.detail,
        })
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for AppError {}

/// 只有 ENOENT 系列會走這條；其餘一律視為 E_IO。
impl From<io::Error> for AppError {
    fn from(err: io::Error) -> Self {
        let code = match err.kind() {
            io::ErrorKind::NotFound => ErrorCode::ENotFound,
            _ => ErrorCode::EIo,
        };
        let errno = err.raw_os_error().unwrap_or(-1);
        AppError::new(code, err.to_string()).with_detail("errno", json!(errno))
    }
}

/// 專案統一的 Result。
pub type Result<T> = std::result::Result<T, AppError>;

/// 成功外殼：`{"ok":true,"schema_version":2,"ts_ms":…,"id":…,"data":{…}}`。
pub fn ok_envelope(id: &str, ts_ms: u64, data: Value) -> Value {
    json!({
        "ok": true,
        "schema_version": SCHEMA_VERSION,
        "ts_ms": ts_ms,
        "id": id,
        "data": data,
    })
}

/// 失敗外殼：`{"ok":false,…,"error":{"code","message","detail"}}`。
pub fn err_envelope(id: &str, ts_ms: u64, err: &AppError) -> Value {
    json!({
        "ok": false,
        "schema_version": SCHEMA_VERSION,
        "ts_ms": ts_ms,
        "id": id,
        "error": err.to_error_json(),
    })
}

/// 把 `Result` 直接轉成回應外殼（daemon 的每一條指令都用這一個出口）。
pub fn envelope_from_result(id: &str, ts_ms: u64, result: Result<Value>) -> Value {
    match result {
        Ok(data) => ok_envelope(id, ts_ms, data),
        Err(err) => err_envelope(id, ts_ms, &err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_strings_are_unique_and_reversible() {
        let mut seen = std::collections::HashSet::new();
        for code in ErrorCode::ALL {
            let s = code.as_str();
            assert!(s.starts_with("E_"), "錯誤碼必須以 E_ 開頭：{s}");
            // 允許數字：契約中的 E_L5_UNAVAILABLE 就含 `5`。
            assert!(
                s.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "非大寫蛇形：{s}"
            );
            assert!(seen.insert(s), "重複的錯誤碼字串：{s}");
            assert_eq!(ErrorCode::from_str(s), Some(*code), "無法反查：{s}");
        }
    }

    #[test]
    fn exit_codes_match_contract() {
        assert_eq!(ErrorCode::EUsage.exit_code(), 2);
        assert_eq!(ErrorCode::EConfigRange.exit_code(), 2);
        assert_eq!(ErrorCode::EDaemonDown.exit_code(), 3);
        assert_eq!(ErrorCode::EEngineUnavailable.exit_code(), 4);
        assert_eq!(ErrorCode::EPlatformUnsupported.exit_code(), 4);
        assert_eq!(ErrorCode::EInternal.exit_code(), 1);
        assert_eq!(ErrorCode::EBinderPendingTxn.exit_code(), 5);
        assert_eq!(ErrorCode::ENotFound.exit_code(), 5);
    }

    #[test]
    fn detail_is_always_an_object() {
        let e = AppError::new(ErrorCode::EUsage, "用法錯誤");
        assert!(e.detail.is_object());
        let e = e.with_detail("key", json!("grace_seconds")).with_errno(22);
        assert_eq!(e.detail["key"], json!("grace_seconds"));
        assert_eq!(e.errno(), Some(22));
    }

    #[test]
    fn envelope_shapes_are_stable() {
        let ok = ok_envelope("r-1", 1_765_521_234_567, json!({"x": 1}));
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(ok["schema_version"], json!(2));
        assert_eq!(ok["id"], json!("r-1"));
        assert_eq!(ok["data"]["x"], json!(1));
        assert!(ok.get("error").is_none());

        let err = AppError::new(ErrorCode::ENotFrozen, "該 App 目前不在凍結清單中")
            .with_detail("package", json!("com.example.app"));
        let bad = err_envelope("r-2", 42, &err);
        assert_eq!(bad["ok"], json!(false));
        assert_eq!(bad["error"]["code"], json!("E_NOT_FROZEN"));
        assert_eq!(bad["error"]["detail"]["package"], json!("com.example.app"));
        assert!(bad.get("data").is_none());
    }

    #[test]
    fn io_errors_map_not_found_to_e_not_found() {
        let nf = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(AppError::from(nf).code, ErrorCode::ENotFound);

        let other = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(AppError::from(other).code, ErrorCode::EIo);
    }

    #[test]
    fn io_helper_carries_path_and_stage() {
        let err = std::io::Error::from_raw_os_error(13);
        let e = AppError::io(
            ErrorCode::ECgroupWrite,
            "write",
            Path::new("/sys/fs/cgroup/x"),
            &err,
        );
        assert_eq!(e.code, ErrorCode::ECgroupWrite);
        assert_eq!(e.detail["stage"], json!("write"));
        assert_eq!(e.errno(), Some(13));
        assert!(e.detail["path"]
            .as_str()
            .unwrap_or_default()
            .contains("/sys/fs/cgroup/x"));
    }
}
