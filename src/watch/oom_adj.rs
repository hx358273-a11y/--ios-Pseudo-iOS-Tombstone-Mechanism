//! T1：`oom_score_adj` 下降偵測（契約 §4.5 T1）。
//!
//! AMS 要把一個 App 拉到前台時，第一個可觀測的訊號就是
//! `/proc/<pid>/oom_score_adj` 從 `>= 900` 掉到 `< 900`。這個檔案的讀取成本
//! 只有一次 `open+read`（約 2µs），因此可以 50ms 輪詢（契約 §15）。
//!
//! 注意：**讀不到不代表 Process 已死**（權限、競態）；`ENOENT` 才視為消失。
//! 其他錯誤一律回 `Err` 讓呼叫端這一輪跳過，不要因此把 App 解凍。

use std::path::Path;

use crate::error::Result;
use crate::model::adj;
use crate::scan::ProcFs;

/// 讀取 `oom_score_adj`；`Ok(None)` 代表進程已消失。
pub fn read_oom_score_adj(procfs: &dyn ProcFs, pid: i32) -> Result<Option<i32>> {
    let path = Path::new("/proc")
        .join(pid.to_string())
        .join("oom_score_adj");
    match procfs.read_string(&path, 64) {
        Ok(text) => {
            let value: i32 = text.trim().parse().map_err(|_| {
                crate::error::AppError::new(
                    crate::error::ErrorCode::EIo,
                    format!("oom_score_adj 不是整數：{text:?}"),
                )
                .with_detail("pid", serde_json::json!(pid))
            })?;
            // 合理範圍 −1000..=1000；超出視為資料不可信。
            if !(-1000..=1000).contains(&value) {
                return Err(crate::error::AppError::new(
                    crate::error::ErrorCode::EIo,
                    format!("oom_score_adj 超出範圍：{value}"),
                )
                .with_detail("pid", serde_json::json!(pid))
                .with_detail("value", serde_json::json!(value)));
            }
            Ok(Some(value))
        }
        Err(err) if err.code == crate::error::ErrorCode::ENotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// adj 是否已掉出「快取」等級（代表 AMS 正在把它拉起來）。
pub fn is_dropped(value: i32) -> bool {
    value < adj::CACHED_APP_MIN_ADJ
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::FakeProcFs;

    fn fake(pid: i32, content: &str) -> FakeProcFs {
        FakeProcFs::new().file(&format!("/proc/{pid}/oom_score_adj"), content)
    }

    #[test]
    fn reads_value() {
        let p = fake(12001, "950\n");
        assert_eq!(read_oom_score_adj(&p, 12001).expect("讀取"), Some(950));
        let p = fake(12001, "-1000");
        assert_eq!(read_oom_score_adj(&p, 12001).expect("讀取"), Some(-1000));
    }

    #[test]
    fn missing_process_is_none() {
        let p = FakeProcFs::new();
        assert_eq!(read_oom_score_adj(&p, 12001).expect("讀取"), None);
    }

    #[test]
    fn garbage_and_out_of_range_are_errors() {
        let p = fake(12001, "abc\n");
        assert!(read_oom_score_adj(&p, 12001).is_err());
        let p = fake(12001, "5000\n");
        assert!(read_oom_score_adj(&p, 12001).is_err());
        let p = fake(12001, "");
        assert!(read_oom_score_adj(&p, 12001).is_err());
    }

    #[test]
    fn drop_threshold_is_900() {
        assert!(!is_dropped(900));
        assert!(!is_dropped(999));
        assert!(is_dropped(899));
        assert!(is_dropped(0));
        assert!(is_dropped(-800));
    }
}
