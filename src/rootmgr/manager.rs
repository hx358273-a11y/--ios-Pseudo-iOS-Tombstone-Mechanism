//! Root 管理器包名偵測（**不硬編碼**，支援隱藏／隨機化包名）。
//!
//! 為什麼不能只靠硬編碼（契約 D33）：KernelSU 允許把管理器隨機改名，APatch／
//! FolkPatch 的管理器也不叫固定名字。若只認 `me.weishu.kernelsu`，改名後的機器
//! 會把「真正的管理器」當成一般 App 凍結掉，使用者就再也打不開管理器。
//!
//! 六道來源（依可靠度排序，全部只認「實際安裝」的套件）：
//! 1. `/data/adb/ksu/.dynamic_managers`（記錄允許當管理器的套件，含憑證資訊）
//! 2. `/data/adb/ap/manager_package`、`/data/adb/fp/manager_package`（純文字，權威）
//! 3. `ksud`／`apd`／`fpd` 二進位內的元件字串 `<pkg>.ui.MainActivity`
//! 4. 同上，JNI descriptor 形式 `L<pkg>/ui/MainActivity;`
//! 5. `known_managers.txt`（使用者自訂，格式 `<kind> <package>`）
//! 6. Magisk 固定包名 `com.topjohnwu.magisk`
//!
//! 安全特性：3/4/5 只在「該框架目錄真的存在」時執行，且結果必須出現在
//! `packages.list` 內；偽造同名 APK 無法讓自己變成管理器。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::util::fs;
use crate::util::valid_package;

use super::RootKind;

/// KernelSU 家族的管理器清單。
pub const KSU_DYNAMIC_MANAGERS: &str = "/data/adb/ksu/.dynamic_managers";
/// APatch／FolkPatch 的管理器包名檔。
pub const MANAGER_PACKAGE_FILES: [&str; 2] = [
    "/data/adb/ap/manager_package",
    "/data/adb/fp/manager_package",
];
/// KernelSU 家族的 daemon 執行檔。
pub const KSU_BINS: [&str; 3] = [
    "/data/adb/ksud",
    "/data/adb/ksu/bin/ksud",
    "/data/adb/ksu/ksud",
];
/// APatch／FolkPatch 的 daemon 執行檔。
pub const APATCH_BINS: [&str; 4] = [
    "/data/adb/apd",
    "/data/adb/ap/bin/apd",
    "/data/adb/fp/bin/fpd",
    "/data/adb/ap/bin/fpd",
];
/// Magisk 管理器的固定包名（官方 App，不會改名）。
pub const MAGISK_MANAGER_PACKAGE: &str = "com.topjohnwu.magisk";
/// FolkPatch 的預設管理器包名（`apd` 內建說明：manager identity defaults to
/// `me.yuki.folk`，並可被 `/data/adb/ap/manager_package` 覆蓋）。
pub const FOLKPATCH_DEFAULT_MANAGERS: [&str; 2] = ["me.yuki.folk", "me.bmax.apatch"];
/// 二進位掃描上限（`ksud` 約 3MB，留餘裕）。
pub const MAX_BINARY_BYTES: u64 = 16 * 1024 * 1024;
/// 管理包名檔讀取上限。
pub const MAX_TEXT_BYTES: u64 = 8 * 1024;

/// 管理器包名的來源（寫進 `probe` 與日誌，方便使用者回報）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagerSource {
    DynamicManagers,
    ManagerPackageFile,
    DaemonComponent,
    KnownList,
    MagiskFixed,
}

impl ManagerSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            ManagerSource::DynamicManagers => "dynamic_managers",
            ManagerSource::ManagerPackageFile => "manager_package",
            ManagerSource::DaemonComponent => "daemon_component",
            ManagerSource::KnownList => "known_list",
            ManagerSource::MagiskFixed => "magisk_fixed",
        }
    }
}

/// 一個被判定為「root 管理器」的套件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerInfo {
    pub kind: RootKind,
    /// `kernelsu` / `sukisu` / `apatch` / `folkpatch` / `magisk`
    pub brand: &'static str,
    pub package: String,
    pub source: ManagerSource,
}

/// 掃描所需的路徑集合（測試可自訂；生產用 [`ManagerProbe::android`]）。
#[derive(Debug, Clone)]
pub struct ManagerProbe {
    pub ksu_dir: PathBuf,
    pub apatch_dir: PathBuf,
    pub fp_dir: PathBuf,
    pub magisk_dir: PathBuf,
    pub dynamic_managers: PathBuf,
    pub manager_package_files: Vec<PathBuf>,
    pub ksu_bins: Vec<PathBuf>,
    pub apatch_bins: Vec<PathBuf>,
}

impl Default for ManagerProbe {
    fn default() -> Self {
        ManagerProbe {
            ksu_dir: PathBuf::from("/data/adb/ksu"),
            apatch_dir: PathBuf::from("/data/adb/ap"),
            fp_dir: PathBuf::from("/data/adb/fp"),
            magisk_dir: PathBuf::from("/data/adb/magisk"),
            dynamic_managers: PathBuf::from(KSU_DYNAMIC_MANAGERS),
            manager_package_files: MANAGER_PACKAGE_FILES.iter().map(PathBuf::from).collect(),
            ksu_bins: KSU_BINS.iter().map(PathBuf::from).collect(),
            apatch_bins: APATCH_BINS.iter().map(PathBuf::from).collect(),
        }
    }
}

impl ManagerProbe {
    /// 生產環境（Android 固定路徑）。
    pub fn android() -> Self {
        ManagerProbe::default()
    }

    /// 測試用：把所有路徑換到 `root` 底下。
    pub fn under(root: &Path) -> Self {
        let at = |suffix: &str| {
            let mut p = root.to_path_buf();
            p.push(suffix);
            p
        };
        ManagerProbe {
            ksu_dir: at("ksu"),
            apatch_dir: at("ap"),
            fp_dir: at("fp"),
            magisk_dir: at("magisk"),
            dynamic_managers: at("ksu/.dynamic_managers"),
            manager_package_files: vec![at("ap/manager_package"), at("fp/manager_package")],
            ksu_bins: vec![at("ksud")],
            apatch_bins: vec![at("apd")],
        }
    }
}

/// 從二進位位元組中抽出「管理器元件」對應的套件名。
///
/// 支援兩種形式：
/// - `<pkg>.ui.MainActivity`（Java 元件字串）
/// - `L<pkg>/ui/MainActivity;`（JNI descriptor）
pub fn components_in_binary(data: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    const COMPONENT: &[u8] = b".ui.MainActivity";
    const DESCRIPTOR: &[u8] = b"/ui/MainActivity;";

    // 形式一：以 `.ui.MainActivity` 結尾的字串，往前抓合法套件字元。
    for (pos, _) in data.windows(COMPONENT.len()).enumerate() {
        if &data[pos..pos + COMPONENT.len()] != COMPONENT {
            continue;
        }
        let mut start = pos;
        while start > 0 {
            let b = data[start - 1];
            if b.is_ascii_alphanumeric() || b == b'.' || b == b'_' {
                start -= 1;
            } else {
                break;
            }
        }
        if let Ok(text) = std::str::from_utf8(&data[start..pos]) {
            if valid_package(text) && !out.iter().any(|p| p == text) {
                out.push(text.to_string());
            }
        }
    }

    // 形式二：`Lcom/foo/Bar/ui/MainActivity;`。
    for (pos, _) in data.windows(DESCRIPTOR.len()).enumerate() {
        if &data[pos..pos + DESCRIPTOR.len()] != DESCRIPTOR {
            continue;
        }
        let mut start = pos;
        while start > 0 {
            let b = data[start - 1];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'/' {
                start -= 1;
            } else {
                break;
            }
        }
        let raw = String::from_utf8_lossy(&data[start..pos])
            .trim_start_matches('L')
            .to_string();
        let pkg = raw.replace('/', ".");
        if valid_package(&pkg) && !out.iter().any(|p| p == &pkg) {
            out.push(pkg);
        }
    }
    out
}

/// 從任意位元組資料中抽出「確實已安裝」的套件名。
///
/// 用於 `.dynamic_managers`（JSON 或二進位混合）與 FolkPatch 的 APK 路徑樣板。
pub fn installed_packages_in(data: &[u8], installed: &HashMap<String, u32>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let b = data[i];
        if b.is_ascii_alphanumeric() || b == b'.' || b == b'_' {
            let start = i;
            while i < data.len() {
                let c = data[i];
                if c.is_ascii_alphanumeric() || c == b'.' || c == b'_' {
                    i += 1;
                } else {
                    break;
                }
            }
            if i - start >= 5 {
                if let Ok(text) = std::str::from_utf8(&data[start..i]) {
                    if text.contains('.')
                        && valid_package(text)
                        && installed.contains_key(text)
                        && !out.iter().any(|p| p == text)
                    {
                        out.push(text.to_string());
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

/// 從 daemon 二進位內容推導 brand 與候選管理器包名。
fn managers_from_binaries(
    bins: &[PathBuf],
    installed: &HashMap<String, u32>,
    kind: RootKind,
) -> Vec<ManagerInfo> {
    for bin in bins {
        if !bin.is_file() {
            continue;
        }
        let Ok(data) = fs::read_bytes_capped(bin, MAX_BINARY_BYTES) else {
            continue;
        };
        let brand = brand_of(&data, kind);
        for pkg in components_in_binary(&data) {
            if installed.contains_key(&pkg) {
                return vec![ManagerInfo {
                    kind,
                    brand,
                    package: pkg,
                    source: ManagerSource::DaemonComponent,
                }];
            }
        }
        // FolkPatch 只把管理器寫在 APK 路徑樣板裡，沒有 MainActivity 元件。
        if kind == RootKind::FolkPatch || kind == RootKind::Apatch {
            if let Some(pkg) = installed_packages_in(&data, installed).into_iter().next() {
                return vec![ManagerInfo {
                    kind,
                    brand,
                    package: pkg,
                    source: ManagerSource::DaemonComponent,
                }];
            }
        }
    }
    Vec::new()
}

fn brand_of(data: &[u8], kind: RootKind) -> &'static str {
    match kind {
        RootKind::KernelSu => {
            if contains(data, b"SukiSU") || contains(data, b"sukisu") {
                "sukisu"
            } else if contains(data, b"KernelSU-Next") {
                "kernelsu_next"
            } else {
                "kernelsu"
            }
        }
        RootKind::KernelSuNext => "kernelsu_next",
        RootKind::SukiSu => "sukisu",
        RootKind::Apatch => {
            if contains(data, b"FolkPatch") {
                "folkpatch"
            } else {
                "apatch"
            }
        }
        RootKind::FolkPatch => "folkpatch",
        RootKind::Magisk => "magisk",
        RootKind::None => "unknown",
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || hay.len() < needle.len() {
        return false;
    }
    hay.windows(needle.len()).any(|w| w == needle)
}

/// 讀取純文字管理器包名檔（`manager_package`）。
fn read_manager_package(path: &Path, installed: &HashMap<String, u32>) -> Option<String> {
    let text = fs::read_string_capped(path, MAX_TEXT_BYTES).ok()?;
    let name = text.trim();
    // 檔案只有 root 可讀（權威來源）；即使當下 installed 對照表不完整，
    // 也要認出管理器，否則管理器會被當成一般 App 凍結（實機 Redmi 10C 回報）。
    let _ = installed;
    if valid_package(name) {
        Some(name.to_string())
    } else {
        None
    }
}

/// 從 FolkPatch 的 `sui/manager.json` 取出管理器包名。
///
/// 格式可能是物件（`{"package": …}`）或陣列；只要找得到合法且已安裝的包名即可。
pub fn manager_from_json(text: &str, installed: &HashMap<String, u32>) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
        let mut candidates: Vec<String> = Vec::new();
        let mut collect = |value: &serde_json::Value| {
            if let Some(text) = value.as_str() {
                if valid_package(text) {
                    candidates.push(text.to_string());
                }
            }
        };
        match &value {
            serde_json::Value::Object(map) => {
                for key in [
                    "package",
                    "package_name",
                    "packageName",
                    "manager",
                    "pkg",
                    "name",
                ] {
                    if let Some(inner) = map.get(key) {
                        collect(inner);
                    }
                }
                if let Some(serde_json::Value::Array(items)) = map.get("managers") {
                    for item in items {
                        collect(item);
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    collect(item);
                }
            }
            _ => {}
        }
        if let Some(found) = candidates.iter().find(|pkg| installed.contains_key(*pkg)) {
            return Some(found.clone());
        }
        if let Some(found) = candidates.first() {
            return Some(found.clone());
        }
    }
    // JSON 解析失敗時，退而求其次：抽出已安裝的包名 token。
    installed_packages_in(text.as_bytes(), installed)
        .into_iter()
        .next()
}

/// 偵測所有管理器。
///
/// `known` 是使用者自訂清單（`known_managers.txt` 已解析好的結果）。
pub fn detect_managers(
    probe: &ManagerProbe,
    installed: &HashMap<String, u32>,
    known: &[ManagerInfo],
) -> Vec<ManagerInfo> {
    let mut out: Vec<ManagerInfo> = Vec::new();
    let mut push = |info: ManagerInfo| {
        if !out.iter().any(|existing| existing.package == info.package) {
            out.push(info);
        }
    };

    // 1. KernelSU 家族
    if probe.ksu_dir.is_dir() {
        let mut found: Vec<ManagerInfo> = Vec::new();
        if let Ok(data) = fs::read_bytes_capped(&probe.dynamic_managers, MAX_TEXT_BYTES) {
            let brand = if contains(&data, b"sukisu") {
                "sukisu"
            } else {
                "kernelsu"
            };
            for pkg in installed_packages_in(&data, installed) {
                found.push(ManagerInfo {
                    kind: RootKind::KernelSu,
                    brand,
                    package: pkg,
                    source: ManagerSource::DynamicManagers,
                });
            }
        }
        if found.is_empty() {
            found = managers_from_binaries(&probe.ksu_bins, installed, RootKind::KernelSu);
        }
        for info in found {
            push(info);
        }
    }

    // 2. APatch／FolkPatch
    let apatch_present = probe.apatch_dir.is_dir();
    let fp_present = probe.fp_dir.is_dir();
    if apatch_present || fp_present {
        let kind = if fp_present && !apatch_present {
            RootKind::FolkPatch
        } else {
            RootKind::Apatch
        };
        let mut found: Option<ManagerInfo> = None;
        for path in &probe.manager_package_files {
            if let Some(pkg) = read_manager_package(path, installed) {
                found = Some(ManagerInfo {
                    kind,
                    brand: if kind == RootKind::FolkPatch {
                        "folkpatch"
                    } else {
                        "apatch"
                    },
                    package: pkg,
                    source: ManagerSource::ManagerPackageFile,
                });
                break;
            }
        }
        // 2b. FolkPatch：`/data/adb/ap/sui/manager.json`（apd 內建說明所指）
        if found.is_none() {
            let manager_json = probe.apatch_dir.join("sui/manager.json");
            if let Ok(text) = fs::read_string_capped(&manager_json, MAX_TEXT_BYTES) {
                if let Some(pkg) = manager_from_json(&text, installed) {
                    found = Some(ManagerInfo {
                        kind,
                        brand: if kind == RootKind::FolkPatch {
                            "folkpatch"
                        } else {
                            "apatch"
                        },
                        package: pkg,
                        source: ManagerSource::ManagerPackageFile,
                    });
                }
            }
        }
        // 2c. FolkPatch 預設管理器（安裝清單裡有才認）
        if found.is_none() {
            for candidate in FOLKPATCH_DEFAULT_MANAGERS {
                if installed.contains_key(candidate) {
                    found = Some(ManagerInfo {
                        kind: if candidate == "me.yuki.folk" {
                            RootKind::FolkPatch
                        } else {
                            kind
                        },
                        brand: if candidate == "me.yuki.folk" || kind == RootKind::FolkPatch {
                            "folkpatch"
                        } else {
                            "apatch"
                        },
                        package: candidate.to_string(),
                        source: ManagerSource::DaemonComponent,
                    });
                    break;
                }
            }
        }
        let info = found.or_else(|| {
            managers_from_binaries(&probe.apatch_bins, installed, kind)
                .into_iter()
                .next()
        });
        if let Some(mut info) = info {
            if info.kind == RootKind::Apatch && info.brand == "folkpatch" {
                info.kind = RootKind::FolkPatch;
            }
            push(info);
        }
    }

    // 3. Magisk（固定包名）
    let magisk_present = probe.magisk_dir.is_dir() || Path::new("/data/adb/magisk.db").exists();
    if magisk_present && installed.contains_key(MAGISK_MANAGER_PACKAGE) {
        push(ManagerInfo {
            kind: RootKind::Magisk,
            brand: "magisk",
            package: MAGISK_MANAGER_PACKAGE.to_string(),
            source: ManagerSource::MagiskFixed,
        });
    }

    // 4. 使用者自訂
    for info in known {
        push(info.clone());
    }

    out
}

/// 管理器對應的 uid（去重、排序）。
pub fn manager_uids(managers: &[ManagerInfo], installed: &HashMap<String, u32>) -> Vec<u32> {
    let mut set: BTreeSet<u32> = BTreeSet::new();
    for info in managers {
        if let Some(uid) = installed.get(&info.package) {
            set.insert(*uid);
        }
    }
    set.into_iter().collect()
}

/// 某個套件是否為管理器。
pub fn is_manager_package(package: &str, managers: &[ManagerInfo]) -> bool {
    managers.iter().any(|info| info.package == package)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed() -> HashMap<String, u32> {
        let mut map = HashMap::new();
        map.insert("com.example.manager".to_string(), 10234);
        map.insert("com.other.app".to_string(), 10235);
        map.insert(MAGISK_MANAGER_PACKAGE.to_string(), 10236);
        map.insert("me.yuki.folk".to_string(), 10237);
        map
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "itomb_mgr_{}_{}_{}",
            tag,
            std::process::id(),
            crate::util::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("目錄");
        dir
    }

    #[test]
    fn extracts_component_strings() {
        let mut data = Vec::new();
        data.extend_from_slice(b"\x00/com.example.manager.ui.MainActivity\x00");
        data.extend_from_slice(b"\x00Lcom/other/app/ui/MainActivity;\x00");
        data.extend_from_slice(b"\x00broken/ui/MainActivity;\x00");
        let found = components_in_binary(&data);
        assert!(
            found.contains(&"com.example.manager".to_string()),
            "{found:?}"
        );
        assert!(found.contains(&"com.other.app".to_string()), "{found:?}");
        // 單段名稱不是合法套件名（`broken` → 只有一段）。
        assert!(!found.iter().any(|p| p == "broken"), "{found:?}");
    }

    #[test]
    fn extracts_installed_packages_only() {
        let data = br#"[{"package":"com.example.manager"},{"package":"com.absent.app"}]"#;
        let found = installed_packages_in(data, &installed());
        assert_eq!(found, vec!["com.example.manager".to_string()]);

        // 下劃線或太短的字串不應被當成套件名。
        assert!(installed_packages_in(b"a_b c", &installed()).is_empty());
    }

    #[test]
    fn dynamic_managers_win_over_binary_scan() {
        let root = scratch("dynamic");
        std::fs::create_dir_all(root.join("ksu")).expect("ksu");
        std::fs::write(
            root.join("ksu/.dynamic_managers"),
            br#"{"package":"com.example.manager","sha256":"deadbeef"}"#,
        )
        .expect("寫入");
        // 同時放一個含「別的管理器」字串的 ksud，確認優先序。
        std::fs::write(root.join("ksud"), b".../com.other.app.ui.MainActivity\0").expect("ksud");

        let probe = ManagerProbe::under(&root);
        let managers = detect_managers(&probe, &installed(), &[]);
        assert_eq!(managers.len(), 1, "{managers:?}");
        assert_eq!(managers[0].package, "com.example.manager");
        assert_eq!(managers[0].source, ManagerSource::DynamicManagers);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn falls_back_to_binary_component() {
        let root = scratch("component");
        std::fs::create_dir_all(root.join("ksu")).expect("ksu");
        std::fs::write(
            root.join("ksud"),
            b"...\0com.example.manager.ui.MainActivity\0",
        )
        .expect("ksud");
        let probe = ManagerProbe::under(&root);
        let managers = detect_managers(&probe, &installed(), &[]);
        assert_eq!(managers.len(), 1);
        assert_eq!(managers[0].package, "com.example.manager");
        assert_eq!(managers[0].source, ManagerSource::DaemonComponent);
        assert_eq!(managers[0].brand, "kernelsu");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sukisu_brand_detected_from_binary() {
        let root = scratch("sukisu");
        std::fs::create_dir_all(root.join("ksu")).expect("ksu");
        std::fs::write(
            root.join("ksud"),
            b"SukiSU\x00com.example.manager.ui.MainActivity\x00",
        )
        .expect("ksud");
        let probe = ManagerProbe::under(&root);
        let managers = detect_managers(&probe, &installed(), &[]);
        assert_eq!(managers[0].brand, "sukisu");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apatch_manager_package_file_is_authoritative() {
        let root = scratch("apatch");
        std::fs::create_dir_all(root.join("ap")).expect("ap");
        std::fs::write(root.join("ap/manager_package"), "com.example.manager\n").expect("寫入");
        let probe = ManagerProbe::under(&root);
        let managers = detect_managers(&probe, &installed(), &[]);
        assert_eq!(managers.len(), 1);
        assert_eq!(managers[0].kind, RootKind::Apatch);
        assert_eq!(managers[0].package, "com.example.manager");
        assert_eq!(managers[0].source, ManagerSource::ManagerPackageFile);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_folkpatch_manager_from_sui_json_and_default() {
        let root = scratch("fp_mgr");
        std::fs::create_dir_all(root.join("ap/sui")).expect("dirs");
        let probe = ManagerProbe::under(&root);
        let mut installed = HashMap::new();
        installed.insert("me.yuki.folk".to_string(), 10276);

        std::fs::write(
            root.join("ap/sui/manager.json"),
            r#"{"package":"me.yuki.folk","uid":10276}"#,
        )
        .expect("json");
        let managers = detect_managers(&probe, &installed, &[]);
        assert!(
            managers.iter().any(|m| m.package == "me.yuki.folk"),
            "{managers:?}"
        );

        // 沒有 manager.json 時，FolkPatch 預設管理器仍要被認出（Redmi 10C 實機情境）。
        std::fs::remove_file(root.join("ap/sui/manager.json")).expect("remove");
        let managers = detect_managers(&probe, &installed, &[]);
        assert!(
            managers.iter().any(|m| m.package == "me.yuki.folk"),
            "{managers:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folkpatch_only_in_apk_path_snippet() {
        let root = scratch("folk");
        std::fs::create_dir_all(root.join("fp")).expect("fp");
        std::fs::write(
            root.join("apd"),
            br#"local apk_path=$(find /data/app -name "base.apk" -path "*/me.yuki.folk-*")"#,
        )
        .expect("apd");
        let probe = ManagerProbe::under(&root);
        let managers = detect_managers(&probe, &installed(), &[]);
        assert_eq!(managers.len(), 1, "{managers:?}");
        assert_eq!(managers[0].package, "me.yuki.folk");
        assert_eq!(managers[0].kind, RootKind::FolkPatch);
        assert_eq!(managers[0].source, ManagerSource::DaemonComponent);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn magisk_is_protected_when_installed() {
        let root = scratch("magisk");
        std::fs::create_dir_all(root.join("magisk")).expect("magisk");
        let probe = ManagerProbe::under(&root);
        let managers = detect_managers(&probe, &installed(), &[]);
        assert!(managers.iter().any(|m| m.package == MAGISK_MANAGER_PACKAGE));
        let uids = manager_uids(&managers, &installed());
        assert!(uids.contains(&10236));
        assert!(is_manager_package(MAGISK_MANAGER_PACKAGE, &managers));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn known_list_and_dedup() {
        let root = scratch("known");
        let probe = ManagerProbe::under(&root);
        let known = vec![ManagerInfo {
            kind: RootKind::KernelSu,
            brand: "kernelsu",
            package: "com.example.manager".to_string(),
            source: ManagerSource::KnownList,
        }];
        let managers = detect_managers(&probe, &installed(), &known);
        assert_eq!(managers.len(), 1);
        assert_eq!(managers[0].source, ManagerSource::KnownList);

        // 重複（同一套件）不得出現兩筆。
        let managers = detect_managers(&probe, &installed(), &[known[0].clone(), known[0].clone()]);
        assert_eq!(managers.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uninstalled_manager_package_is_ignored() {
        let root = scratch("uninstalled");
        std::fs::create_dir_all(root.join("ksu")).expect("ksu");
        std::fs::write(root.join("ksud"), b"com.absent.app.ui.MainActivity\0").expect("ksud");
        let probe = ManagerProbe::under(&root);
        let managers = detect_managers(&probe, &installed(), &[]);
        assert!(managers.is_empty(), "未安裝的套件不可被當成管理器");
        let _ = std::fs::remove_dir_all(&root);
    }
}
