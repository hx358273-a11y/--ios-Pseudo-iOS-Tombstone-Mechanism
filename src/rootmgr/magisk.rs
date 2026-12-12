//! Magisk 授權清單：`magisk --sqlite`。
//!
//! Magisk 把授權存在 `magisk.db` 的 `policies` 表，唯一穩定的查詢方式是透過
//! `magisk --sqlite`（直接讀 SQLite 二進位檔不可行：版本與加密狀態都不固定）。
//!
//! 兩段查詢（舊作驗證）：
//! 1. `SELECT uid FROM policies WHERE policy=2 AND (until=0 OR until>strftime('%s','now'))`
//!    —— 只取「永久或尚未到期」的授權。
//! 2. 退回 `SELECT uid FROM policies WHERE policy=2`（舊版沒有 `until` 欄位）。
//!
//! 輸出格式：每列 `uid=<n>`（欄位以 `|` 分隔，CRLF 可能出現）。
//! **輸出非空卻一筆都解析不出來 → 錯誤**，不可當成「沒有任何授權」（fail-closed）。

use std::path::Path;

use crate::error::{AppError, ErrorCode, Result};
use crate::util::shell::{CommandOutput, Shell};

use super::{GrantedSet, RootKind, RootProvider};

/// 優先查詢（含到期時間）。
pub const QUERY_ACTIVE: &str =
    "SELECT uid FROM policies WHERE policy=2 AND (until=0 OR until>strftime('%s','now'))";
/// 後備查詢（舊版沒有 `until`）。
pub const QUERY_ALL: &str = "SELECT uid FROM policies WHERE policy=2";
/// 候選執行檔（依序嘗試；全部是絕對路徑，契約 §9.9）。
pub const BINARIES: [&str; 3] = [
    "/data/adb/magisk/magisk",
    "/data/adb/magisk/magisk64",
    "/system/bin/magisk",
];
/// 單次查詢逾時。
pub const TIMEOUT_MS: u64 = 5_000;

/// 解析 `magisk --sqlite` 的輸出。
///
/// 逐 token 找 `uid=<n>`；`policy=2` 的判定由 SQL 負責，這裡不再看其他欄位。
pub fn parse_magisk_policies(stdout: &str) -> Result<GrantedSet> {
    let mut set = GrantedSet::empty(0);
    for token in stdout.split(|c: char| c.is_whitespace() || c == '|') {
        let Some(value) = token.trim().strip_prefix("uid=") else {
            continue;
        };
        let Ok(uid) = value.parse::<u32>() else {
            continue;
        };
        set.uids.push(uid);
    }
    if set.uids.is_empty() && !stdout.trim().is_empty() {
        return Err(AppError::new(
            ErrorCode::ERootListUnavailable,
            "magisk --sqlite 輸出無法解析（非預期格式）",
        )
        .with_detail("parser", serde_json::json!("magisk"))
        .with_detail("sample", serde_json::json!(first_line(stdout))));
    }
    set.uids.sort_unstable();
    set.uids.dedup();
    Ok(set)
}

fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

/// Magisk provider：需要 [`Shell`] 才能執行 `magisk`。
pub struct MagiskProvider<'a> {
    shell: &'a dyn Shell,
    binaries: Vec<&'static str>,
}

impl<'a> MagiskProvider<'a> {
    pub fn new(shell: &'a dyn Shell) -> Self {
        MagiskProvider {
            shell,
            binaries: BINARIES.to_vec(),
        }
    }

    /// 測試用：自訂候選執行檔。
    pub fn with_binaries(shell: &'a dyn Shell, binaries: Vec<&'static str>) -> Self {
        MagiskProvider { shell, binaries }
    }

    /// 依序嘗試「執行檔 × 查詢」，回傳第一個可用結果。
    pub fn query(&self) -> Result<GrantedSet> {
        let mut last_error: Option<AppError> = None;
        let mut ran_any = false;
        for binary in &self.binaries {
            for query in [QUERY_ACTIVE, QUERY_ALL] {
                match self.shell.run(binary, &["--sqlite", query], TIMEOUT_MS) {
                    Ok(out) => {
                        ran_any = true;
                        // 逾時不再試同一 binary 的其他查詢（避免 2×5s 停頓）。
                        if out.timed_out {
                            return Err(AppError::new(
                                ErrorCode::ETimeout,
                                format!("{binary} 查詢逾時"),
                            )
                            .with_detail("timeout_ms", serde_json::json!(TIMEOUT_MS)));
                        }
                        match self.accept(&out, binary, query) {
                            Ok(set) => return Ok(set),
                            Err(err) => last_error = Some(err),
                        }
                    }
                    // 這個路徑沒有 magisk：記下來並換下一個候選。
                    Err(err) if err.code == ErrorCode::ENotFound => {
                        last_error = Some(err);
                        break;
                    }
                    Err(err) => {
                        ran_any = true;
                        last_error = Some(err);
                    }
                }
            }
        }
        // 全部候選都失敗 → 一律 ERootListUnavailable（fail-closed），
        // 把最後一個錯誤放進 detail 方便診斷。
        let mut err = AppError::new(
            ErrorCode::ERootListUnavailable,
            if ran_any {
                "magisk 授權清單查詢全部失敗".to_string()
            } else {
                "找不到可執行的 magisk（候選路徑皆不存在）".to_string()
            },
        )
        .with_detail("parser", serde_json::json!("magisk"));
        if let Some(cause) = last_error {
            err = err
                .with_detail("cause", serde_json::json!(cause.message))
                .with_detail("cause_code", serde_json::json!(cause.code_str()));
        }
        Err(err)
    }

    fn accept(&self, out: &CommandOutput, binary: &str, query: &str) -> Result<GrantedSet> {
        if !out.ok {
            return Err(AppError::new(
                ErrorCode::ERootListUnavailable,
                format!("{binary} --sqlite 失敗：{}", out.first_line()),
            )
            .with_detail("code", serde_json::json!(out.code))
            .with_detail("query", serde_json::json!(query)));
        }
        parse_magisk_policies(&out.stdout)
    }
}

impl RootProvider for MagiskProvider<'_> {
    fn kind(&self) -> RootKind {
        RootKind::Magisk
    }

    fn allowlist_path(&self) -> Option<&Path> {
        // Magisk 沒有純文字清單檔（資料在 magisk.db）。
        None
    }

    fn fingerprint(&self) -> Option<(i64, u64)> {
        // 以 `magisk.db` 的 mtime/size 當指紋（若存在）。
        crate::util::fs::fingerprint(Path::new("/data/adb/magisk.db")).map(|f| (f.mtime_ms, f.size))
    }

    fn list_granted_uids(&self) -> Result<GrantedSet> {
        self.query()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::shell::{FakeRule, FakeShell};

    fn ok_rule(binary: &str, query: &str, stdout: &str) -> FakeRule {
        FakeShell::ok(binary, &["--sqlite", query], stdout)
    }

    #[test]
    fn parses_uid_tokens() {
        let set = parse_magisk_policies("uid=10234\nuid=10235\n").expect("解析");
        assert_eq!(set.uids, vec![10234, 10235]);

        // `|` 分隔與 CRLF。
        let set = parse_magisk_policies("uid=10234|uid=10235\r\n").expect("解析");
        assert_eq!(set.uids, vec![10234, 10235]);

        // 重複要去重。
        let set = parse_magisk_policies("uid=1\nuid=1\nuid=2\n").expect("解析");
        assert_eq!(set.uids, vec![1, 2]);

        // 空輸出 = 沒有授權（不是錯誤）。
        let set = parse_magisk_policies("   \n").expect("空輸出可接受");
        assert!(set.uids.is_empty());
    }

    #[test]
    fn unparsable_non_empty_output_is_an_error() {
        let err = parse_magisk_policies("Error: unable to open database\n").expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ERootListUnavailable);
        assert!(err.detail.get("sample").is_some());
    }

    #[test]
    fn query_falls_back_to_second_query() {
        let fake = FakeShell::new(vec![
            FakeShell::fail(
                BINARIES[0],
                &["--sqlite", QUERY_ACTIVE],
                1,
                "no such column: until",
            ),
            ok_rule(BINARIES[0], QUERY_ALL, "uid=10001\n"),
        ]);
        let provider = MagiskProvider::new(&fake);
        let set = provider.query().expect("第二次查詢應成功");
        assert_eq!(set.uids, vec![10001]);
    }

    #[test]
    fn query_tries_next_binary_when_missing() {
        let fake = FakeShell::new(vec![
            FakeShell::missing(BINARIES[0], &["--sqlite", QUERY_ACTIVE]),
            ok_rule(BINARIES[1], QUERY_ACTIVE, "uid=10234\n"),
        ]);
        let provider = MagiskProvider::new(&fake);
        let set = provider.query().expect("應改用 magisk64");
        assert_eq!(set.uids, vec![10234]);
        assert_eq!(fake.calls().len(), 2);
    }

    #[test]
    fn query_reports_when_nothing_works() {
        let fake = FakeShell::new(vec![
            FakeShell::missing(BINARIES[0], &["--sqlite"]),
            FakeShell::missing(BINARIES[1], &["--sqlite"]),
            FakeShell::missing(BINARIES[2], &["--sqlite"]),
        ]);
        let provider = MagiskProvider::new(&fake);
        let err = provider.query().expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ERootListUnavailable);
        assert!(err.detail.get("cause").is_some());

        let fake = FakeShell::new(vec![]);
        let provider = MagiskProvider::new(&fake);
        let err = provider.query().expect_err("應失敗");
        assert_eq!(
            err.code,
            ErrorCode::ERootListUnavailable,
            "任何失敗都必須 fail-closed"
        );
    }

    #[test]
    fn timeout_is_reported_as_timeout() {
        let fake = FakeShell::new(vec![FakeRule {
            prog: BINARIES[0].to_string(),
            args: vec!["--sqlite".to_string(), QUERY_ACTIVE.to_string()],
            output: Ok(CommandOutput::timeout()),
        }]);
        let provider = MagiskProvider::new(&fake);
        let err = provider.query().expect_err("應失敗");
        assert_eq!(err.code, ErrorCode::ETimeout);
        assert_eq!(fake.calls().len(), 1, "逾時不應再試第二個查詢");
    }

    #[test]
    fn provider_kind_and_no_path() {
        let fake = FakeShell::new(vec![]);
        let provider = MagiskProvider::new(&fake);
        assert_eq!(provider.kind(), RootKind::Magisk);
        assert!(provider.allowlist_path().is_none(), "Magisk 沒有純文字清單");
    }
}
