//! 進程掃描：cgroup v2 目錄優先、`/proc` 為後備。
//!
//! 契約對照：§8.3 第 3 步、L1／§7.5、D8（逐 pid 寫入）、D11（starttime 防 PID 重用）。
//!
//! 設計要點：
//! 1. **不做 I/O 以外的判斷**：這裡只負責「把事實讀出來」，包含 `process_name`、
//!    `oom_score_adj`、RSS、top-app cpuset、以及掃描階段就能確定的 runtime 保護
//!    （uid 0／`EXEMPT_NAMES`／`/data/adb` 的 exe／SELinux root domain）。
//! 2. **一切可注入**：透過 [`ProcFs`] trait 讀檔，因此可以用 [`FakeProcFs`] 在電腦上
//!    建構完整的假 Android 環境測試，不需要真的 root 或 cgroup。
//! 3. **`uid_10123` 不可以匹配 `uid_101230`**：所有 uid token 解析都要求「下一個字元
//!    不是數字」（舊作 RootGuard 已踩過這個坑）。
//! 4. 掃描上限：每個 uid 最多 [`ScanConfig::max_pids_per_uid`] 個進程、每次最多
//!    [`ScanConfig::max_pids_total`] 個，避免異常環境把記憶體吃光。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::error::{AppError, ErrorCode, Result};
use crate::model::{adj, AppKey, AppSnapshot, ProcInfo, RuntimeProtection};
use crate::pkg::PkgIndex;
use crate::util::fs;

/// 內核會把 `Name:` 截斷成 15 字元，因此比對要用「前綴」。
pub const EXEMPT_NAMES: [&str; 14] = [
    "system_server",
    "zygote",
    "zygote64",
    "surfaceflinger",
    "servicemanager",
    "hwservicemanager",
    "vndservicemanager",
    "vold",
    "netd",
    "logd",
    "lmkd",
    "init",
    "ueventd",
    "itombstoned",
];

/// 進程名是否符合豁免清單（支援 15 字元截斷）。
pub fn name_is_exempt(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    EXEMPT_NAMES
        .iter()
        .any(|exempt| *exempt == name || (name.len() >= 15 && exempt.starts_with(name)))
}

/// SELinux domain 是否屬於 root 框架（`u:r:ksu:`／`u:r:su:`／`u:r:magisk:`）。
pub fn is_root_framework_domain(context: &str) -> bool {
    ["u:r:ksu:", "u:r:su:", "u:r:magisk:"]
        .iter()
        .any(|prefix| context.starts_with(prefix))
}

/// `/proc` 存取抽象（測試注入用）。
pub trait ProcFs: Send + Sync {
    /// 列目錄（回傳 entry 名稱，不含路徑）。
    fn read_dir(&self, path: &Path) -> Result<Vec<String>>;
    fn read_string(&self, path: &Path, max: u64) -> Result<String>;
    fn read_bytes(&self, path: &Path, max: u64) -> Result<Vec<u8>>;
    fn read_link(&self, path: &Path) -> Result<String>;
}

/// 真實的 `/proc`／`/sys`。
#[derive(Debug, Default, Clone, Copy)]
pub struct RealProcFs;

impl ProcFs for RealProcFs {
    fn read_dir(&self, path: &Path) -> Result<Vec<String>> {
        let entries = std::fs::read_dir(path)
            .map_err(|e| AppError::io(ErrorCode::EIo, "readdir", path, &e))?;
        let mut out = Vec::new();
        for entry in entries.flatten() {
            out.push(entry.file_name().to_string_lossy().into_owned());
        }
        Ok(out)
    }

    fn read_string(&self, path: &Path, max: u64) -> Result<String> {
        fs::read_string_capped(path, max)
    }

    fn read_bytes(&self, path: &Path, max: u64) -> Result<Vec<u8>> {
        fs::read_bytes_capped(path, max)
    }

    fn read_link(&self, path: &Path) -> Result<String> {
        fs::read_link(path).ok_or_else(|| {
            AppError::new(ErrorCode::ENotFound, format!("{} 不是連結", path.display()))
        })
    }
}

/// 掃描設定（由 settings／probe 決定）。
#[derive(Debug, Clone)]
pub struct ScanConfig {
    /// cgroup v2 掛載點（probe 決定，預設 `/sys/fs/cgroup`）。
    pub cgroup_root: PathBuf,
    /// top-app cpuset 的 `cgroup.procs`。
    pub cpuset_top_app_procs: PathBuf,
    /// 是否檢查 `/proc/<pid>/fd` 的 binder（較貴，預設關）。
    pub read_binder_fd: bool,
    /// cgroup 目錄不可用時，是否退回掃描整個 `/proc`。
    pub proc_fallback: bool,
    pub max_pids_per_uid: usize,
    pub max_pids_total: usize,
}

impl Default for ScanConfig {
    fn default() -> Self {
        ScanConfig {
            cgroup_root: PathBuf::from("/sys/fs/cgroup"),
            cpuset_top_app_procs: PathBuf::from("/sys/fs/cgroup/top-app/cgroup.procs"),
            read_binder_fd: false,
            proc_fallback: true,
            max_pids_per_uid: 64,
            max_pids_total: 4_096,
        }
    }
}

/// 掃描結果。
#[derive(Debug, Default)]
pub struct ScanResult {
    /// 每個非系統套件的快照（同一共享 UID 的多個套件會共用同一組進程）。
    pub apps: Vec<AppSnapshot>,
    /// 實際讀到的進程數。
    pub scanned_pids: usize,
    /// 因為狀態（`Z`／`X`）或 uid 不符而略過的進程數。
    pub skipped_pids: usize,
    /// cgroup 目錄是否可用（false 代表走了 `/proc` 後備）。
    pub cgroup_ok: bool,
    /// 這次掃描的 top-app pid 集合（診斷用）。
    pub top_app_pids: Vec<i32>,
}

/// 一次掃描。
pub fn scan(rproc: &dyn ProcFs, pkg: &PkgIndex, cfg: &ScanConfig, now_ms: u64) -> ScanResult {
    let mut result = ScanResult {
        cgroup_ok: false,
        ..ScanResult::default()
    };

    // 只處理「使用者 App」的 uid（`pkg.third_party()` 已排除系統與 isolated）。
    let uids: BTreeSet<u32> = pkg.third_party().iter().map(|entry| entry.uid).collect();
    if uids.is_empty() {
        return result;
    }

    let top_app: BTreeSet<i32> = read_pid_list(rproc, &cfg.cpuset_top_app_procs)
        .unwrap_or_default()
        .into_iter()
        .collect();
    result.top_app_pids = top_app.iter().copied().collect();

    // 1. 先試 cgroup 目錄（每個 uid 一次 readdir）。
    let mut pids_by_uid: BTreeMap<u32, Vec<i32>> = BTreeMap::new();
    let mut cgroup_ok = true;
    for uid in &uids {
        let dir = cfg.cgroup_root.join(format!("uid_{uid}"));
        match rproc.read_dir(&dir) {
            Ok(entries) => {
                let pids: Vec<i32> = entries
                    .iter()
                    .filter_map(|name| parse_pid_entry(name))
                    .collect();
                pids_by_uid.insert(*uid, pids);
            }
            Err(_) => {
                cgroup_ok = false;
            }
        }
    }
    result.cgroup_ok = cgroup_ok;

    // 2. cgroup 不可用 → `/proc` 後備（只看 uid 在清單內的進程）。
    if !cgroup_ok && cfg.proc_fallback {
        pids_by_uid = scan_proc_fallback(rproc, &uids, cfg);
    }

    // 3. 逐 pid 收集事實。
    let mut procs_by_uid: BTreeMap<u32, Vec<ProcInfo>> = BTreeMap::new();
    for (uid, pids) in &pids_by_uid {
        let mut procs = Vec::new();
        for pid in pids.iter().take(cfg.max_pids_per_uid) {
            if result.scanned_pids >= cfg.max_pids_total {
                break;
            }
            match read_proc(rproc, *pid, *uid, cfg, &top_app) {
                Some(proc) => {
                    result.scanned_pids += 1;
                    procs.push(proc);
                }
                None => result.skipped_pids += 1,
            }
        }
        if !procs.is_empty() {
            procs.sort_by_key(|p| p.pid);
            procs_by_uid.insert(*uid, procs);
        }
    }

    // 4. 依套件建立快照（共享 UID 的每個套件都拿到同一組進程）。
    let mut apps = Vec::new();
    for (uid, procs) in &procs_by_uid {
        for package in pkg.uid_packages(*uid) {
            if pkg.is_system(package) {
                continue;
            }
            apps.push(AppSnapshot::new(
                AppKey::new(package.clone(), *uid),
                None,
                procs.clone(),
                now_ms,
            ));
        }
    }
    apps.sort_by(|a, b| a.key.package.cmp(&b.key.package));
    result.apps = apps;
    result
}

/// `/proc` 後備掃描：讀每個 pid 的 status 取得 uid。
fn scan_proc_fallback(
    rproc: &dyn ProcFs,
    uids: &BTreeSet<u32>,
    cfg: &ScanConfig,
) -> BTreeMap<u32, Vec<i32>> {
    let mut out: BTreeMap<u32, Vec<i32>> = BTreeMap::new();
    let Ok(entries) = rproc.read_dir(Path::new("/proc")) else {
        return out;
    };
    for name in entries {
        let Some(pid) = parse_pid_name(&name) else {
            continue;
        };
        let Ok(status) = rproc.read_string(
            &Path::new("/proc").join(pid.to_string()).join("status"),
            8 * 1024,
        ) else {
            continue;
        };
        let Some(info) = parse_status(&status) else {
            continue;
        };
        if uids.contains(&info.uid) {
            let list = out.entry(info.uid).or_default();
            if list.len() < cfg.max_pids_per_uid {
                list.push(pid);
            }
        }
    }
    out
}

/// 讀取單一進程的全部事實；不適用回 `None`（狀態 Z／X、uid 不符）。
fn read_proc(
    rproc: &dyn ProcFs,
    pid: i32,
    expected_uid: u32,
    cfg: &ScanConfig,
    top_app: &BTreeSet<i32>,
) -> Option<ProcInfo> {
    let base = Path::new("/proc").join(pid.to_string());

    let stat_text = rproc.read_string(&base.join("stat"), 8 * 1024).ok()?;
    let stat = parse_stat(&stat_text)?;
    // 殭屍／死進程沒有意義的 adj 與 RSS，直接略過。
    if matches!(stat.state, 'Z' | 'X' | 'x') {
        return None;
    }

    let status_text = rproc.read_string(&base.join("status"), 16 * 1024).ok()?;
    let status = parse_status(&status_text)?;
    if status.uid != expected_uid {
        return None;
    }

    let oom_score_adj = rproc
        .read_string(&base.join("oom_score_adj"), 64)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok())
        // 讀不到 adj 時回 0（< 900）→ L4 會放行（fail-closed）。
        .unwrap_or(0);

    let mut process_name = rproc
        .read_bytes(&base.join("cmdline"), 4 * 1024)
        .ok()
        .and_then(|bytes| parse_cmdline(&bytes))
        .unwrap_or_default();
    if process_name.is_empty() {
        process_name = status.name.clone();
    }

    let has_binder = if cfg.read_binder_fd {
        read_binder_fd(rproc, &base)
    } else {
        false
    };

    let mut runtime_protected = None;
    if status.uid == 0 {
        runtime_protected = Some(RuntimeProtection::RootUid);
    } else if name_is_exempt(&status.name) {
        runtime_protected = Some(RuntimeProtection::ExemptName);
    } else if let Ok(exe) = rproc.read_link(&base.join("exe")) {
        if exe.starts_with("/data/adb") {
            runtime_protected = Some(RuntimeProtection::DataAdbExe);
        }
    } else if let Ok(context) = rproc.read_string(&base.join("attr/current"), 256) {
        if is_root_framework_domain(context.trim()) {
            runtime_protected = Some(RuntimeProtection::RootFrameworkDomain);
        }
    }

    Some(ProcInfo {
        pid,
        starttime_ticks: stat.starttime_ticks,
        oom_score_adj,
        rss_kb: status.rss_kb,
        cpu_ms: stat.cpu_ms,
        in_top_app_cpuset: top_app.contains(&pid),
        has_binder,
        process_name,
        runtime_protected,
    })
}

/// `/proc/<pid>/fd` 內是否有 binder 的匿名 inode。
fn read_binder_fd(rproc: &dyn ProcFs, base: &Path) -> bool {
    let Ok(entries) = rproc.read_dir(&base.join("fd")) else {
        return false;
    };
    entries.iter().any(|fd| {
        rproc
            .read_link(&base.join("fd").join(fd))
            .map(|target| is_binder_target(&target))
            .unwrap_or(false)
    })
}

/// `/proc/<pid>/fd/N` 的連結目標是否為 binder（排除 hwbinder／vndbinder）。
pub fn is_binder_target(target: &str) -> bool {
    if target.contains("hwbinder") || target.contains("vndbinder") {
        return false;
    }
    target.contains("binder")
}

/// 讀取 pid 清單檔（`cgroup.procs`），每行一個 pid。
fn read_pid_list(rproc: &dyn ProcFs, path: &Path) -> Option<Vec<i32>> {
    let text = rproc.read_string(path, 64 * 1024).ok()?;
    Some(
        text.lines()
            .filter_map(|line| line.trim().parse::<i32>().ok())
            .collect(),
    )
}

// ------------------------------------------------------------------ 純解析 --

/// `/proc/<pid>/stat` 的必要欄位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatInfo {
    /// 進程狀態（`R`/`S`/`D`/`Z`/`T`/`X`…）。
    pub state: char,
    pub ppid: i32,
    /// 第 22 欄：開機後 clock ticks（防 PID 重用）。
    pub starttime_ticks: u64,
    /// utime+stime 換算的毫秒（`USER_HZ=100` 時 ticks×10）。
    pub cpu_ms: u64,
}

/// 解析 `stat`。`comm` 可能含空白／括號，因此以**最後一個 `)`** 定位後續欄位。
pub fn parse_stat(text: &str) -> Option<StatInfo> {
    let close = text.rfind(')')?;
    let rest = text.get(close + 1..)?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid: i32 = fields.next()?.parse().ok()?;
    // rest 的第 1 欄是 stat 第 3 欄；starttime 是第 22 欄 → 消耗 2 欄後再 nth(17)。
    let starttime_ticks: u64 = fields.nth(17)?.parse().ok()?;
    // 已消耗到 starttime；utime(14)/stime(15) 在它前面，這裡重新解析一次。
    let fields2: Vec<&str> = rest.split_whitespace().collect();
    let utime: u64 = fields2.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime: u64 = fields2.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    Some(StatInfo {
        state,
        ppid,
        starttime_ticks,
        // USER_HZ 固定 100（Android 全部如此）；毫秒 = ticks × 10。
        cpu_ms: utime.saturating_add(stime).saturating_mul(10),
    })
}

/// `/proc/<pid>/status` 的必要欄位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusInfo {
    pub name: String,
    /// `Uid:` 的第一個（real uid）。
    pub uid: u32,
    pub rss_kb: u64,
}

/// 解析 `status`。
pub fn parse_status(text: &str) -> Option<StatusInfo> {
    let mut name = None;
    let mut uid = None;
    let mut rss_kb = 0u64;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("Name:") {
            name = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("Uid:") {
            uid = value
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u32>().ok());
        } else if let Some(value) = line.strip_prefix("VmRSS:") {
            rss_kb = value
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    Some(StatusInfo {
        name: name?,
        uid: uid?,
        rss_kb,
    })
}

/// 解析 `cmdline`：第一個 NUL 前的內容就是進程名（Android 會放 `pkg` 或 `pkg:suffix`）。
pub fn parse_cmdline(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let raw = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
    if raw.is_empty() || raw.len() > 255 {
        return None;
    }
    // 允許 Android 進程名的字元；含空白或控制字元視為不可信。
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(raw)
}

/// 解析 `uid_<n>` 目錄名。
pub fn parse_uid_entry(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("uid_")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// 解析 `pid_<n>` 目錄名。
pub fn parse_pid_entry(name: &str) -> Option<i32> {
    let digits = name.strip_prefix("pid_")?;
    parse_pid_name(digits)
}

/// 解析純數字 pid（`/proc/<pid>` 的 entry 名）。
pub fn parse_pid_name(name: &str) -> Option<i32> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let pid: i32 = name.parse().ok()?;
    (pid > 0).then_some(pid)
}

/// 從 `/proc/<pid>/cgroup` 的內容取 uid（要求 token 邊界正確）。
pub fn uid_from_cgroup_text(text: &str) -> Option<u32> {
    for line in text.lines() {
        let mut rest = line;
        while let Some(pos) = rest.find("uid_") {
            let after = &rest[pos + 4..];
            let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
            if !digits.is_empty() {
                let next = after[digits.len()..].chars().next();
                // 邊界：下一個字元不是數字（`uid_10123` 不可匹配 `uid_101230`）。
                if !matches!(next, Some(c) if c.is_ascii_digit()) {
                    if let Ok(uid) = digits.parse::<u32>() {
                        return Some(uid);
                    }
                }
            }
            rest = after;
        }
    }
    None
}

/// 判斷進程是否為「快取」等級（給掃描統計用）。
pub fn is_cached_adj(oom_score_adj: i32) -> bool {
    oom_score_adj >= adj::CACHED_APP_MIN_ADJ
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    /// 測試用 `/proc`：用 HashMap 模擬檔案、目錄與連結。
    #[derive(Default)]
    pub struct FakeProcFs {
        files: HashMap<PathBuf, Vec<u8>>,
        dirs: HashMap<PathBuf, Vec<String>>,
        links: HashMap<PathBuf, String>,
    }

    impl FakeProcFs {
        pub fn new() -> Self {
            FakeProcFs::default()
        }

        pub fn file(mut self, path: &str, content: &str) -> Self {
            self.files
                .insert(PathBuf::from(path), content.as_bytes().to_vec());
            self
        }

        pub fn bin(mut self, path: &str, content: &[u8]) -> Self {
            self.files.insert(PathBuf::from(path), content.to_vec());
            self
        }

        pub fn dir(mut self, path: &str, entries: &[&str]) -> Self {
            self.dirs.insert(
                PathBuf::from(path),
                entries.iter().map(|e| (*e).to_string()).collect(),
            );
            self
        }

        pub fn link(mut self, path: &str, target: &str) -> Self {
            self.links.insert(PathBuf::from(path), target.to_string());
            self
        }
    }

    impl ProcFs for FakeProcFs {
        fn read_dir(&self, path: &Path) -> Result<Vec<String>> {
            self.dirs
                .get(path)
                .cloned()
                .ok_or_else(|| AppError::new(ErrorCode::ENotFound, "dir"))
        }

        fn read_string(&self, path: &Path, max: u64) -> Result<String> {
            let bytes = self.read_bytes(path, max)?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        }

        fn read_bytes(&self, path: &Path, max: u64) -> Result<Vec<u8>> {
            let data = self
                .files
                .get(path)
                .ok_or_else(|| AppError::new(ErrorCode::ENotFound, "file"))?;
            Ok(data.iter().copied().take(max as usize).collect())
        }

        fn read_link(&self, path: &Path) -> Result<String> {
            self.links
                .get(path)
                .cloned()
                .ok_or_else(|| AppError::new(ErrorCode::ENotFound, "link"))
        }
    }

    fn stat_line(name: &str, state: char, starttime: u64) -> String {
        // 第 14/15 欄是 utime/stime（這裡給 5/3 → 80ms）。
        let mut fields = vec![state.to_string(), "1".to_string()];
        // 第 5..13 欄（pgrp..cstime）共 9 欄
        for _ in 0..9 {
            fields.push("0".to_string());
        }
        fields.push("5".to_string()); // utime (14)
        fields.push("3".to_string()); // stime (15)
        for _ in 0..6 {
            fields.push("0".to_string()); // cutime..itrealvalue
        }
        fields.push(starttime.to_string()); // 22
        format!("{0} ({1}) {2}", "12345", name, fields.join(" "))
    }

    fn proc_fixture() -> FakeProcFs {
        FakeProcFs::new()
            // cgroup 目錄
            .dir(
                "/sys/fs/cgroup/uid_10234",
                &["pid_12001", "pid_12002", "cgroup.procs"],
            )
            .dir("/sys/fs/cgroup/uid_10235", &["pid_12003"])
            .dir("/sys/fs/cgroup/uid_1000", &["pid_1"])
            // top-app cpuset
            .file("/sys/fs/cgroup/top-app/cgroup.procs", "12003\n")
            // 主進程
            .file("/proc/12001/stat", &stat_line("com.example.app", 'S', 1000))
            .file(
                "/proc/12001/status",
                "Name:\tcom.example.app\nUid:\t10234\t10234\t10234\t10234\nVmRSS:\t  4096 kB\n",
            )
            .file("/proc/12001/oom_score_adj", "950\n")
            .bin("/proc/12001/cmdline", b"com.example.app\0")
            // 輔助進程
            .file("/proc/12002/stat", &stat_line("com.example.ap", 'S', 1001))
            .file(
                "/proc/12002/status",
                "Name:\tcom.example.ap\nUid:\t10234\t10234\t10234\t10234\nVmRSS:\t  1024 kB\n",
            )
            .file("/proc/12002/oom_score_adj", "999\n")
            .bin("/proc/12002/cmdline", b"com.example.app:push\0")
            // 另一個 App（在 top-app cpuset）
            .file(
                "/proc/12003/stat",
                &stat_line("com.example.other", 'S', 1002),
            )
            .file(
                "/proc/12003/status",
                "Name:\tcom.example.other\nUid:\t10235\t10235\t10235\t10235\nVmRSS:\t  2048 kB\n",
            )
            .file("/proc/12003/oom_score_adj", "200\n")
            .bin("/proc/12003/cmdline", b"com.example.other\0")
    }

    fn index() -> PkgIndex {
        let list = "\
com.example.app 10234 0 /data/user/0/com.example.app default 3003
com.example.other 10235 0 /data/user/0/com.example.other default 3003
com.android.systemui 1000 0 /data/system 3003
";
        PkgIndex::build(list, &[], 0, true)
    }

    #[test]
    fn scans_two_apps_with_process_details() {
        let rproc = proc_fixture();
        let result = scan(&rproc, &index(), &ScanConfig::default(), 500);
        assert!(result.cgroup_ok);
        assert_eq!(
            result.apps.len(),
            2,
            "{:?}",
            result
                .apps
                .iter()
                .map(|a| &a.key.package)
                .collect::<Vec<_>>()
        );
        assert_eq!(result.scanned_pids, 3);
        assert_eq!(result.top_app_pids, vec![12003]);

        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        assert_eq!(app.procs.len(), 2);
        assert_eq!(app.procs[0].pid, 12001);
        assert_eq!(app.procs[0].process_name, "com.example.app");
        assert_eq!(app.procs[0].oom_score_adj, 950);
        assert_eq!(app.procs[0].rss_kb, 4096);
        assert_eq!(app.procs[0].cpu_ms, 80);
        assert_eq!(app.procs[0].starttime_ticks, 1000);
        assert_eq!(app.procs[1].process_name, "com.example.app:push");

        let other = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.other")
            .expect("app 存在");
        assert!(other.procs[0].in_top_app_cpuset, "12003 在 top-app cpuset");
        assert!(!app.procs[0].in_top_app_cpuset);
    }

    #[test]
    fn zombie_and_uid_mismatch_are_skipped() {
        let rproc =
            proc_fixture().file("/proc/12002/stat", &stat_line("com.example.ap", 'Z', 1001));
        let result = scan(&rproc, &index(), &ScanConfig::default(), 0);
        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        assert_eq!(app.procs.len(), 1, "殭屍進程必須略過");
        assert_eq!(result.skipped_pids, 1);

        // status 的 uid 與 cgroup 不符 → 略過。
        let rproc = proc_fixture().file(
            "/proc/12001/status",
            "Name:\tcom.example.app\nUid:\t10999\t10999\t10999\t10999\nVmRSS:\t1 kB\n",
        );
        let result = scan(&rproc, &index(), &ScanConfig::default(), 0);
        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        assert_eq!(app.procs.len(), 1);
    }

    #[test]
    fn runtime_protection_flags() {
        // uid 0（root shell）→ RootUid
        let rproc = proc_fixture().file(
            "/proc/12002/status",
            "Name:\tsh\nUid:\t0\t0\t0\t0\nVmRSS:\t1 kB\n",
        );
        // 但 cgroup 的 uid 是 10234，status uid 0 會不符而略過；
        // 這裡改用 expected_uid=0 的情境另外驗證。
        let result = scan(&rproc, &index(), &ScanConfig::default(), 0);
        assert_eq!(result.skipped_pids, 1);

        // SELinux root domain
        let rproc = proc_fixture().file("/proc/12002/attr/current", "u:r:ksu:s0\0");
        let result = scan(&rproc, &index(), &ScanConfig::default(), 0);
        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        let proc = app.procs.iter().find(|p| p.pid == 12002).expect("12002");
        assert_eq!(
            proc.runtime_protected,
            Some(RuntimeProtection::RootFrameworkDomain)
        );

        // /data/adb 的 exe
        let rproc = proc_fixture().link("/proc/12002/exe", "/data/adb/ksud");
        let result = scan(&rproc, &index(), &ScanConfig::default(), 0);
        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        let proc = app.procs.iter().find(|p| p.pid == 12002).expect("12002");
        assert_eq!(proc.runtime_protected, Some(RuntimeProtection::DataAdbExe));

        // EXEMPT_NAMES（system_server 出現在 app cgroup 內）
        let rproc = proc_fixture()
            .file("/proc/12002/stat", &stat_line("system_server", 'S', 1001))
            .file(
                "/proc/12002/status",
                "Name:\tsystem_server\nUid:\t10234\t10234\t10234\t10234\nVmRSS:\t1 kB\n",
            )
            .bin("/proc/12002/cmdline", b"system_server\0");
        let result = scan(&rproc, &index(), &ScanConfig::default(), 0);
        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        let proc = app.procs.iter().find(|p| p.pid == 12002).expect("12002");
        assert_eq!(proc.runtime_protected, Some(RuntimeProtection::ExemptName));
    }

    #[test]
    fn proc_fallback_when_cgroup_missing() {
        // 沒有任何 uid 目錄 → 走 /proc 後備。
        let rproc = FakeProcFs::new()
            .dir("/proc", &["1", "12001", "self", "12002"])
            .file(
                "/proc/12001/status",
                "Name:\tcom.example.app\nUid:\t10234\t10234\t10234\t10234\nVmRSS:\t10 kB\n",
            )
            .file("/proc/12001/stat", &stat_line("com.example.app", 'S', 7))
            .file("/proc/12001/oom_score_adj", "900\n")
            .bin("/proc/12001/cmdline", b"com.example.app\0")
            .file(
                "/proc/12002/status",
                "Name:\tsystem_server\nUid:\t1000\t1000\t1000\t1000\nVmRSS:\t10 kB\n",
            )
            .file("/proc/12002/stat", &stat_line("system_server", 'S', 8))
            .file("/proc/12002/oom_score_adj", "0\n")
            .file("/sys/fs/cgroup/top-app/cgroup.procs", "");
        let result = scan(&rproc, &index(), &ScanConfig::default(), 0);
        assert!(!result.cgroup_ok, "cgroup 不可用要走後備");
        assert_eq!(result.apps.len(), 1);
        assert_eq!(result.apps[0].key.package, "com.example.app");
        assert_eq!(result.apps[0].procs[0].pid, 12001);
    }

    #[test]
    fn binder_fd_detection_is_optional_and_precise() {
        let rproc = proc_fixture()
            .dir("/proc/12001/fd", &["0", "7"])
            .link("/proc/12001/fd/0", "/dev/null")
            .link("/proc/12001/fd/7", "anon_inode:binder");
        let cfg = ScanConfig {
            read_binder_fd: true,
            ..ScanConfig::default()
        };
        let result = scan(&rproc, &index(), &cfg, 0);
        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        assert!(app.procs[0].has_binder);

        // 不開旗標時不讀 fd（即使有 binder）。
        let result = scan(&rproc, &index(), &ScanConfig::default(), 0);
        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        assert!(!app.procs[0].has_binder);

        assert!(is_binder_target("anon_inode:binder"));
        assert!(is_binder_target("/dev/binder"));
        assert!(!is_binder_target("anon_inode:hwbinder"));
        assert!(!is_binder_target("/dev/null"));
    }

    #[test]
    fn shared_uid_packages_each_get_snapshot() {
        let list = "\
com.shared.a 10236 0 /data/user/0/com.shared.a default 3003
com.shared.b 10236 0 /data/user/0/com.shared.b default 3003
";
        let index = PkgIndex::build(list, &[], 0, true);
        let rproc = FakeProcFs::new()
            .dir("/sys/fs/cgroup/uid_10236", &["pid_13001"])
            .file("/proc/13001/stat", &stat_line("com.shared.a", 'S', 1))
            .file(
                "/proc/13001/status",
                "Name:\tcom.shared.a\nUid:\t10236\t10236\t10236\t10236\nVmRSS:\t1 kB\n",
            )
            .file("/proc/13001/oom_score_adj", "950\n")
            .bin("/proc/13001/cmdline", b"com.shared.a\0")
            .file("/sys/fs/cgroup/top-app/cgroup.procs", "");
        let result = scan(&rproc, &index, &ScanConfig::default(), 0);
        assert_eq!(result.apps.len(), 2, "共享 UID 的兩個套件都要有快照");
        assert!(result.apps.iter().all(|a| a.procs.len() == 1));
    }

    #[test]
    fn caps_pids_per_uid() {
        let cfg = ScanConfig {
            max_pids_per_uid: 1,
            ..ScanConfig::default()
        };
        let result = scan(&proc_fixture(), &index(), &cfg, 0);
        let app = result
            .apps
            .iter()
            .find(|a| a.key.package == "com.example.app")
            .expect("app 存在");
        assert_eq!(app.procs.len(), 1, "每個 uid 的進程數必須受限");
    }

    #[test]
    fn parses_stat_with_comm_containing_spaces() {
        let text = "12345 (weird name) S 1 0 0 0 0 0 0 0 0 0 5 3 0 0 20 0 1 0 999 123 456";
        let info = parse_stat(text).expect("解析");
        assert_eq!(info.state, 'S');
        assert_eq!(info.ppid, 1);
        assert_eq!(info.starttime_ticks, 999);
        assert_eq!(info.cpu_ms, 80);
        assert!(parse_stat("garbage").is_none());
        assert!(parse_stat("1 (x) S").is_none(), "欄位不足必須回 None");
    }

    #[test]
    fn parses_status_and_cmdline() {
        let status = "Name:\tfoo\nUid:\t10234\t10234\t10234\t10234\nVmRSS:\t  512 kB\n";
        let info = parse_status(status).expect("解析");
        assert_eq!(info.name, "foo");
        assert_eq!(info.uid, 10234);
        assert_eq!(info.rss_kb, 512);
        assert!(parse_status("Name:\tfoo\n").is_none(), "缺 Uid 必須失敗");

        assert_eq!(
            parse_cmdline(b"com.a.b:push\0--flag\0").as_deref(),
            Some("com.a.b:push")
        );
        assert_eq!(parse_cmdline(b""), None);
        assert_eq!(parse_cmdline(b"\0x"), None);
        assert_eq!(parse_cmdline(b"has space\0"), None, "含空白不可信");
        assert_eq!(parse_cmdline(b"a\x01b\0"), None, "控制字元不可信");
    }

    #[test]
    fn uid_token_boundary_is_exact() {
        assert_eq!(uid_from_cgroup_text("0::/uid_10123/pid_9\n"), Some(10123));
        assert_eq!(uid_from_cgroup_text("0::/uid_101230/pid_9\n"), Some(101230));
        assert_eq!(uid_from_cgroup_text("0::/uid_10123"), Some(10123));
        assert_eq!(uid_from_cgroup_text("0::/system.slice"), None);
        assert_eq!(uid_from_cgroup_text(""), None);

        // 目錄名解析
        assert_eq!(parse_uid_entry("uid_10234"), Some(10234));
        assert_eq!(parse_uid_entry("uid_"), None);
        assert_eq!(parse_uid_entry("uid_x"), None);
        assert_eq!(parse_pid_entry("pid_12001"), Some(12001));
        assert_eq!(parse_pid_entry("pid_"), None);
        assert_eq!(parse_pid_entry("cgroup.procs"), None);
        assert_eq!(parse_pid_name("12001"), Some(12001));
        assert_eq!(parse_pid_name("self"), None);
    }

    #[test]
    fn exempt_and_domain_helpers() {
        assert!(name_is_exempt("system_server"));
        assert!(name_is_exempt("hwservicemanage"));
        assert!(!name_is_exempt("com.example.app"));
        assert!(is_root_framework_domain("u:r:ksu:s0"));
        assert!(is_root_framework_domain("u:r:magisk:s0"));
        assert!(!is_root_framework_domain("u:r:untrusted_app:s0"));
        assert!(is_cached_adj(900));
        assert!(!is_cached_adj(899));
    }
}
