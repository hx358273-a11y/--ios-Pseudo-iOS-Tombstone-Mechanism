//! UID 語意：多用戶、共享 UID、isolated 進程。
//!
//! Android 的規則是 `uid = user_id * 100000 + app_id`，而 `app_id < 10000`
//! 屬於系統服務、`90000..=99999` 屬於 isolated 進程（WebView zygote、isolated
//! service）。這些判定散落在 L1、統計、UI 三處，集中在這裡才不會各寫一份。
//!
//! 契約對照：§5（單位）、L1（UID 判定）、D9（共享 UID 決策）。

pub use crate::model::{app_id, user_id};

/// isolated 進程的 app_id 區間（含頭尾）。
pub const ISOLATED_APP_ID_MIN: u32 = 90_000;
pub const ISOLATED_APP_ID_MAX: u32 = 99_999;

/// 是否為 isolated 進程的 uid。
///
/// 這類進程不可單獨凍結（契約 L1）：它們依附在宿主 App 的 cgroup 內，
/// 由宿主 App 的凍結/解凍一起處理。
pub fn is_isolated_uid(uid: u32) -> bool {
    (ISOLATED_APP_ID_MIN..=ISOLATED_APP_ID_MAX).contains(&app_id(uid))
}

/// 是否為系統 uid（`app_id < 10000`，含 `1000` 系統、`2000` shell）。
pub fn is_system_uid(uid: u32) -> bool {
    app_id(uid) < 10_000
}

/// 是否為「使用者 App」的 uid（可作為凍結單位）。
pub fn is_user_app_uid(uid: u32) -> bool {
    (10_000..ISOLATED_APP_ID_MIN).contains(&app_id(uid))
}

/// 由 uid 取得 user_id（`uid / 100000`）。
pub fn user_of(uid: u32) -> u32 {
    user_id(uid)
}

/// 同一個使用者內的 uid 是否相同（例如 `--user 0` 的 `10123` 與 `110123`）。
pub fn same_user(a: u32, b: u32) -> bool {
    user_of(a) == user_of(b)
}

/// 共享 UID 的判定：同一 uid 下有兩個以上套件時，凍結任何一個都會影響另一個。
///
/// 契約 D9：這種 uid 必須「全部套件都通過過濾」才可整體凍結，因此呼叫端需要
/// 一個明確的判斷點，而不是自己數 `Vec::len() > 1`。
pub fn requires_whole_uid(packages: &[String]) -> bool {
    packages.len() > 1
}

/// 解析 uid 文字（`packages.list`／`cmd` 輸出）。
pub fn parse_uid(text: &str) -> Option<u32> {
    let t = text.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u32 = t.parse().ok()?;
    // Android uid 上限（10 個使用者 × 100000 + 99999）留一點餘裕。
    if value >= 1_000 * 100_000 {
        return None;
    }
    Some(value)
}

/// 解析 `1000` 這類「app_id 形式」的數字（不含 user 偏移）。
pub fn parse_app_id(text: &str) -> Option<u32> {
    let value: u32 = text.trim().parse().ok()?;
    if value < 100_000 {
        Some(value)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::is_system_or_isolated_uid;

    #[test]
    fn multi_user_uid_math() {
        assert_eq!(app_id(10234), 10234);
        assert_eq!(app_id(1_010_234), 10234);
        assert_eq!(user_of(10234), 0);
        assert_eq!(user_of(1_010_234), 10);
        assert!(same_user(10234, 10555));
        assert!(!same_user(10234, 1_010_234));
    }

    #[test]
    fn uid_classes() {
        assert!(is_system_uid(1000));
        assert!(is_system_uid(2000));
        assert!(is_system_uid(101_000)); // user 1 的 system
        assert!(!is_system_uid(10_000));
        assert!(!is_system_uid(10234));

        assert!(is_isolated_uid(90_000));
        assert!(is_isolated_uid(99_999));
        assert!(is_isolated_uid(1_090_000)); // user 10 的 isolated
        assert!(!is_isolated_uid(89_999));
        assert!(!is_isolated_uid(100_000));

        assert!(is_user_app_uid(10_000));
        assert!(is_user_app_uid(10234));
        assert!(is_user_app_uid(89_999));
        assert!(!is_user_app_uid(9_999));
        assert!(!is_user_app_uid(90_000));
        assert!(!is_user_app_uid(1000));

        // 與 model 的判定必須一致（避免兩份實作漂移）。
        for uid in [
            0u32, 1000, 9999, 10_000, 89_999, 90_000, 99_999, 101_234, 1_010_234,
        ] {
            assert_eq!(
                is_system_or_isolated_uid(uid),
                is_system_uid(uid) || is_isolated_uid(uid),
                "uid={uid} 的判定不一致"
            );
        }
    }

    #[test]
    fn shared_uid_detection() {
        assert!(!requires_whole_uid(&[]));
        assert!(!requires_whole_uid(&["com.a".to_string()]));
        assert!(requires_whole_uid(&[
            "com.a".to_string(),
            "com.b".to_string()
        ]));
    }

    #[test]
    fn uid_parsing() {
        assert_eq!(parse_uid("10234"), Some(10234));
        assert_eq!(parse_uid(" 10234 "), Some(10234));
        assert_eq!(parse_uid(""), None);
        assert_eq!(parse_uid("-1"), None);
        assert_eq!(parse_uid("10 234"), None);
        assert_eq!(parse_uid("99999999999"), None);
        assert_eq!(parse_app_id("1000"), Some(1000));
        assert_eq!(parse_app_id("100000"), None);
    }
}
