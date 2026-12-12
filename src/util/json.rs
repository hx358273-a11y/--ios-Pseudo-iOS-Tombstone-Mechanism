//! JSON 讀寫輔助：設定檔載入／落盤、寬鬆取值、schema 校驗。
//!
//! 設計原則：
//! 1. **缺檔不是錯誤**（第一次啟動），回 `Ok(None)` 讓呼叫端補預設值。
//! 2. **壞檔是錯誤**（`E_CONFIG_INVALID` 或 `E_JSON_PARSE`），由呼叫端決定用
//!    last-known-good 還是進安全模式（契約 D4）。
//! 3. 所有取值都「寬鬆但明確」：型別不對就回預設值，不 panic、不回半截資料。

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};
use std::path::Path;

use crate::error::{AppError, ErrorCode, Result};
use crate::util::fs;

/// 讀取 JSON 檔；`NotFound` 回 `Ok(None)`。
pub fn read_json_file(path: &Path, max_bytes: u64, code: ErrorCode) -> Result<Option<Value>> {
    let text = match fs::read_optional(path, max_bytes)? {
        Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        None => return Ok(None),
    };
    if text.trim().is_empty() {
        return Err(AppError::new(code, format!("{} 是空檔案", path.display()))
            .with_detail("path", serde_json::json!(path.to_string_lossy())));
    }
    parse_json(&text, code, &path.to_string_lossy()).map(Some)
}

/// 解析 JSON 字串；錯誤訊息包含來源描述（檔名或指令名）。
pub fn parse_json(text: &str, code: ErrorCode, ctx: &str) -> Result<Value> {
    serde_json::from_str::<Value>(text).map_err(|e| {
        AppError::new(code, format!("{ctx} 不是合法 JSON：{e}"))
            .with_detail("context", serde_json::json!(ctx))
            .with_detail("line", serde_json::json!(e.line()))
            .with_detail("column", serde_json::json!(e.column()))
    })
}

/// `Value` → 強型別；錯誤碼由呼叫端指定（設定檔用 `E_CONFIG_INVALID`）。
pub fn from_value<T: DeserializeOwned>(value: Value, code: ErrorCode, ctx: &str) -> Result<T> {
    serde_json::from_value::<T>(value).map_err(|e| {
        AppError::new(code, format!("{ctx} 結構不符：{e}"))
            .with_detail("context", serde_json::json!(ctx))
    })
}

/// 強型別 → `Value`（不應該失敗，失敗代表程式邏輯錯誤）。
pub fn to_value<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value)
        .map_err(|e| AppError::new(ErrorCode::EInternal, format!("序列化失敗：{e}")))
}

/// 原子寫入 JSON（縮排 2、結尾換行、權限 0600）。
pub fn write_json_file(path: &Path, value: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|e| AppError::new(ErrorCode::EInternal, format!("序列化失敗：{e}")))?;
    text.push('\n');
    fs::atomic_write_str(path, &text)
}

/// 檢查 `schema_version`（契約 0.4：所有 JSON 都必須帶此欄位且為 2）。
pub fn require_schema(value: &Value, expected: u32) -> Result<()> {
    let got = value.get("schema_version").and_then(Value::as_u64);
    match got {
        Some(v) if v == u64::from(expected) => Ok(()),
        Some(v) => Err(AppError::new(
            ErrorCode::EConfigInvalid,
            format!("schema_version 必須是 {expected}，實際為 {v}"),
        )
        .with_detail("expected", serde_json::json!(expected))
        .with_detail("got", serde_json::json!(v))),
        None => Err(AppError::new(
            ErrorCode::EConfigInvalid,
            format!("缺少 schema_version（必須是 {expected}）"),
        )
        .with_detail("expected", serde_json::json!(expected))),
    }
}

/// 數字或數字字串 → `u64`（前端可能把值當字串送進來）。
pub fn value_to_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                t.parse::<u64>().ok()
            }
        }
        _ => None,
    }
}

/// 取 `u64` 欄位。
pub fn get_u64(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(value_to_u64)
}

/// 取 `i64` 欄位（`oom_score_adj` 等可能為負）。
pub fn get_i64(value: &Value, key: &str) -> Option<i64> {
    match value.get(key) {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// 取 `bool` 欄位（也接受 `"true"` / `"1"`）。
pub fn get_bool(value: &Value, key: &str) -> Option<bool> {
    match value.get(key) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) => crate::util::parse_bool(s),
        _ => None,
    }
}

/// 取字串欄位。
pub fn get_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// 從物件取出 `u64`，缺省用 `default`，並夾在 `[lo, hi]`。
///
/// 用於「設定檔壞掉但不想整份丟掉」的欄位（例如 `grace_seconds`）。
pub fn take_u64_clamped(
    map: &Map<String, Value>,
    key: &str,
    default: u64,
    lo: u64,
    hi: u64,
) -> u64 {
    map.get(key)
        .and_then(value_to_u64)
        .map(|v| crate::util::clamp_u64(v, lo, hi))
        .unwrap_or(default)
}

/// 從物件取出 `bool`，缺省用 `default`。
pub fn take_bool(map: &Map<String, Value>, key: &str, default: bool) -> bool {
    map.get(key)
        .and_then(|v| match v {
            Value::Bool(b) => Some(*b),
            Value::String(s) => crate::util::parse_bool(s),
            _ => None,
        })
        .unwrap_or(default)
}

/// 從物件取出字串陣列（非字串元素會被忽略）。
pub fn take_string_array(map: &Map<String, Value>, key: &str) -> Vec<String> {
    match map.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as stdfs;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "itomb_json_{}_{}_{}",
            tag,
            std::process::id(),
            crate::util::now_ms()
        ));
        let _ = stdfs::remove_dir_all(&dir);
        stdfs::create_dir_all(&dir).expect("測試目錄");
        dir
    }

    #[test]
    fn missing_file_is_not_an_error() {
        let dir = scratch("missing");
        let path = dir.join("nope.json");
        assert!(read_json_file(&path, 4096, ErrorCode::EConfigInvalid)
            .expect("讀取")
            .is_none());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_or_broken_file_reports_config_error() {
        let dir = scratch("broken");
        let empty = dir.join("empty.json");
        stdfs::write(&empty, b"   \n").expect("寫入");
        let err = read_json_file(&empty, 4096, ErrorCode::EConfigInvalid).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigInvalid);

        let broken = dir.join("broken.json");
        stdfs::write(&broken, b"{\"a\": ").expect("寫入");
        let err = read_json_file(&broken, 4096, ErrorCode::EConfigInvalid).expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigInvalid);
        assert!(err.detail.get("line").is_some());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_and_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("roundtrip");
        let path = dir.join("settings.json");
        let value = serde_json::json!({"schema_version": 2, "grace_seconds": 10});
        write_json_file(&path, &value).expect("寫入");
        let back = read_json_file(&path, 64 * 1024, ErrorCode::EConfigInvalid)
            .expect("讀取")
            .expect("存在");
        assert_eq!(back, value);
        let mode = stdfs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // 檔案結尾必須有換行（利於 diff 與 shell 讀取）。
        let raw = stdfs::read_to_string(&path).expect("讀回");
        assert!(raw.ends_with('\n'));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_version_is_enforced() {
        assert!(require_schema(&serde_json::json!({"schema_version": 2}), 2).is_ok());
        let bad = require_schema(&serde_json::json!({"schema_version": 3}), 2).expect_err("應失敗");
        assert_eq!(bad.code, ErrorCode::EConfigInvalid);
        assert_eq!(bad.detail["got"], serde_json::json!(3));
        let missing = require_schema(&serde_json::json!({}), 2).expect_err("應失敗");
        assert_eq!(missing.code, ErrorCode::EConfigInvalid);
    }

    #[test]
    fn lenient_getters() {
        let v = serde_json::json!({
            "n": 42,
            "s": "42",
            "neg": -900,
            "neg_s": "-7",
            "b": true,
            "bs": "0",
            "text": "hi",
            "arr": ["a", 1, "b"],
            "obj": {"x": 1}
        });
        assert_eq!(get_u64(&v, "n"), Some(42));
        assert_eq!(get_u64(&v, "s"), Some(42));
        assert_eq!(get_u64(&v, "text"), None);
        assert_eq!(get_i64(&v, "neg"), Some(-900));
        assert_eq!(get_i64(&v, "neg_s"), Some(-7));
        assert_eq!(get_bool(&v, "b"), Some(true));
        assert_eq!(get_bool(&v, "bs"), Some(false));
        assert_eq!(get_bool(&v, "n"), None);
        assert_eq!(get_str(&v, "text"), Some("hi"));
        assert_eq!(get_str(&v, "n"), None);
        assert!(get_u64(&v, "missing").is_none());

        let mut map = Map::new();
        assert_eq!(take_u64_clamped(&map, "grace", 10, 3, 60), 10);
        map.insert("grace".into(), serde_json::json!(2));
        assert_eq!(
            take_u64_clamped(&map, "grace", 10, 3, 60),
            3,
            "低於下限要夾住"
        );
        map.insert("grace".into(), serde_json::json!(999));
        assert_eq!(
            take_u64_clamped(&map, "grace", 10, 3, 60),
            60,
            "高於上限要夾住"
        );
        map.insert("grace".into(), serde_json::json!("25"));
        assert_eq!(
            take_u64_clamped(&map, "grace", 10, 3, 60),
            25,
            "字串數字要接受"
        );

        map.insert("flag".into(), serde_json::json!("yes"));
        assert!(take_bool(&map, "flag", false));
        assert!(take_bool(&map, "missing", true));

        map.insert("list".into(), serde_json::json!(["a", 1, "b"]));
        assert_eq!(
            take_string_array(&map, "list"),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(take_string_array(&map, "nope").is_empty());
    }

    #[test]
    fn typed_conversion_reports_context() {
        #[derive(serde::Deserialize, PartialEq, Debug)]
        struct Tiny {
            a: u32,
        }
        let v = serde_json::json!({"a": 1});
        let tiny: Tiny = from_value(v, ErrorCode::EConfigInvalid, "test").expect("轉換");
        assert_eq!(tiny, Tiny { a: 1 });

        let err = from_value::<Tiny>(
            serde_json::json!({"a": "x"}),
            ErrorCode::EConfigInvalid,
            "settings.json",
        )
        .expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::EConfigInvalid);
        assert_eq!(err.detail["context"], serde_json::json!("settings.json"));
    }
}
