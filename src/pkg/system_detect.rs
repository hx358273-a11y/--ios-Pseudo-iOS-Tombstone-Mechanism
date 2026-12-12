//! 套件資料來源：讀 `/data/system/packages.list` 與執行 `cmd package list`。
//!
//! 這一層是「唯一」碰檔案與子進程的地方；[`PkgIndex`](super::PkgIndex) 只吃字串，
//! 所以解析邏輯可以完全離線測試。
//!
//! 契約對照：§4.6（`PkgSource`）、§7.2 L1（TTL 60s + mtime 變更即重建）、
//! §9.9（`cmd` 只在決策時刻用、TTL 快取、限速）。

use std::path::{Path, PathBuf};

use crate::error::{AppError, ErrorCode, Result};
use crate::model::Issue;
use crate::util::fs;
use crate::util::shell::Shell;

use super::{app_id, user_id, PkgIndex, CMD_PATH};

/// 套件資料來源（可注入，供過濾器與測試使用）。
pub trait PkgSource {
    /// `/data/system/packages.list` 的內容。
    fn packages_list(&self) -> Result<String>;
    /// 指定使用者的 `cmd package list packages -s -f -U` 輸出。
    fn system_packages(&self, user: u32) -> Result<String>;
}

/// 索引建立結果：索引本體 + 需要顯示在 UI 的問題。
pub struct IndexBuild {
    pub index: PkgIndex,
    pub issues: Vec<Issue>,
}

/// 真實來源：讀固定路徑、用 [`Shell`] 執行 `cmd`。
pub struct AndroidPkgSource<'a> {
    shell: &'a dyn Shell,
    packages_list_path: PathBuf,
    cmd_timeout_ms: u64,
}

impl<'a> AndroidPkgSource<'a> {
    /// 使用 Android 預設路徑。
    pub fn new(shell: &'a dyn Shell) -> Self {
        AndroidPkgSource {
            shell,
            packages_list_path: PathBuf::from(super::PACKAGES_LIST_PATH),
            cmd_timeout_ms: 20_000,
        }
    }

    /// 測試／備援：自訂 `packages.list` 路徑與逾時。
    pub fn with_path(shell: &'a dyn Shell, path: impl Into<PathBuf>, timeout_ms: u64) -> Self {
        AndroidPkgSource {
            shell,
            packages_list_path: path.into(),
            cmd_timeout_ms: timeout_ms,
        }
    }

    /// 目前使用的 `packages.list` 路徑。
    pub fn path(&self) -> &Path {
        &self.packages_list_path
    }
}

impl PkgSource for AndroidPkgSource<'_> {
    fn packages_list(&self) -> Result<String> {
        fs::read_string_capped(&self.packages_list_path, fs::MAX_MEDIUM)
    }

    fn system_packages(&self, user: u32) -> Result<String> {
        let user_text = user.to_string();
        let out = self.shell.run(
            CMD_PATH,
            &[
                "package",
                "list",
                "packages",
                "-s",
                "-f",
                "-U",
                "--user",
                user_text.as_str(),
            ],
            self.cmd_timeout_ms,
        )?;
        if !out.ok {
            return Err(AppError::new(
                ErrorCode::EPkgCacheStale,
                format!("cmd package list 失敗（user {user}）：{}", out.first_line()),
            )
            .with_detail("user", serde_json::json!(user))
            .with_detail("code", serde_json::json!(out.code))
            .with_detail("timed_out", serde_json::json!(out.timed_out)));
        }
        Ok(out.stdout)
    }
}

/// 從 `packages.list` 推導有哪些使用者（`max(uid)/100000`），最多 32 個。
///
/// 不用 `cmd user list`：那條指令在部分 ROM 需要額外權限，而 `packages.list`
/// 本來就已經包含所有使用者安裝的 App。
pub fn users_from_list(text: &str) -> Vec<u32> {
    let mut max_user = 0u32;
    for raw in super::parse_packages_list(text) {
        max_user = max_user.max(user_id(raw.uid));
    }
    (0..=max_user.min(31)).collect()
}

/// 建立完整索引。
///
/// 任何一個使用者查詢失敗都不會讓整份索引失效，但會：
/// 1. 把 `complete` 設為 `false`（上層 fail-closed）；
/// 2. 產生一筆 `pkg_cache_stale` 問題給 UI 顯示。
pub fn build_index(source: &dyn PkgSource, now_ms: u64) -> IndexBuild {
    let mut issues = Vec::new();
    let list = match source.packages_list() {
        Ok(text) => Some(text),
        Err(err) => {
            issues.push(Issue::error(
                crate::model::IssueCode::PkgCacheStale,
                format!("讀取 packages.list 失敗：{}", err.message),
            ));
            None
        }
    };
    let Some(list) = list else {
        return IndexBuild {
            index: PkgIndex::empty(now_ms),
            issues,
        };
    };

    let mut outputs: Vec<(u32, String)> = Vec::new();
    let mut complete = true;
    for user in users_from_list(&list) {
        match source.system_packages(user) {
            Ok(stdout) => outputs.push((user, stdout)),
            Err(err) => {
                complete = false;
                issues.push(Issue::warn(
                    crate::model::IssueCode::PkgCacheStale,
                    format!("user {user} 的系統套件清單不可用：{}", err.message),
                ));
            }
        }
    }

    let index = PkgIndex::build(&list, &outputs, now_ms, complete);
    let stats = index.stats();
    if stats.total == 0 {
        issues.push(Issue::error(
            crate::model::IssueCode::PkgCacheStale,
            "套件索引為空（packages.list 可能不是預期格式）",
        ));
    }
    if index.conflicts() > 0 {
        issues.push(Issue::warn(
            crate::model::IssueCode::PkgCacheStale,
            format!(
                "{} 個套件的 uid 在兩個來源之間不一致（已採 packages.list）",
                index.conflicts()
            ),
        ));
    }
    IndexBuild { index, issues }
}

/// 由 `(套件, uid)` 快速建立 `PkgEntry`（pkg 模組內部用；測試也方便）。
pub(crate) fn entry(package: &str, uid: u32, is_system: bool) -> super::PkgEntry {
    super::PkgEntry {
        package: package.to_string(),
        uid,
        app_id: app_id(uid),
        user_id: user_id(uid),
        apk_path: None,
        is_system,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::shell::{FakeRule, FakeShell};

    /// 只有 user 0 的資料（多用戶的推導另有測試）。
    const LIST: &str = "\
com.example.app 10234 0 /data/user/0/com.example.app default 3003
com.android.systemui 1000 0 /data/system 3003
com.example.other 10235 0 /data/user/0/com.example.other default 3003
";

    fn temp_list(content: &str, tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "itomb_pkg_{}_{}_{}",
            tag,
            std::process::id(),
            crate::util::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建立目錄");
        let path = dir.join("packages.list");
        std::fs::write(&path, content).expect("寫入");
        path
    }

    fn cmd_ok(user: &str) -> FakeRule {
        FakeShell::ok(
            CMD_PATH,
            &[
                "package", "list", "packages", "-s", "-f", "-U", "--user", user,
            ],
            "package:/system/priv-app/SystemUI/SystemUI.apk=com.android.systemui uid:1000\n",
        )
    }

    #[test]
    fn users_derived_from_uids() {
        assert_eq!(users_from_list(LIST), vec![0], "只有 user 0");
        // user 1 的 uid = 100000 + 10234。
        let list = "com.example.app 10234 0 /data 3003\ncom.example.w 110234 0 /data 3003\n";
        assert_eq!(users_from_list(list), vec![0, 1], "推導到 user 1");
        // 含底線的非法 uid 會被丟棄。
        let bad = "com.example.w 1_1012 0 /data 3003\ncom.example.x 10234 0 /data 3003\n";
        assert_eq!(users_from_list(bad), vec![0]);
        assert_eq!(users_from_list(""), vec![0], "空清單也要有 user 0");
    }

    #[test]
    fn builds_index_from_both_sources() {
        let path = temp_list(LIST, "both");
        let fake = FakeShell::new(vec![cmd_ok("0")]);
        let source = AndroidPkgSource::with_path(&fake, &path, 1_000);
        let built = build_index(&source, 500);
        assert!(built.index.is_complete(), "兩個來源都成功");
        assert!(built.issues.is_empty(), "{:?}", built.issues);
        assert!(built.index.is_system("com.android.systemui"));
        assert!(!built.index.is_system("com.example.app"));
        assert_eq!(
            built.index.lookup("com.example.app").map(|e| e.uid),
            Some(10234)
        );
        assert!(built.index.stale(1_000, 400));
        assert_eq!(fake.calls().len(), 1, "只應查一次 user 0");
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn missing_packages_list_yields_empty_index_and_issue() {
        let fake = FakeShell::new(vec![]);
        let missing = PathBuf::from("/nonexistent/itombstone/packages.list");
        let source = AndroidPkgSource::with_path(&fake, &missing, 1_000);
        let built = build_index(&source, 0);
        assert!(!built.index.is_complete());
        assert_eq!(built.index.stats().total, 0);
        assert_eq!(built.issues.len(), 1);
        assert_eq!(built.issues[0].code, crate::model::IssueCode::PkgCacheStale);
        assert!(fake.calls().is_empty(), "讀不到清單就不該 spawn cmd");
    }

    #[test]
    fn failing_cmd_marks_incomplete_but_keeps_entries() {
        let path = temp_list(LIST, "failcmd");
        let fake = FakeShell::new(vec![FakeShell::fail(
            CMD_PATH,
            &[
                "package", "list", "packages", "-s", "-f", "-U", "--user", "0",
            ],
            1,
            "Error: java.lang.SecurityException",
        )]);
        let source = AndroidPkgSource::with_path(&fake, &path, 1_000);
        let built = build_index(&source, 0);
        assert!(!built.index.is_complete(), "cmd 失敗 → 不完整");
        assert_eq!(built.index.stats().total, 3, "packages.list 的資料仍要保留");
        assert_eq!(built.issues.len(), 1);
        assert!(
            !built.index.is_system("com.example.app"),
            "沒有 cmd 資料時只知道路徑"
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn missing_cmd_binary_is_reported() {
        let path = temp_list(LIST, "nocmd");
        let fake = FakeShell::new(vec![FakeShell::missing(CMD_PATH, &["package"])]);
        let source = AndroidPkgSource::with_path(&fake, &path, 1_000);
        let built = build_index(&source, 0);
        assert!(!built.index.is_complete());
        assert!(built.issues.iter().any(|i| i.message.contains("不可用")));
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }
}
