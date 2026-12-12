//! KernelSU 家族授權清單：`/data/adb/ksu/.allowlist`。
//!
//! 格式來源（三處互相印證）：
//! 1. `KernelSU/kernel/policy/allowlist.c`：`FILE_MAGIC 0x7f4b5355`、
//!    `FILE_FORMAT_VERSION 4`、`kAppProfileSizePreV4 = 776`。
//! 2. `KernelSU/uapi/app_profile.h`：`struct app_profile` 的欄位順序與大小。
//! 3. 舊作 RootGuard 在實機上量到的檔案：**27448 bytes = 8 + 35 × 784**。
//!
//! 佈局：
//! ```text
//! offset 0  u32 magic   (LE 0x7f4b5355 = ' KSU')
//! offset 4  u32 version (2..=4)
//! offset 8  entry[0]    (784 bytes if version==4, else 776)
//!   +0    u32  entry version（必須等於檔案 version）
//!   +4    [u8;256] key（套件名，NUL 補滿）
//!   +260  i32  curr_uid（-1 = preserve，不是授權）
//!   +264  u8   allow_su（0/1）
//! ```
//!
//! 解析原則：**寧可失敗也不猜**。魔數、版本、長度、每筆 entry version、
//! allow 旗標任一不符就回 `Err(E_ROOT_LIST_UNAVAILABLE)`，讓上層 fail-closed
//! （契約 L2）。

use std::path::{Path, PathBuf};

use crate::error::{AppError, ErrorCode, Result};
use crate::util::fs;
use crate::util::{read_cstr_lossy, read_i32_le, read_u32_le, valid_package};

use super::{GrantedSet, RootKind, RootProvider};

/// 檔案魔數（`' KSU'`）。
pub const MAGIC: u32 = 0x7f4b_5355;
/// 解析器支援的最小版本。
pub const MIN_VERSION: u32 = 2;
/// 解析器支援的最大版本（v4 之後若改版，必須重新確認佈局）。
pub const MAX_VERSION: u32 = 4;
/// v4 的 entry 大小。
pub const ENTRY_SIZE_V4: usize = 784;
/// v2/v3 的 entry 大小（`kAppProfileSizePreV4`）。
pub const ENTRY_SIZE_PRE_V4: usize = 776;
/// 預設路徑。
pub const ALLOWLIST_PATH: &str = "/data/adb/ksu/.allowlist";
/// 讀取上限（35 筆時 27KB，留足餘裕）。
pub const MAX_BYTES: u64 = 1024 * 1024;

/// 檔案內位移（兩種版本相同）。
const OFF_KEY: usize = 4;
const OFF_UID: usize = 260;
const OFF_ALLOW: usize = 264;
const KEY_LEN: usize = 256;

/// 解析 allowlist 位元組。
pub fn parse_ksu_allowlist(data: &[u8]) -> Result<GrantedSet> {
    if data.len() < 8 {
        return Err(bad_format("檔案過短（< 8 bytes）"));
    }
    let magic = read_u32_le(data, 0).ok_or_else(|| bad_format("無法讀取魔數"))?;
    if magic != MAGIC {
        return Err(bad_format(&format!("魔數不符：0x{magic:08x}")));
    }
    let version = read_u32_le(data, 4).ok_or_else(|| bad_format("無法讀取版本"))?;
    if !(MIN_VERSION..=MAX_VERSION).contains(&version) {
        return Err(bad_format(&format!(
            "不支援的版本 {version}（解析器支援 {MIN_VERSION}..={MAX_VERSION}）"
        )));
    }
    let entry_size = if version >= 4 {
        ENTRY_SIZE_V4
    } else {
        ENTRY_SIZE_PRE_V4
    };
    let body = data.len() - 8;
    if body % entry_size != 0 {
        return Err(bad_format(&format!(
            "長度不符：{body} bytes 不是 {entry_size} 的整數倍（檔案共 {} bytes）",
            data.len()
        )));
    }

    let mut set = GrantedSet::empty(version as u16);
    for index in 0..body / entry_size {
        let base = 8 + index * entry_size;
        let entry_version = read_u32_le(data, base)
            .ok_or_else(|| bad_format(&format!("entry {index} 無法讀取版本")))?;
        if entry_version != version {
            return Err(bad_format(&format!(
                "entry {index} 的版本 {entry_version} 與檔案版本 {version} 不符"
            )));
        }
        let allow = *data
            .get(base + OFF_ALLOW)
            .ok_or_else(|| bad_format(&format!("entry {index} 缺少 allow 旗標")))?;
        if allow > 1 {
            return Err(bad_format(&format!(
                "entry {index} 的 allow 旗標非法：{allow}"
            )));
        }
        let uid = read_i32_le(data, base + OFF_UID)
            .ok_or_else(|| bad_format(&format!("entry {index} 缺少 uid")))?;
        let key = read_cstr_lossy(data, base + OFF_KEY, KEY_LEN).unwrap_or_default();

        // 只採「明確授權且 uid 有效」的項目；allow=0 是「已設定但拒絕」。
        if allow != 1 || uid < 0 {
            continue;
        }
        let uid = uid as u32;
        if valid_package(&key) {
            set.packages.push((key, uid));
        }
        set.uids.push(uid);
    }
    set.uids.sort_unstable();
    set.uids.dedup();
    Ok(set)
}

fn bad_format(detail: &str) -> AppError {
    AppError::new(
        ErrorCode::ERootListUnavailable,
        format!("KernelSU allowlist 格式不符：{detail}"),
    )
    .with_detail("parser", serde_json::json!("ksu"))
}

/// KernelSU 家族的 provider。
pub struct KsuProvider {
    path: PathBuf,
    kind: RootKind,
}

impl KsuProvider {
    /// `kind` 由 [`super::detect_kind`] 判定（KernelSU／Next／SukiSU 共用此格式）。
    pub fn new(kind: RootKind) -> Self {
        KsuProvider {
            path: PathBuf::from(ALLOWLIST_PATH),
            kind,
        }
    }

    /// 測試用：自訂路徑。
    pub fn with_path(kind: RootKind, path: impl Into<PathBuf>) -> Self {
        KsuProvider {
            path: path.into(),
            kind,
        }
    }
}

impl RootProvider for KsuProvider {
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
        match fs::read_bytes_capped(&self.path, MAX_BYTES) {
            Ok(data) => parse_ksu_allowlist(&data),
            // 檔案不存在＝該機器的 KernelSU policy 被關閉或還沒授權過；
            // 這不是「格式錯誤」，回空集合並讓上層記 root_list_empty。
            Err(err) if err.code == ErrorCode::ENotFound => Ok(GrantedSet::empty(4)),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 建立一筆 v4 entry。
    pub(crate) fn entry(version: u32, package: &str, uid: i32, allow: u8) -> Vec<u8> {
        let mut buf = vec![0u8; ENTRY_SIZE_V4];
        buf[0..4].copy_from_slice(&version.to_le_bytes());
        let bytes = package.as_bytes();
        let n = bytes.len().min(KEY_LEN - 1);
        buf[OFF_KEY..OFF_KEY + n].copy_from_slice(&bytes[..n]);
        buf[OFF_UID..OFF_UID + 4].copy_from_slice(&uid.to_le_bytes());
        buf[OFF_ALLOW] = allow;
        buf
    }

    /// 建立整個檔案。
    pub(crate) fn file(version: u32, entries: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&version.to_le_bytes());
        for e in entries {
            out.extend_from_slice(e);
        }
        out
    }

    #[test]
    fn parses_v4_file_like_the_real_device() {
        // 舊作實機樣本：8 + 35 × 784。
        let entries: Vec<Vec<u8>> = (0..35)
            .map(|i| entry(4, &format!("com.example.app{i}"), 10_000 + i, 1))
            .collect();
        let data = file(4, &entries);
        assert_eq!(data.len(), 8 + 35 * ENTRY_SIZE_V4);
        assert_eq!(data.len(), 27_448, "舊作量到的實機大小");

        let set = parse_ksu_allowlist(&data).expect("解析");
        assert_eq!(set.uids.len(), 35);
        assert_eq!(set.parser_version, 4);
        assert_eq!(set.uids[0], 10_000);
        assert_eq!(set.packages.len(), 35);
    }

    #[test]
    fn only_allow_flag_one_counts() {
        let data = file(
            4,
            &[
                entry(4, "com.example.granted", 10234, 1),
                entry(4, "com.example.denied", 10235, 0),
                entry(4, "com.example.preserve", -1, 1), // curr_uid = -1
            ],
        );
        let set = parse_ksu_allowlist(&data).expect("解析");
        assert_eq!(set.uids, vec![10234]);
        assert_eq!(
            set.packages,
            vec![("com.example.granted".to_string(), 10234)]
        );
    }

    #[test]
    fn rejects_bad_magic_version_and_length() {
        let mut bad_magic = file(4, &[]);
        bad_magic[0] = 0x00;
        assert_eq!(
            parse_ksu_allowlist(&bad_magic).expect_err("魔數").code,
            ErrorCode::ERootListUnavailable
        );

        let bad_version = file(9, &[entry(9, "com.a.b", 10_000, 1)]);
        assert_eq!(
            parse_ksu_allowlist(&bad_version).expect_err("版本").code,
            ErrorCode::ERootListUnavailable
        );

        let mut truncated = file(4, &[entry(4, "com.a.b", 10_000, 1)]);
        truncated.push(0);
        let err = parse_ksu_allowlist(&truncated).expect_err("長度");
        assert_eq!(err.code, ErrorCode::ERootListUnavailable);
        assert!(err.message.contains("784"), "訊息要說明期望的 entry 大小");

        assert!(parse_ksu_allowlist(&[]).is_err());
        assert!(parse_ksu_allowlist(&[0u8; 4]).is_err());
    }

    #[test]
    fn rejects_inconsistent_entry_version_and_allow_flag() {
        let mut entries = vec![entry(4, "com.a.b", 10_000, 1)];
        entries[0][0] = 3; // entry version 與檔案版本不符
        let data = file(4, &entries);
        assert!(parse_ksu_allowlist(&data).is_err());

        let mut entries = vec![entry(4, "com.a.b", 10_000, 1)];
        entries[0][OFF_ALLOW] = 7;
        let data = file(4, &entries);
        assert!(parse_ksu_allowlist(&data).is_err());
    }

    #[test]
    fn pre_v4_layout_is_accepted() {
        // version 3：entry 只有 776 bytes。
        let mut e = vec![0u8; ENTRY_SIZE_PRE_V4];
        e[0..4].copy_from_slice(&3u32.to_le_bytes());
        e[OFF_KEY..OFF_KEY + 7].copy_from_slice(b"com.a.b");
        e[OFF_UID..OFF_UID + 4].copy_from_slice(&10001i32.to_le_bytes());
        e[OFF_ALLOW] = 1;
        let mut data = Vec::new();
        data.extend_from_slice(&MAGIC.to_le_bytes());
        data.extend_from_slice(&3u32.to_le_bytes());
        data.extend_from_slice(&e);
        let set = parse_ksu_allowlist(&data).expect("解析 v3");
        assert_eq!(set.uids, vec![10001]);
        assert_eq!(set.parser_version, 3);
    }

    #[test]
    fn invalid_package_key_still_grants_by_uid() {
        // key 不是合法套件名（例如特殊 uid 的 entry）→ 名稱略過，但 uid 仍要保護。
        let data = file(4, &[entry(4, "not a package", 10234, 1)]);
        let set = parse_ksu_allowlist(&data).expect("解析");
        assert_eq!(set.uids, vec![10234]);
        assert!(set.packages.is_empty());
    }

    #[test]
    fn provider_missing_file_is_empty_not_error() {
        let provider = KsuProvider::with_path(RootKind::KernelSu, "/nonexistent/.allowlist");
        let set = provider.list_granted_uids().expect("缺檔不是錯誤");
        assert!(set.uids.is_empty());
        assert!(provider.allowlist_path().is_some());
        assert_eq!(provider.kind(), RootKind::KernelSu);
        assert!(provider.fingerprint().is_none());
    }

    #[test]
    fn provider_reads_temp_file() {
        let dir = std::env::temp_dir().join(format!("itomb_ksu_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("目錄");
        let path = dir.join(".allowlist");
        std::fs::write(&path, file(4, &[entry(4, "com.example.app", 10234, 1)])).expect("寫入");
        let provider = KsuProvider::with_path(RootKind::SukiSu, &path);
        let set = provider.list_granted_uids().expect("解析");
        assert_eq!(set.uids, vec![10234]);
        assert!(provider.fingerprint().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
