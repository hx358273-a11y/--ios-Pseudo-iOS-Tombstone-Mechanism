//! Root 授權清單與管理器偵測（契約 §9.7、D33）。
//!
//! 這一層回答兩個問題：
//! 1. **哪些 uid 被 root 管理器授權？** → L2 白名單繼承（fail-closed）。
//! 2. **哪個套件是 root 管理器？** → L1/L2 硬保護（永不凍結）。
//!
//! 三個框架的資料格式差異極大（KernelSU 二進位、APatch CSV、Magisk SQLite），
//! 因此各自一個檔案，`mod.rs` 只負責「選對 provider」與「失敗時長什麼樣」。
//!
//! 失敗語意（契約 L2）：任何解析失敗 → [`RootState::unavailable`] 有值、
//! `granted` 為空，呼叫端**不得**把它當成「沒有任何 root 授權」而繼續凍結；
//! 只能凍結 `allow_freeze_confirmed=true` 的 App。

pub mod apatch;
pub mod ksu;
pub mod magisk;
pub mod manager;

use std::collections::HashMap;
use std::path::Path;

use crate::error::{ErrorCode, Result};
use crate::model::{app_id, RootKind};
use crate::util::fs;
use crate::util::shell::Shell;

pub use manager::{
    detect_managers, is_manager_package, manager_uids, ManagerInfo, ManagerProbe, ManagerSource,
};

/// `known_managers.txt` 的預設路徑（使用者自訂補充清單）。
pub const KNOWN_MANAGERS_PATH: &str = "/data/adb/itombstone_pro/config/known_managers.txt";
/// `known_managers.txt` 讀取上限。
pub const KNOWN_MANAGERS_MAX_BYTES: u64 = 32 * 1024;

/// 一份授權集合。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrantedSet {
    /// 被授權的 uid（已排序去重）。
    pub uids: Vec<u32>,
    /// `(套件名, uid)`；解析不出套件名時可能為空（但 uid 仍在 `uids` 內）。
    pub packages: Vec<(String, u32)>,
    /// 解析器對應的格式版本（KernelSU 的檔案版本；其他框架為 0/1）。
    pub parser_version: u16,
}

impl GrantedSet {
    /// 空集合。
    pub fn empty(parser_version: u16) -> Self {
        GrantedSet {
            uids: Vec::new(),
            packages: Vec::new(),
            parser_version,
        }
    }

    /// 是否沒有任何授權。
    pub fn is_empty(&self) -> bool {
        self.uids.is_empty()
    }

    /// 某個 uid 是否被授權（以 `app_id` 比較，跨使用者／工作資料夾都成立）。
    pub fn contains_uid(&self, uid: u32) -> bool {
        let aid = app_id(uid);
        self.uids.iter().any(|u| app_id(*u) == aid)
    }

    /// 某個套件是否被授權。
    pub fn contains_package(&self, package: &str) -> bool {
        self.packages.iter().any(|(p, _)| p == package)
    }
}

/// 各框架的授權清單提供者。
pub trait RootProvider {
    fn kind(&self) -> RootKind;
    fn allowlist_path(&self) -> Option<&Path>;
    /// `(mtime_ms, size)`；不可得回 `None`（例如 Magisk 需查 db 而不一定存在）。
    fn fingerprint(&self) -> Option<(i64, u64)>;
    /// 讀取並解析；解析失敗必須回 `Err`（呼叫端 fail-closed）。
    fn list_granted_uids(&self) -> Result<GrantedSet>;
}

/// 一次載入的完整結果。
#[derive(Debug, Clone)]
pub struct RootState {
    pub kind: RootKind,
    pub granted: GrantedSet,
    pub managers: Vec<ManagerInfo>,
    /// `Some(原因)` 代表清單不可用（L2 必須 fail-closed）。
    pub unavailable: Option<String>,
    pub fingerprint: Option<(i64, u64)>,
}

impl RootState {
    /// 空的失敗狀態（沒有 root 管理器）。
    pub fn none() -> Self {
        RootState {
            kind: RootKind::None,
            granted: GrantedSet::empty(0),
            managers: Vec::new(),
            unavailable: None,
            fingerprint: None,
        }
    }

    /// 清單是否可用。
    pub fn is_available(&self) -> bool {
        self.unavailable.is_none()
    }

    /// 該 uid 是否被授權。
    pub fn is_granted_uid(&self, uid: u32) -> bool {
        self.granted.contains_uid(uid)
    }

    /// 該套件是否被授權。
    pub fn is_granted_package(&self, package: &str) -> bool {
        self.granted.contains_package(package)
    }

    /// 管理器套件清單（UI／L1 用）。
    pub fn manager_packages(&self) -> Vec<&str> {
        self.managers.iter().map(|m| m.package.as_str()).collect()
    }

    /// 管理器 uid（已安裝者）。
    pub fn manager_uids(&self, installed: &HashMap<String, u32>) -> Vec<u32> {
        manager_uids(&self.managers, installed)
    }

    /// 某個套件是否為管理器。
    pub fn is_manager(&self, package: &str) -> bool {
        is_manager_package(package, &self.managers)
    }

    /// 統計：授權數量。
    pub fn granted_count(&self) -> usize {
        self.granted.uids.len()
    }
}

/// 偵測安裝了哪個 root 框架（只看目錄，不解析內容）。
pub fn detect_kind() -> RootKind {
    detect_kind_in(
        Path::new("/data/adb/ksu").is_dir(),
        Path::new("/data/adb/ap").is_dir(),
        Path::new("/data/adb/fp").is_dir(),
        Path::new("/data/adb/magisk").is_dir() || Path::new("/data/adb/magisk.db").exists(),
    )
}

/// `detect_kind` 的純函式版本（測試用）。
pub fn detect_kind_in(ksu: bool, ap: bool, fp: bool, magisk: bool) -> RootKind {
    // 優先序與契約 §9.7 一致：KernelSU 家族 → APatch/FolkPatch → Magisk。
    if ksu {
        return RootKind::KernelSu;
    }
    if ap {
        return RootKind::Apatch;
    }
    if fp {
        return RootKind::FolkPatch;
    }
    if magisk {
        return RootKind::Magisk;
    }
    RootKind::None
}

/// 依 `kind` 建立 provider。
pub fn provider_for<'a>(
    kind: RootKind,
    shell: &'a dyn Shell,
    installed: HashMap<String, u32>,
) -> Option<Box<dyn RootProvider + 'a>> {
    match kind {
        RootKind::KernelSu | RootKind::KernelSuNext | RootKind::SukiSu => {
            Some(Box::new(ksu::KsuProvider::new(kind)))
        }
        RootKind::Apatch | RootKind::FolkPatch => {
            Some(Box::new(apatch::ApatchProvider::new(kind, installed)))
        }
        RootKind::Magisk => Some(Box::new(magisk::MagiskProvider::new(shell))),
        RootKind::None => None,
    }
}

/// 載入授權狀態（生產環境路徑）。
pub fn load(kind: RootKind, shell: &dyn Shell, installed: &HashMap<String, u32>) -> RootState {
    load_with(kind, shell, installed, &ManagerProbe::android(), &[])
}

/// 載入授權狀態（可自訂管理器掃描路徑，測試用）。
pub fn load_with(
    kind: RootKind,
    shell: &dyn Shell,
    installed: &HashMap<String, u32>,
    probe: &ManagerProbe,
    known: &[ManagerInfo],
) -> RootState {
    let managers = detect_managers(probe, installed, known);
    if kind == RootKind::None {
        return RootState {
            managers,
            ..RootState::none()
        };
    }
    let Some(provider) = provider_for(kind, shell, installed.clone()) else {
        return RootState {
            managers,
            ..RootState::none()
        };
    };
    let fingerprint = provider.fingerprint();
    match provider.list_granted_uids() {
        Ok(granted) => RootState {
            kind,
            granted,
            managers,
            unavailable: None,
            fingerprint,
        },
        Err(err) => RootState {
            kind,
            granted: GrantedSet::empty(0),
            managers,
            unavailable: Some(format!("{}: {}", err.code_str(), err.message)),
            fingerprint,
        },
    }
}

/// 解析 `known_managers.txt`（`<kind> <package>`，`#` 註解）。
///
/// 壞行直接跳過（這是使用者手寫檔，不值得讓整個模組停擺）。
pub fn read_known_managers(path: &Path) -> Vec<ManagerInfo> {
    let Ok(text) = fs::read_string_capped(path, KNOWN_MANAGERS_MAX_BYTES) else {
        return Vec::new();
    };
    parse_known_managers(&text)
}

/// `read_known_managers` 的純函式版本。
pub fn parse_known_managers(text: &str) -> Vec<ManagerInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = match line.find('#') {
            Some(idx) => &line[..idx],
            None => line,
        };
        let mut fields = line.split_whitespace();
        let (Some(kind_text), Some(package), None) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let kind = match kind_text {
            "ksu" | "kernelsu" => RootKind::KernelSu,
            "ksunext" | "kernelsu_next" => RootKind::KernelSuNext,
            "sukisu" => RootKind::SukiSu,
            "apatch" => RootKind::Apatch,
            "folkpatch" | "fp" => RootKind::FolkPatch,
            "magisk" => RootKind::Magisk,
            _ => continue,
        };
        if !crate::util::valid_package(package) {
            continue;
        }
        let brand = match kind {
            RootKind::KernelSu => "kernelsu",
            RootKind::KernelSuNext => "kernelsu_next",
            RootKind::SukiSu => "sukisu",
            RootKind::Apatch => "apatch",
            RootKind::FolkPatch => "folkpatch",
            RootKind::Magisk => "magisk",
            RootKind::None => continue,
        };
        out.push(ManagerInfo {
            kind,
            brand,
            package: package.to_string(),
            source: ManagerSource::KnownList,
        });
    }
    out
}

/// 把「清單不可用」轉成契約要求的錯誤（給 CLI／probe 輸出用）。
pub fn unavailable_error(state: &RootState) -> Option<crate::error::AppError> {
    state.unavailable.as_ref().map(|detail| {
        crate::error::AppError::new(ErrorCode::ERootListUnavailable, detail.clone())
            .with_detail("kind", serde_json::json!(state.kind.as_str()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed() -> HashMap<String, u32> {
        let mut map = HashMap::new();
        map.insert("com.example.manager".to_string(), 10234);
        map
    }

    #[test]
    fn granted_set_matches_by_app_id() {
        let mut set = GrantedSet::empty(4);
        set.uids = vec![10234];
        set.packages.push(("com.example.app".to_string(), 10234));
        assert!(set.contains_uid(10234));
        assert!(set.contains_uid(1_010_234), "工作資料夾的同一 App 也算授權");
        assert!(!set.contains_uid(10235));
        assert!(set.contains_package("com.example.app"));
        assert!(!set.contains_package("com.example.other"));
        assert!(!set.is_empty());
        assert!(GrantedSet::empty(4).is_empty());
    }

    #[test]
    fn kind_detection_priority() {
        assert_eq!(detect_kind_in(true, true, true, true), RootKind::KernelSu);
        assert_eq!(detect_kind_in(false, true, true, true), RootKind::Apatch);
        assert_eq!(
            detect_kind_in(false, false, true, true),
            RootKind::FolkPatch
        );
        assert_eq!(detect_kind_in(false, false, false, true), RootKind::Magisk);
        assert_eq!(detect_kind_in(false, false, false, false), RootKind::None);
    }

    #[test]
    fn known_managers_parsing() {
        let text = "\
# 註解
ksu com.example.manager
apatch com.example.other   # 行尾註解
sukisu com.example.third
bogus com.example.fourth
magisk not_a_package
com.example.missing  # 少一欄
";
        let parsed = parse_known_managers(text);
        assert_eq!(parsed.len(), 3, "{parsed:?}");
        assert_eq!(parsed[0].package, "com.example.manager");
        assert_eq!(parsed[0].kind, RootKind::KernelSu);
        assert_eq!(parsed[1].kind, RootKind::Apatch);
        assert_eq!(parsed[2].kind, RootKind::SukiSu);
        assert!(parsed.iter().all(|m| m.source == ManagerSource::KnownList));

        assert!(parse_known_managers("").is_empty());
    }

    #[test]
    fn none_kind_keeps_managers_but_no_grants() {
        let shell = crate::util::shell::FakeShell::new(vec![]);
        let state = load_with(
            RootKind::None,
            &shell,
            &installed(),
            &ManagerProbe::under(Path::new("/nonexistent")),
            &[],
        );
        assert_eq!(state.kind, RootKind::None);
        assert!(state.is_available());
        assert_eq!(state.granted_count(), 0);
        assert!(state.managers.is_empty());
        assert!(unavailable_error(&state).is_none());
    }

    #[test]
    fn provider_selection() {
        let shell = crate::util::shell::FakeShell::new(vec![]);
        for kind in [
            RootKind::KernelSu,
            RootKind::KernelSuNext,
            RootKind::SukiSu,
            RootKind::Apatch,
            RootKind::FolkPatch,
            RootKind::Magisk,
        ] {
            let provider = provider_for(kind, &shell, installed()).expect("應有 provider");
            assert_eq!(provider.kind(), kind);
        }
        assert!(provider_for(RootKind::None, &shell, installed()).is_none());
    }

    #[test]
    fn unavailable_state_exposes_error() {
        let state = RootState {
            kind: RootKind::KernelSu,
            granted: GrantedSet::empty(0),
            managers: Vec::new(),
            unavailable: Some("E_ROOT_LIST_UNAVAILABLE: 魔數不符".to_string()),
            fingerprint: None,
        };
        assert!(!state.is_available());
        let err = unavailable_error(&state).expect("應有錯誤");
        assert_eq!(err.code, ErrorCode::ERootListUnavailable);
        assert_eq!(err.detail["kind"], serde_json::json!("kernelsu"));
    }

    #[test]
    fn manager_helpers() {
        let state = RootState {
            kind: RootKind::KernelSu,
            granted: GrantedSet::empty(4),
            managers: vec![ManagerInfo {
                kind: RootKind::KernelSu,
                brand: "kernelsu",
                package: "com.example.manager".to_string(),
                source: ManagerSource::DaemonComponent,
            }],
            unavailable: None,
            fingerprint: Some((1, 2)),
        };
        assert!(state.is_manager("com.example.manager"));
        assert!(!state.is_manager("com.example.app"));
        assert_eq!(state.manager_packages(), vec!["com.example.manager"]);
        assert_eq!(state.manager_uids(&installed()), vec![10234]);
        assert!(state.manager_uids(&HashMap::new()).is_empty());
    }
}
