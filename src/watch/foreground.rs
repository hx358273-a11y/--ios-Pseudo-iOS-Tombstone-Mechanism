//! T3：top-app cpuset 出現即解凍（契約 §4.5 T3）。
//!
//! 比 `oom_score_adj` 更即時的訊號：App 被拉到前台時，AMS 會把它放進
//! `top-app` cpuset。這個檔案是「每行一個 pid」的純文字，讀一次就能比對全部，
//! 因此掃描器每輪只讀一次，然後把集合傳給 watch。
//!
//! 路徑由 probe 決定（cgroup v1 `/dev/cpuset/top-app/cgroup.procs` 或
//! cgroup v2 `<root>/top-app/cgroup.procs`），這裡不硬編碼。

use std::path::Path;

use crate::error::Result;
use crate::scan::ProcFs;

/// 預設候選路徑（probe 會挑一個真的存在的）。
pub const CANDIDATE_PATHS: [&str; 2] = [
    "/sys/fs/cgroup/top-app/cgroup.procs",
    "/dev/cpuset/top-app/cgroup.procs",
];

/// 讀取 `cgroup.procs`（每行一個 pid），忽略壞行。
pub fn load_top_app(procfs: &dyn ProcFs, path: &Path) -> Result<Vec<i32>> {
    let text = procfs.read_string(path, 64 * 1024)?;
    Ok(parse_procs(&text))
}

/// 解析 `cgroup.procs` 內容。
pub fn parse_procs(text: &str) -> Vec<i32> {
    text.lines()
        .filter_map(|line| line.trim().parse::<i32>().ok())
        .filter(|pid| *pid > 0)
        .collect()
}

/// 嘗試多個候選路徑，回傳第一個讀得到的。
pub fn load_top_app_any(procfs: &dyn ProcFs) -> Option<(String, Vec<i32>)> {
    for path in CANDIDATE_PATHS {
        if let Ok(pids) = load_top_app(procfs, Path::new(path)) {
            return Some((path.to_string(), pids));
        }
    }
    None
}

/// pid 是否在 top-app 集合內。
pub fn in_top_app(pid: i32, top_app: &[i32]) -> bool {
    top_app.contains(&pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::FakeProcFs;

    #[test]
    fn parses_procs_file() {
        assert_eq!(parse_procs("12001\n12002\n"), vec![12001, 12002]);
        assert_eq!(
            parse_procs("12001\n\n 12002 \nbad\n0\n-5\n"),
            vec![12001, 12002]
        );
        assert!(parse_procs("").is_empty());
    }

    #[test]
    fn loads_from_procfs() {
        let p = FakeProcFs::new().file("/sys/fs/cgroup/top-app/cgroup.procs", "12001\n");
        let pids =
            load_top_app(&p, Path::new("/sys/fs/cgroup/top-app/cgroup.procs")).expect("讀取");
        assert_eq!(pids, vec![12001]);
        assert!(in_top_app(12001, &pids));
        assert!(!in_top_app(12002, &pids));
    }

    #[test]
    fn falls_back_to_second_candidate() {
        let p = FakeProcFs::new().file("/dev/cpuset/top-app/cgroup.procs", "12002\n");
        let (path, pids) = load_top_app_any(&p).expect("應找到後備路徑");
        assert_eq!(path, "/dev/cpuset/top-app/cgroup.procs");
        assert_eq!(pids, vec![12002]);
    }

    #[test]
    fn returns_none_when_no_path_works() {
        let p = FakeProcFs::new();
        assert!(load_top_app_any(&p).is_none());
    }
}
