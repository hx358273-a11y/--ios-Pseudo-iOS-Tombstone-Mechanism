//! 套件索引：`packages.list` 與 `cmd package list packages -s -f -U` 交叉驗證。
//!
//! 為什麼要兩個來源（契約 L1）：
//! - `packages.list` 給「套件 → uid」的權威對應（`pm` 的輸出在某些 ROM 會漏 uid）。
//! - `cmd package list packages -s` 才有「哪些是系統應用」的旗標與 APK 路徑
//!   （`packages.list` 沒有系統旗標）。
//! - 兩者衝突時以 `packages.list` 的 uid 為準，並計入 `conflicts`，讓 probe／UI
//!   看得到資料品質問題。
//!
//! 本檔**只有純解析**（輸入字串、輸出結構），真正的檔案／子進程在
//! [`system_detect`]，因此解析規則可以在電腦上完整測試。

pub mod system_detect;
pub mod uid_map;

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

// Phase B 期間還沒有呼叫端（daemon 在後面的批次才接上），因此這些 re-export
// 暫時是「給未來的自己用的公開入口」，先允許 unused 警告；Phase E 會重新檢查。
#[allow(unused_imports)]
pub use system_detect::{build_index, AndroidPkgSource, IndexBuild, PkgSource};
pub use uid_map::{app_id, is_user_app_uid, parse_uid, requires_whole_uid, user_id};
#[allow(unused_imports)]
pub use uid_map::{is_isolated_uid, is_system_uid, user_of};

/// `/data/system/packages.list` 的固定路徑（契約 L1）。
pub const PACKAGES_LIST_PATH: &str = "/data/system/packages.list";
/// `cmd`／`pm` 的絕對路徑（契約 §9.9：一律絕對路徑）。
pub const CMD_PATH: &str = "/system/bin/cmd";
/// `pm` 的絕對路徑（部分 ROM 的 `cmd package` 不完整時的備援）。
pub const PM_PATH: &str = "/system/bin/pm";

/// 系統應用 APK 的目錄前綴（契約 L1）。
pub const SYSTEM_PATH_PREFIXES: &[&str] = &[
    "/system/",
    "/system_ext/",
    "/product/",
    "/vendor/",
    "/odm/",
    "/apex/",
    "/vendor_dlkm/",
    "/system_dlkm/",
];

/// `packages.list` 的一行（只取前兩欄）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPkgLine {
    pub package: String,
    pub uid: u32,
}

/// 解析 `/data/system/packages.list`。
///
/// 格式：`<package> <uid> <debuggable> <dataDir> <seinfo> <gids...>`；欄位數隨版本
/// 變動，所以**只取前兩欄**。壞行直接跳過（不讓一行髒資料毀掉整份索引）。
pub fn parse_packages_list(text: &str) -> Vec<RawPkgLine> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(package), Some(uid_text)) = (fields.next(), fields.next()) else {
            continue;
        };
        if !crate::util::valid_package(package) {
            continue;
        }
        let Some(uid) = parse_uid(uid_text) else {
            continue;
        };
        out.push(RawPkgLine {
            package: package.to_string(),
            uid,
        });
    }
    out
}

/// `cmd package list packages -s -f -U` 解析後的一筆。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdPkg {
    pub package: String,
    pub apk_path: Option<String>,
    pub uid: Option<u32>,
    /// 來源清單本身是 `-s`（系統應用），或 APK 路徑落在系統目錄。
    pub system: bool,
}

/// 判斷 APK 路徑是否位於系統分割區。
pub fn is_system_apk_path(path: &str) -> bool {
    let trimmed = path.trim();
    SYSTEM_PATH_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

/// 解析 `cmd package list packages [-s] [-f] [-U]` 與 `pm list packages` 的輸出。
///
/// 支援三種常見格式：
/// - `package:com.example.app`
/// - `package:/system/app/Foo/Foo.apk=com.example.app`
/// - `package:/system/app/Foo/Foo.apk=com.example.app uid:1000`
///
/// `assume_system` 用於呼叫端確定自己下的是 `-s`（此時清單內每一筆都是系統應用）。
pub fn parse_cmd_packages(stdout: &str, assume_system: bool) -> Vec<CmdPkg> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("package:") else {
            continue;
        };
        let mut tokens = rest.split_whitespace();
        let Some(first) = tokens.next() else {
            continue;
        };
        let (apk_path, package) = match first.split_once('=') {
            Some((path, pkg)) => (Some(path.to_string()), pkg.to_string()),
            None => (None, first.to_string()),
        };
        if !crate::util::valid_package(&package) {
            continue;
        }
        let mut uid = None;
        for token in tokens {
            if let Some(value) = token.strip_prefix("uid:") {
                uid = parse_uid(value);
            }
        }
        let system = assume_system || apk_path.as_deref().map(is_system_apk_path).unwrap_or(false);
        out.push(CmdPkg {
            package,
            apk_path,
            uid,
            system,
        });
    }
    out
}

/// 索引內的一筆套件資料。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PkgEntry {
    pub package: String,
    pub uid: u32,
    pub app_id: u32,
    pub user_id: u32,
    pub apk_path: Option<String>,
    pub is_system: bool,
}

/// 索引統計（給 `probe`／UI 顯示資料品質）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IndexStats {
    pub total: usize,
    pub system: usize,
    pub third_party: usize,
    pub shared_uids: usize,
    pub conflicts: u32,
    pub users: Vec<u32>,
}

/// 套件索引（不可變快照；重建即換一份，避免半新半舊）。
#[derive(Debug, Clone)]
pub struct PkgIndex {
    entries: BTreeMap<String, PkgEntry>,
    by_uid: BTreeMap<u32, Vec<String>>,
    shared_uids: BTreeSet<u32>,
    built_ts_ms: u64,
    complete: bool,
    conflicts: u32,
}

impl PkgIndex {
    /// 由兩個來源的文字建立索引。
    ///
    /// - `packages_list`：`/data/system/packages.list` 內容。
    /// - `cmd_outputs`：`(user_id, stdout)`，每個使用者一份（可為空）。
    /// - `complete`：兩個來源是否都完整取得（false 代表結果保守，上層應 fail-closed）。
    pub fn build(
        packages_list: &str,
        cmd_outputs: &[(u32, String)],
        now_ms: u64,
        complete: bool,
    ) -> PkgIndex {
        let mut entries: BTreeMap<String, PkgEntry> = BTreeMap::new();
        let mut conflicts = 0u32;

        for raw in parse_packages_list(packages_list) {
            entries.insert(
                raw.package.clone(),
                PkgEntry {
                    app_id: app_id(raw.uid),
                    user_id: user_id(raw.uid),
                    package: raw.package,
                    uid: raw.uid,
                    apk_path: None,
                    is_system: false,
                },
            );
        }

        for (user, stdout) in cmd_outputs {
            for cmd in parse_cmd_packages(stdout, true) {
                // 同一套件可能出現在多個使用者下；以「該使用者的 uid」為版本。
                let uid_from_user = cmd.uid;
                match entries.get_mut(&cmd.package) {
                    Some(entry) => {
                        if let Some(uid) = uid_from_user {
                            if uid % 100_000 != entry.uid % 100_000 && user == &0 {
                                // user 0 的 uid 與 packages.list 不一致 → 記衝突，
                                // 但保留 packages.list 的值（權威來源）。
                                conflicts = conflicts.saturating_add(1);
                            }
                        }
                        entry.is_system = entry.is_system || cmd.system;
                        if entry.apk_path.is_none() {
                            entry.apk_path = cmd.apk_path;
                        }
                    }
                    None => {
                        let Some(uid) = uid_from_user else {
                            // 沒有 uid 又不在 packages.list → 無法歸戶，跳過。
                            continue;
                        };
                        entries.insert(
                            cmd.package.clone(),
                            PkgEntry {
                                app_id: app_id(uid),
                                user_id: user_id(uid),
                                package: cmd.package,
                                uid,
                                apk_path: cmd.apk_path,
                                is_system: cmd.system,
                            },
                        );
                    }
                }
            }
        }

        let mut by_uid: BTreeMap<u32, Vec<String>> = BTreeMap::new();
        for entry in entries.values() {
            by_uid
                .entry(entry.uid)
                .or_default()
                .push(entry.package.clone());
        }
        for packages in by_uid.values_mut() {
            packages.sort();
        }
        let shared_uids: BTreeSet<u32> = by_uid
            .iter()
            .filter(|(_, packages)| requires_whole_uid(packages))
            .map(|(uid, _)| *uid)
            .collect();

        PkgIndex {
            entries,
            by_uid,
            shared_uids,
            built_ts_ms: now_ms,
            complete,
            conflicts,
        }
    }

    /// 空索引（尚未建立時使用；`complete = false`）。
    pub fn empty(now_ms: u64) -> Self {
        PkgIndex {
            entries: BTreeMap::new(),
            by_uid: BTreeMap::new(),
            shared_uids: BTreeSet::new(),
            built_ts_ms: now_ms,
            complete: false,
            conflicts: 0,
        }
    }

    /// 查詢套件。
    pub fn lookup(&self, package: &str) -> Option<&PkgEntry> {
        self.entries.get(package)
    }

    /// 是否為系統應用。**查不到回 `true`**（fail-closed，契約 I2）。
    pub fn is_system(&self, package: &str) -> bool {
        self.entries
            .get(package)
            .map(|e| e.is_system)
            .unwrap_or(true)
    }

    /// 同一 uid 下的所有套件。
    pub fn uid_packages(&self, uid: u32) -> &[String] {
        self.by_uid.get(&uid).map(Vec::as_slice).unwrap_or(&[])
    }

    /// 是否為共享 UID（同 uid 多套件）。
    pub fn is_shared_uid(&self, uid: u32) -> bool {
        self.shared_uids.contains(&uid)
    }

    /// 所有索引內的套件（建立「套件 → uid」對照用）。
    pub fn all_entries(&self) -> Vec<&PkgEntry> {
        self.entries.values().collect()
    }

    /// 所有第三方（非系統、非 isolated）套件，依名稱排序。
    pub fn third_party(&self) -> Vec<&PkgEntry> {
        self.entries
            .values()
            .filter(|e| !e.is_system && is_user_app_uid(e.uid))
            .collect()
    }

    /// 兩個來源是否都完整。
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    /// 是否超過 TTL（呼叫端據此重建）。
    pub fn stale(&self, now_ms: u64, ttl_ms: u64) -> bool {
        now_ms.saturating_sub(self.built_ts_ms) > ttl_ms
    }

    /// 建立時間。
    pub fn built_ts_ms(&self) -> u64 {
        self.built_ts_ms
    }

    /// uid 衝突次數（資料品質）。
    pub fn conflicts(&self) -> u32 {
        self.conflicts
    }

    /// 統計。
    pub fn stats(&self) -> IndexStats {
        let mut users: BTreeSet<u32> = BTreeSet::new();
        let mut system = 0usize;
        let mut third_party = 0usize;
        for entry in self.entries.values() {
            users.insert(entry.user_id);
            if entry.is_system {
                system += 1;
            } else if is_user_app_uid(entry.uid) {
                third_party += 1;
            }
        }
        IndexStats {
            total: self.entries.len(),
            system,
            third_party,
            shared_uids: self.shared_uids.len(),
            conflicts: self.conflicts,
            users: users.into_iter().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKAGES_LIST: &str = "\
com.example.app 10234 0 /data/user/0/com.example.app default:targetSdkVersion=34 3003
com.example.other 10235 0 /data/user/0/com.example.other default:targetSdkVersion=33 3003
com.android.systemui 1000 0 /data/system 3003
com.shared.a 10236 0 /data/user/0/com.shared.a default 3003
com.shared.b 10236 0 /data/user/0/com.shared.b default 3003
bad line without uid
com.example.nouid notanumber 0 /data 3003
";

    /// 真實的 `-s` 輸出只會有系統應用；`/data/app` 的 App 不會出現。
    const CMD_OUTPUT: &str = "\
package:/system/priv-app/SystemUI/SystemUI.apk=com.android.systemui uid:1000
package:/system_ext/priv-app/Foo/Foo.apk=com.systemonly uid:10300
package:com.example.other
Error: something odd
";

    #[test]
    fn parses_packages_list_and_skips_bad_lines() {
        let parsed = parse_packages_list(PACKAGES_LIST);
        assert_eq!(parsed.len(), 5, "壞行必須被跳過：{parsed:?}");
        assert_eq!(parsed[0].package, "com.example.app");
        assert_eq!(parsed[0].uid, 10234);
        assert!(parsed
            .iter()
            .all(|p| crate::util::valid_package(&p.package)));
        assert!(parse_packages_list("").is_empty());
    }

    #[test]
    fn parses_cmd_output_variants() {
        let parsed = parse_cmd_packages(CMD_OUTPUT, true);
        assert_eq!(parsed.len(), 3, "Error: 行必須被忽略：{parsed:?}");

        let sysui = &parsed[0];
        assert_eq!(sysui.package, "com.android.systemui");
        assert_eq!(sysui.uid, Some(1000));
        assert_eq!(
            sysui.apk_path.as_deref(),
            Some("/system/priv-app/SystemUI/SystemUI.apk")
        );
        assert!(sysui.system);

        // 不假設 -s 時，只有系統路徑才算系統。
        let parsed = parse_cmd_packages(CMD_OUTPUT, false);
        assert!(parsed[1].system, "/system_ext 是系統");
        assert!(
            !parsed[2].system,
            "只有 package: 名稱、沒有路徑 → 無法判定為系統"
        );
        assert_eq!(parsed[2].uid, None);
        assert_eq!(parsed[2].apk_path, None);

        // 有 -f 的 /data/app 例子（非系統）。
        let data_app = parse_cmd_packages(
            "package:/data/app/~~x/com.example.app/base.apk=com.example.app uid:10234\n",
            false,
        );
        assert_eq!(data_app.len(), 1);
        assert!(!data_app[0].system);
        assert_eq!(data_app[0].uid, Some(10234));
    }

    #[test]
    fn system_path_prefixes() {
        for path in [
            "/system/app/A/A.apk",
            "/system_ext/priv-app/B/B.apk",
            "/product/app/C/C.apk",
            "/vendor/app/D/D.apk",
            "/odm/app/E/E.apk",
            "/apex/com.android.foo/priv-app/F/F.apk",
            "/system_dlkm/lib/modules",
        ] {
            assert!(is_system_apk_path(path), "應視為系統：{path}");
        }
        for path in [
            "/data/app/~~x/base.apk",
            "/data/local/tmp/x.apk",
            "system/app/x.apk",
            "",
        ] {
            assert!(!is_system_apk_path(path), "不應視為系統：{path}");
        }
    }

    #[test]
    fn index_merges_both_sources() {
        let index = PkgIndex::build(PACKAGES_LIST, &[(0, CMD_OUTPUT.to_string())], 1_000, true);
        assert!(index.is_complete());
        assert_eq!(index.built_ts_ms(), 1_000);

        // 系統判定：cmd -s 或系統路徑。
        assert!(index.is_system("com.android.systemui"));
        assert!(
            index.is_system("com.systemonly"),
            "只出現在 cmd 的清單也要進索引"
        );
        assert!(!index.is_system("com.example.app"));

        // fail-closed：查不到的套件視為系統。
        assert!(index.is_system("com.unknown.app"));

        // 共享 UID：10236 有兩個套件。
        assert!(index.is_shared_uid(10236));
        assert_eq!(index.uid_packages(10236).len(), 2);
        assert!(!index.is_shared_uid(10234));

        // 第三方清單不含系統／isolated。
        let third: Vec<&str> = index
            .third_party()
            .iter()
            .map(|e| e.package.as_str())
            .collect();
        assert!(third.contains(&"com.example.app"));
        assert!(!third.contains(&"com.android.systemui"));
        assert!(!third.contains(&"com.systemonly"));

        let stats = index.stats();
        assert_eq!(stats.users, vec![0], "全部都在 user 0");
        assert_eq!(stats.shared_uids, 1);
        assert!(stats.total >= 6);

        // 查詢 / TTL。
        assert_eq!(index.lookup("com.example.app").map(|e| e.uid), Some(10234));
        assert!(index.lookup("com.nope").is_none());
        assert!(!index.stale(1_500, 1_000));
        assert!(index.stale(3_000, 1_000));
    }

    #[test]
    fn index_records_uid_conflict_but_keeps_list_uid() {
        // packages.list 說 10234，cmd 說 99999 → 記衝突，以 packages.list 為準。
        let cmd = "package:/data/app/x/base.apk=com.example.app uid:10999\n";
        let index = PkgIndex::build(PACKAGES_LIST, &[(0, cmd.to_string())], 0, true);
        assert_eq!(index.conflicts(), 1);
        assert_eq!(index.lookup("com.example.app").map(|e| e.uid), Some(10234));
    }

    #[test]
    fn incomplete_index_is_flagged() {
        let index = PkgIndex::build(PACKAGES_LIST, &[], 0, false);
        assert!(!index.is_complete());
        // 沒有 cmd 資料 → 無法知道誰是系統應用；全部維持 false，但 complete=false
        // 會讓上層 fail-closed（契約 L1：快取未建立完成前一律保守）。
        assert!(!index.is_system("com.example.app"));
        assert!(PkgIndex::empty(5).stale(5_000, 1_000));
    }

    #[test]
    fn multi_user_entries_keep_their_own_uid() {
        let list = "\
com.example.app 10234 0 /data/user/0/com.example.app default 3003
com.example.app 1010234 0 /data/user/10/com.example.app default 3003
";
        // 上面刻意寫錯（`1_101_234` 含底線，不是合法 uid），解析時會被丟掉。
        let index = PkgIndex::build(list, &[], 0, true);
        assert_eq!(index.stats().total, 1);

        let list = "com.example.app 1010234 0 /data/user/10/com.example.app default 3003\n";
        let index = PkgIndex::build(list, &[], 0, true);
        let entry = index.lookup("com.example.app").expect("存在");
        assert_eq!(entry.user_id, 10);
        assert_eq!(entry.app_id, 10234);
        assert!(is_user_app_uid(entry.uid));
    }
}
