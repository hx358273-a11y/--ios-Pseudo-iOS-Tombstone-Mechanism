//! IPC：Unix domain socket 上的「4-byte 長度 + JSON」協定（契約 §10.1～§10.3）。
//!
//! 安全設計：
//! 1. socket 位於模組的 `run/`（0700），檔案本身 0600，只有 root 能連。
//! 2. 就算權限設錯，仍用 `SO_PEERCRED` 驗證 uid：預設只接受 **uid 0**；
//!    `ipc.allow_shell_uid=true` 時額外接受 **uid 2000（shell）且僅限唯讀指令**。
//! 3. 幀長度上限 4 MiB，長度 0 或超限直接斷線（不嘗試解析）。
//! 4. 所有錯誤都回契約格式的外殼，**不**把 panic／內部細節直接吐給客戶端。
//!
//! 可測試性：`process_frame` 是純函式（輸入位元組 + peer uid，輸出回應位元組），
//! 因此認證矩陣、framing 邊界、指令分派都能在電腦上測，不需要真的開 socket。

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{err_envelope, ok_envelope, AppError, ErrorCode, Result, SCHEMA_VERSION};
use crate::util::fs;

/// 單幀上限（契約 §10.1）。
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// 伺服器端讀取逾時。
pub const READ_TIMEOUT_MS: u64 = 5_000;

/// IPC 請求（契約 §10.2）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub schema_version: u32,
    #[serde(default)]
    pub id: String,
    pub cmd: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub dry_run: bool,
}

impl Request {
    /// 建立請求（測試與 CLI 共用）。
    pub fn new(id: impl Into<String>, cmd: impl Into<String>, args: Value) -> Self {
        Request {
            schema_version: SCHEMA_VERSION,
            id: id.into(),
            cmd: cmd.into(),
            args,
            dry_run: false,
        }
    }

    /// 取字串參數。
    pub fn arg_str(&self, key: &str) -> Option<&str> {
        self.args.get(key).and_then(Value::as_str)
    }

    /// 取布林參數。
    pub fn arg_bool(&self, key: &str) -> Option<bool> {
        self.args.get(key).and_then(Value::as_bool)
    }
}

/// 只允許唯讀的指令（uid 2000 可用；契約 D13）。
pub const READ_ONLY_COMMANDS: [&str; 8] = [
    "status",
    "list_apps",
    "list_processes",
    "list_protected",
    "list_whitelist",
    "list_candidates",
    "events_tail",
    "version",
];

/// 是否為唯讀指令。
pub fn is_read_only(cmd: &str) -> bool {
    READ_ONLY_COMMANDS.contains(&cmd)
}

/// 認證：peer uid 是否有權執行這個指令。
pub fn authorize(peer_uid: u32, cmd: &str, allow_shell_uid: bool) -> Result<()> {
    if peer_uid == 0 {
        return Ok(());
    }
    if allow_shell_uid && peer_uid == 2000 && is_read_only(cmd) {
        return Ok(());
    }
    Err(AppError::new(
        ErrorCode::EIpcAuth,
        format!("uid {peer_uid} 無權執行 {cmd}"),
    )
    .with_detail("peer_uid", serde_json::json!(peer_uid))
    .with_detail("cmd", serde_json::json!(cmd)))
}

/// 指令處理器（daemon 實作；`ipc` 只負責傳遞）。
pub trait Handler: Send {
    fn handle(&mut self, request: &Request) -> Result<Value>;
}

/// IPC 設定。
#[derive(Debug, Clone)]
pub struct IpcConfig {
    pub allow_shell_uid: bool,
    pub max_frame_bytes: usize,
}

impl Default for IpcConfig {
    fn default() -> Self {
        IpcConfig {
            allow_shell_uid: false,
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }
}

/// 解析請求 JSON（欄位校驗）。
pub fn parse_request(bytes: &[u8]) -> Result<Request> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| AppError::new(ErrorCode::EIpcProtocol, "請求不是合法 UTF-8"))?;
    let value: Value = serde_json::from_str(text)
        .map_err(|e| AppError::new(ErrorCode::EJsonParse, format!("請求 JSON 解析失敗：{e}")))?;
    let version = value.get("schema_version").and_then(Value::as_u64);
    if version != Some(u64::from(SCHEMA_VERSION)) {
        return Err(AppError::new(
            ErrorCode::ESchemaMismatch,
            format!("schema_version 必須是 {SCHEMA_VERSION}"),
        )
        .with_detail("expected", serde_json::json!(SCHEMA_VERSION))
        .with_detail("got", serde_json::json!(version)));
    }
    let cmd = value
        .get("cmd")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| AppError::new(ErrorCode::EUsage, "缺少 cmd"))?;
    if cmd.is_empty() || cmd.len() > 64 {
        return Err(AppError::new(ErrorCode::EUsage, "cmd 長度不合法")
            .with_detail("cmd", serde_json::json!(cmd)));
    }
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if id.len() > 64 {
        return Err(AppError::new(ErrorCode::EUsage, "id 長度不合法"));
    }
    let args = value
        .get("args")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if !args.is_object() {
        return Err(AppError::new(ErrorCode::EUsage, "args 必須是物件"));
    }
    let dry_run = value
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(Request {
        schema_version: SCHEMA_VERSION,
        id,
        cmd,
        args,
        dry_run,
    })
}

/// 讀一幀：4-byte 大端長度 + payload。
///
/// - 回 `Ok(None)` 代表對方正常關閉（EOF）。
/// - 長度 0 或 > `max` → `E_IPC_PROTOCOL`（直接斷線，不解析）。
pub fn read_frame<R: Read>(reader: &mut R, max: usize) -> Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => {
            return Err(AppError::new(
                ErrorCode::EIpcProtocol,
                format!("讀取長度失敗：{err}"),
            ))
        }
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        return Err(AppError::new(ErrorCode::EIpcProtocol, "幀長度為 0"));
    }
    if len > max {
        return Err(AppError::new(
            ErrorCode::EIpcProtocol,
            format!("幀長度 {len} 超過上限 {max}"),
        )
        .with_detail("len", serde_json::json!(len))
        .with_detail("limit", serde_json::json!(max)));
    }
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|_| AppError::new(ErrorCode::EIpcProtocol, "幀內容不完整"))?;
    Ok(Some(payload))
}

/// 寫一幀。
pub fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<()> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(AppError::new(ErrorCode::EIpcProtocol, "回應超過幀上限"));
    }
    let header = (payload.len() as u32).to_be_bytes();
    writer
        .write_all(&header)
        .and_then(|_| writer.write_all(payload))
        .and_then(|_| writer.flush())
        .map_err(|err| AppError::new(ErrorCode::EIpcProtocol, format!("寫入失敗：{err}")))
}

/// 處理一幀：解析 → 認證 → 分派 → 回應外殼。
///
/// 這個函式是整個 IPC 的「心臟」，且不碰 socket，因此可以直接測。
pub fn process_frame(
    handler: &mut dyn Handler,
    frame: &[u8],
    peer_uid: u32,
    cfg: &IpcConfig,
    now_ms: u64,
) -> Vec<u8> {
    let request = match parse_request(frame) {
        Ok(request) => request,
        Err(err) => {
            let id = peek_id(frame);
            return serde_json::to_vec(&err_envelope(&id, now_ms, &err)).unwrap_or_default();
        }
    };

    let result = if let Err(err) = authorize(peer_uid, &request.cmd, cfg.allow_shell_uid) {
        Err(err)
    } else {
        handler.handle(&request)
    };

    let envelope = match result {
        Ok(data) => ok_envelope(&request.id, now_ms, data),
        Err(err) => err_envelope(&request.id, now_ms, &err),
    };
    // 序列化我們自己的 Value 不應該失敗；失敗時回一個最小外殼（純 ASCII）。
    serde_json::to_vec(&envelope).unwrap_or_else(|_| {
        serde_json::to_vec(&serde_json::json!({
            "ok": false,
            "schema_version": SCHEMA_VERSION,
            "ts_ms": now_ms,
            "id": "",
            "error": {
                "code": ErrorCode::EInternal.as_str(),
                "message": "serialize failed",
                "detail": {}
            }
        }))
        .unwrap_or_default()
    })
}

/// 盡量從壞掉的請求裡撈出 `id`（讓錯誤回應仍可對應）。
fn peek_id(frame: &[u8]) -> String {
    serde_json::from_slice::<Value>(frame)
        .ok()
        .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default()
}

/// 取得 peer 的 uid（`SO_PEERCRED`）。
#[cfg(unix)]
pub fn peer_uid(fd: std::os::unix::io::RawFd) -> Result<u32> {
    #[repr(C)]
    struct Ucred {
        pid: libc::pid_t,
        uid: libc::uid_t,
        gid: libc::gid_t,
    }
    let mut cred = Ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<Ucred>() as libc::socklen_t;
    // SAFETY: getsockopt 寫入我們提供的 Ucred（大小正確）。
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut Ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return Err(AppError::from_errno(
            ErrorCode::EIpcAuth,
            std::io::Error::last_os_error().raw_os_error().unwrap_or(-1),
            "getsockopt(SO_PEERCRED)",
        ));
    }
    Ok(cred.uid)
}

/// 綁定 socket（建立目錄、移除殘留檔、設定 0600）。
pub fn bind(path: &Path) -> Result<std::os::unix::net::UnixListener> {
    if let Some(parent) = path.parent() {
        fs::ensure_dir(parent, 0o700)?;
    }
    // 殘留的 socket 檔（上次 crash）必須先移除，否則 bind 會失敗。
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    let listener = std::os::unix::net::UnixListener::bind(path)
        .map_err(|err| AppError::io(ErrorCode::EIo, "bind", path, &err))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|err| AppError::io(ErrorCode::EIo, "chmod", path, &err))?;
    Ok(listener)
}

/// 服務迴圈：接受連線、讀幀、處理、寫回。每個連線處理完即關閉。
///
/// daemon 只在 `ipc` 執行緒呼叫這個函式；`handler` 以 `Mutex` 序列化，
/// 因為 daemon 是唯一狀態寫入者（契約 6.1）。
pub fn serve(
    listener: std::os::unix::net::UnixListener,
    handler: Arc<Mutex<dyn Handler>>,
    cfg: IpcConfig,
) -> Result<()> {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        let peer = peer_uid(stream.as_raw_fd()).unwrap_or(u32::MAX);
        let mut frame = match read_frame(&mut stream, cfg.max_frame_bytes) {
            Ok(Some(frame)) => frame,
            // 空連線或壞幀：直接關閉，不回應（避免放大攻擊）。
            Ok(None) | Err(_) => continue,
        };
        let response = {
            let Ok(mut guard) = handler.lock() else {
                continue;
            };
            let handler_ref: &mut dyn Handler = &mut *guard;
            process_frame(handler_ref, &frame, peer, &cfg, crate::util::now_ms())
        };
        frame.clear();
        let _ = write_frame(&mut stream, &response);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EchoHandler {
        fail_cmd: Option<ErrorCode>,
    }

    impl Handler for EchoHandler {
        fn handle(&mut self, request: &Request) -> Result<Value> {
            if let Some(code) = self.fail_cmd {
                return Err(AppError::new(code, "handler 失敗"));
            }
            Ok(serde_json::json!({"cmd": request.cmd, "dry_run": request.dry_run}))
        }
    }

    fn handler() -> EchoHandler {
        EchoHandler { fail_cmd: None }
    }

    #[test]
    fn frame_roundtrip() {
        let payload = br#"{"schema_version":2,"id":"r-1","cmd":"status"}"#;
        let mut buffer: Vec<u8> = Vec::new();
        write_frame(&mut buffer, payload).expect("寫入");
        // 前 4 bytes 是大端長度。
        assert_eq!(&buffer[..4], &(payload.len() as u32).to_be_bytes());
        let mut cursor = std::io::Cursor::new(buffer);
        let frame = read_frame(&mut cursor, MAX_FRAME_BYTES)
            .expect("讀取")
            .expect("有幀");
        assert_eq!(frame, payload);
        // 再讀一次 → EOF。
        assert!(read_frame(&mut cursor, MAX_FRAME_BYTES)
            .expect("EOF")
            .is_none());
    }

    #[test]
    fn frame_limits_and_errors() {
        // 長度 0
        let mut zero = std::io::Cursor::new(vec![0u8, 0, 0, 0]);
        assert_eq!(
            read_frame(&mut zero, MAX_FRAME_BYTES)
                .expect_err("0 長度")
                .code,
            ErrorCode::EIpcProtocol
        );

        // 超過上限
        let mut big = std::io::Cursor::new(vec![0x00, 0x00, 0x00, 0x10]);
        assert_eq!(
            read_frame(&mut big, 8).expect_err("超限").code,
            ErrorCode::EIpcProtocol
        );

        // 內容不完整
        let mut short = std::io::Cursor::new(vec![0x00, 0x00, 0x00, 0x08, 1, 2]);
        assert_eq!(
            read_frame(&mut short, MAX_FRAME_BYTES)
                .expect_err("不完整")
                .code,
            ErrorCode::EIpcProtocol
        );
    }

    #[test]
    fn parse_request_validates_fields() {
        let ok = parse_request(br#"{"schema_version":2,"id":"r-1","cmd":"status"}"#).expect("解析");
        assert_eq!(ok.cmd, "status");
        assert_eq!(ok.id, "r-1");
        assert!(ok.args.is_object());
        assert!(!ok.dry_run);

        assert_eq!(
            parse_request(br#"{"schema_version":1,"cmd":"status"}"#)
                .expect_err("版本")
                .code,
            ErrorCode::ESchemaMismatch
        );
        assert_eq!(
            parse_request(br#"{"schema_version":2}"#)
                .expect_err("缺 cmd")
                .code,
            ErrorCode::EUsage
        );
        assert_eq!(
            parse_request(br#"{"schema_version":2,"cmd":"x","args":[]}"#)
                .expect_err("args 型別")
                .code,
            ErrorCode::EUsage
        );
        assert_eq!(
            parse_request(b"not json").expect_err("壞 JSON").code,
            ErrorCode::EJsonParse
        );
    }

    #[test]
    fn authorize_matrix() {
        // root 什麼都能做。
        assert!(authorize(0, "set_mode", false).is_ok());
        // shell：預設拒絕。
        assert_eq!(
            authorize(2000, "status", false).expect_err("拒絕").code,
            ErrorCode::EIpcAuth
        );
        // shell + 允許：只能唯讀。
        assert!(authorize(2000, "status", true).is_ok());
        assert!(authorize(2000, "list_apps", true).is_ok());
        assert_eq!(
            authorize(2000, "set_mode", true).expect_err("寫入").code,
            ErrorCode::EIpcAuth
        );
        // 其他 uid 一律拒絕。
        assert_eq!(
            authorize(10123, "status", true).expect_err("拒絕").code,
            ErrorCode::EIpcAuth
        );
    }

    #[test]
    fn read_only_command_list_matches_contract() {
        for cmd in [
            "status",
            "list_apps",
            "list_processes",
            "list_protected",
            "list_whitelist",
            "list_candidates",
            "events_tail",
            "version",
        ] {
            assert!(is_read_only(cmd), "{cmd} 應為唯讀");
        }
        for cmd in [
            "set_mode",
            "set_config",
            "unfreeze",
            "unfreeze_all",
            "toggle_whitelist",
            "probe",
        ] {
            assert!(!is_read_only(cmd), "{cmd} 不應為唯讀");
        }
    }

    #[test]
    fn process_frame_returns_ok_envelope() {
        let frame = br#"{"schema_version":2,"id":"r-7","cmd":"status","args":{}}"#;
        let response = process_frame(&mut handler(), frame, 0, &IpcConfig::default(), 1_234);
        let value: Value = serde_json::from_slice(&response).expect("JSON");
        assert_eq!(value["ok"], serde_json::json!(true));
        assert_eq!(value["id"], serde_json::json!("r-7"));
        assert_eq!(value["ts_ms"], serde_json::json!(1_234));
        assert_eq!(value["data"]["cmd"], serde_json::json!("status"));
    }

    #[test]
    fn process_frame_rejects_unauthorized_but_keeps_id() {
        let frame = br#"{"schema_version":2,"id":"r-8","cmd":"set_mode","args":{"mode":"active"}}"#;
        let response = process_frame(&mut handler(), frame, 2000, &IpcConfig::default(), 1);
        let value: Value = serde_json::from_slice(&response).expect("JSON");
        assert_eq!(value["ok"], serde_json::json!(false));
        assert_eq!(value["id"], serde_json::json!("r-8"));
        assert_eq!(value["error"]["code"], serde_json::json!("E_IPC_AUTH"));
    }

    #[test]
    fn process_frame_surfaces_handler_errors() {
        let mut h = EchoHandler {
            fail_cmd: Some(ErrorCode::EBusy),
        };
        let frame = br#"{"schema_version":2,"id":"r-9","cmd":"unfreeze"}"#;
        let value: Value =
            serde_json::from_slice(&process_frame(&mut h, frame, 0, &IpcConfig::default(), 0))
                .expect("JSON");
        assert_eq!(value["error"]["code"], serde_json::json!("E_BUSY"));
    }

    #[test]
    fn process_frame_handles_broken_json() {
        let response = process_frame(&mut handler(), b"{not json", 0, &IpcConfig::default(), 0);
        let value: Value = serde_json::from_slice(&response).expect("JSON");
        assert_eq!(value["ok"], serde_json::json!(false));
        assert_eq!(value["error"]["code"], serde_json::json!("E_JSON_PARSE"));
        assert_eq!(value["id"], serde_json::json!(""));
    }
}
