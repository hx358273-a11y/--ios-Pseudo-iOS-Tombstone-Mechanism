//! APatch／FolkPatch 授權清單：`/data/adb/ap/package_config`。
//!
//! 格式（舊作 RootGuard 在實機確認）：純文字 CSV，第一行是表頭
//! `pkg,exclude,allow,uid`，其後每行一個套件：
//!
//! ```text
//! pkg,exclude,allow,uid
//! com.example.app,0,1,10234
//! com.example.other,1,0,10235
//! ```
//!
//! - `exclude`：是否排除（給 APatch 內部用，我們不據此授權）。
//! - `allow == "1"` 才是「已授權 root」。
//! - `uid` 欄位有時是空的或與實際不符 → 以「套件名 → packages.list 的 uid」補。
//!
//! 容錯策略：**逐行容錯**（壞行跳過），但整份檔案讀不到／完全沒有可解析資料時
//! 由呼叫端視為 `root_list_unavailable`（fail-closed）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::{AppError, ErrorCode, Result};
use crate::util::fs;
use crate::util::valid_package;

use super::{GrantedSet, RootKind, RootProvider};

/// APatch 的預設路徑。
pub const PACKAGE_CONFIG_PATH: &str = "/data/adb/ap/package_config";
/// FolkPatch 的預設路徑。
pub const FOLKPATCH_CONFIG_PATH: &str = "/data/adb/fp/package_config";
/// 讀取上限。
pub const MAX_BYTES: u64 = 256 * 1024;
/// 表頭第一欄。
const HEADER_FIRST: &str = "pkg";

/// CSV 的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApatchRow {
    pub package: String,
    pub exclude: bool,
    pub allow: bool,
    pub uid: Option<u32>,
}

/// 解析 `package_config` 文字；不因單一壞行失敗。
pub fn parse_package_config(text: &str) -> Vec<ApatchRow> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        if fields.len() < 4 {
            continue;
        }
        // 有些版本/工具會在套件名前面加 `package:`。
        let package = fields[0].trim_start_matches("package:");
        if package == HEADER_FIRST || !valid_package(package) {
            continue;
        }
        let exclude = flag(fields[1]);
        let allow = flag(fields[2]);
        let uid = crate::pkg::parse_uid(fields[3]);
        rows.push(ApatchRow {
            package: package.to_string(),
            exclude,
            allow,
            uid,
        });
    }
    rows
}

/// `1`／`true`／`yes` 視為真。
fn flag(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// 把 CSV 行轉成授權集合；uid 優先序：CSV 的 uid → `lookup` → 略過。
pub fn granted_from_rows(rows: &[ApatchRow], lookup: &HashMap<String, u32>) -> GrantedSet {
    let mut set = GrantedSet::empty(1);
    for row in rows {
        if !row.allow || row.exclude {
            continue;
        }
        let uid = row.uid.or_else(|| lookup.get(&row.package).copied());
        let Some(uid) = uid else {
            // 沒有 uid 又不在 packages.list（= 未安裝）→ 沒有東西要保護。
            continue;
        };
        set.uids.push(uid);
        set.packages.push((row.package.clone(), uid));
    }
    set.uids.sort_unstable();
    set.uids.dedup();
    set
}

/// APatch／FolkPatch provider。
pub struct ApatchProvider {
    path: PathBuf,
    kind: RootKind,
    installed: HashMap<String, u32>,
}

impl ApatchProvider {
    /// 使用預設路徑；`kind` 為 `apatch` 或 `folkpatch`。
    pub fn new(kind: RootKind, installed: HashMap<String, u32>) -> Self {
        let path = if kind == RootKind::FolkPatch {
            FOLKPATCH_CONFIG_PATH
        } else {
            PACKAGE_CONFIG_PATH
        };
        ApatchProvider {
            path: PathBuf::from(path),
            kind,
            installed,
        }
    }

    /// 測試用：自訂路徑。
    pub fn with_path(
        kind: RootKind,
        path: impl Into<PathBuf>,
        installed: HashMap<String, u32>,
    ) -> Self {
        ApatchProvider {
            path: path.into(),
            kind,
            installed,
        }
    }
}

impl RootProvider for ApatchProvider {
    fn kind(&self) -> RootKind {
        self.kind
    }

    fn allowlist_path(&self) -> Option<&Path> {
        Some(&self.path)
    }

    fn fingerprint(&self) -> Option<(i64, u64)> {
        fs::fingerprint(&self.path).map(|f| (f.mtime_ms, f.size))
    }

    fn list_granted_uids(&self) -> Result<GrantedSet> {
        let text = match fs::read_string_capped(&self.path, MAX_BYTES) {
            Ok(text) => text,
            Err(err) if err.code == ErrorCode::ENotFound => return Ok(GrantedSet::empty(1)),
            Err(err) => return Err(err),
        };
        let rows = parse_package_config(&text);
        if rows.is_empty() && !text.trim().is_empty() {
            // 有內容卻一行都解析不出來 → 格式不符，不能當成「沒有任何授權」。
            return Err(AppError::new(
                ErrorCode::ERootListUnavailable,
                "APatch package_config 無法解析（格式不符）",
            )
            .with_detail("parser", serde_json::json!("apatch"))
            .with_detail("path", serde_json::json!(self.path.to_string_lossy())));
        }
        Ok(granted_from_rows(&rows, &self.installed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup() -> HashMap<String, u32> {
        let mut map = HashMap::new();
        map.insert("com.example.app".to_string(), 10234);
        map.insert("com.example.other".to_string(), 10235);
        map
    }

    const SAMPLE: &str = "\
pkg,exclude,allow,uid
com.example.app,0,1,10234
com.example.other,0,0,10235
com.example.granted,0,1,10240
com.example.excluded,1,1,10241
com.example.nouid,0,1,
malformed line
com.example.baduid,0,1,notanumber
";

    #[test]
    fn parses_csv_rows() {
        let rows = parse_package_config(SAMPLE);
        assert_eq!(rows.len(), 6, "表頭與壞行應被跳過：{rows:?}");
        assert_eq!(rows[0].package, "com.example.app");
        assert!(rows[0].allow);
        assert!(!rows[0].exclude);
        assert_eq!(rows[0].uid, Some(10234));

        // allow=0 → 未授權
        assert!(!rows[1].allow);
        // exclude=1 → 即使 allow 也是排除
        assert!(rows[3].exclude && rows[3].allow);
        // 有 allow 但 uid 空 → uid = None
        assert_eq!(rows[4].uid, None);
        // uid 欄位是垃圾 → None（仍會用 lookup 補）
        assert_eq!(rows[5].uid, None);
    }

    #[test]
    fn granted_set_uses_csv_uid_then_lookup() {
        let rows = parse_package_config(SAMPLE);
        let set = granted_from_rows(&rows, &lookup());
        // com.example.app(CSV uid) + com.example.granted(CSV uid) + com.example.nouid(lookup)
        assert_eq!(
            set.uids,
            vec![10234, 10240],
            "lookup 補不到 nouid（不在 map）"
        );
        assert!(set.packages.iter().any(|(p, _)| p == "com.example.app"));
        assert!(
            !set.packages.iter().any(|(p, _)| p == "com.example.other"),
            "allow=0 不可授權"
        );
        assert!(
            !set.packages
                .iter()
                .any(|(p, _)| p == "com.example.excluded"),
            "exclude 不可授權"
        );
    }

    #[test]
    fn lookup_fills_missing_uid() {
        let rows = parse_package_config("com.example.nouid,0,1,\n");
        let set = granted_from_rows(&rows, &lookup());
        assert!(set.uids.is_empty(), "lookup 沒有 com.example.nouid");

        let rows = parse_package_config("com.example.app,0,1,\n");
        let set = granted_from_rows(&rows, &lookup());
        assert_eq!(set.uids, vec![10234]);
    }

    #[test]
    fn tolerant_of_header_variants_and_comments() {
        let text = "# 註解\n\npkg,exclude,allow,uid\ncom.example.app,0,1,10234\n,,,\n";
        let rows = parse_package_config(text);
        assert_eq!(rows.len(), 1);
        assert!(parse_package_config("").is_empty());
    }

    #[test]
    fn provider_reads_file_and_handles_missing() {
        let dir = std::env::temp_dir().join(format!("itomb_ap_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("目錄");
        let path = dir.join("package_config");
        std::fs::write(&path, SAMPLE).expect("寫入");

        let provider = ApatchProvider::with_path(RootKind::Apatch, &path, lookup());
        let set = provider.list_granted_uids().expect("解析");
        assert_eq!(set.uids, vec![10234, 10240]);
        assert!(provider.fingerprint().is_some());
        assert_eq!(provider.kind(), RootKind::Apatch);

        let missing = ApatchProvider::with_path(RootKind::FolkPatch, dir.join("nope"), lookup());
        assert!(missing
            .list_granted_uids()
            .expect("缺檔不是錯誤")
            .uids
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unparsable_file_is_an_error() {
        let dir = std::env::temp_dir().join(format!("itomb_ap_bad_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("目錄");
        let path = dir.join("package_config");
        std::fs::write(&path, "這是二進位垃圾\x01\x02\x03\n不是 CSV\n").expect("寫入");
        let provider = ApatchProvider::with_path(RootKind::Apatch, &path, lookup());
        let err = provider.list_granted_uids().expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ERootListUnavailable);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
