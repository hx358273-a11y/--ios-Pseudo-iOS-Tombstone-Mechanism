//! 能力探測（probe）：引擎能不能用、root 清單能不能解析、系統有沒有別的凍結器。
//!
//! 契約對照：§9.6（檢查清單）、§10.5.9（`probe` 回應欄位）、§17（待驗證假設）。
//!
//! 分成兩半，這是可測試性的關鍵：
//! - [`Facts`]：把「讀到的東西」整理成純資料（`parse_*` 系列都是純函式）。
//! - [`decide`] + [`build_report`]：純函式，決定建議引擎與 `monitor_only_forced`。
//!
//! 真正的 I/O 只在 [`collect`]；它把 `Shell`／檔案讀取注入進來，因此在電腦上
//! 可以用 `FakeShell` 驗證整條流程（除了 `--deep` 的 fork 自檢）。

use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use crate::error::{ErrorCode, Result};
use crate::freezer::binder::{
    BinderBackend, RealBinder, FREEZE_LEGACY, FREEZE_PRIMARY, INFO_LEGACY, INFO_PRIMARY,
};
use crate::model::{EngineKind, RootKind};
use crate::rootmgr::RootState;
use crate::util::fs;
use crate::util::shell::Shell;

/// `probe` 報告（契約 §10.5.9）。
#[derive(Debug, Clone, Serialize)]
pub struct ProbeReport {
    pub schema_version: u32,
    pub generated_ts_ms: u64,
    pub android: AndroidInfo,
    pub cgroup: CgroupInfo,
    pub binder: BinderInfo,
    pub framework_freezer: FrameworkFreezerInfo,
    pub oem: OemInfo,
    pub root: RootInfo,
    pub self_test: SelfTestInfo,
    pub verdict: ProbeVerdict,
}

#[derive(Debug, Clone, Serialize)]
pub struct AndroidInfo {
    pub api_level: i32,
    pub release: String,
    pub kernel_release: String,
    pub arch: String,
    pub selinux_mode: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CgroupInfo {
    /// 0 = 未知、1 = v1、2 = v2。
    pub version: i32,
    pub root: Option<String>,
    pub freeze_file: Option<String>,
    pub freezer_available: bool,
    pub sample_pid_path: Option<String>,
    /// 真正包含 `uid_*/pid_*/cgroup.freeze` 的目錄（可能是 `<root>/apps`）。
    pub cgroup_freeze_base: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BinderInfo {
    pub devices: Vec<String>,
    pub opened: Option<String>,
    pub freeze_ioctl: u32,
    pub get_info_ioctl: u32,
    pub freeze_supported: bool,
    /// `BINDER_FREEZE` 探測到的 errno（EINVAL/EAGAIN 都代表 ioctl 被認得）。
    pub freeze_errno: Option<i32>,
    pub get_info_supported: bool,
    /// 對「不存在的 binder_proc」探測到的 errno（`EINVAL` 代表 ioctl 本身可用）。
    pub errno_probe: BinderErrno,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct BinderErrno {
    pub freeze: Option<i32>,
    pub get_info: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FrameworkFreezerInfo {
    pub settings_value: Option<String>,
    pub device_config_value: Option<String>,
    pub enabled_guess: bool,
    /// `none` / `low` / `high` / `unknown`。
    pub conflict_risk: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct OemInfo {
    pub hints: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RootInfo {
    pub provider: String,
    pub allowlist_path: Option<String>,
    pub allowlist_magic_ok: Option<bool>,
    pub allowlist_version: Option<u32>,
    pub entries_parsed: u32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SelfTestInfo {
    pub performed: bool,
    pub freeze_thaw_roundtrip: bool,
    pub steps: Vec<SelfTestStep>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SelfTestStep {
    pub step: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeVerdict {
    pub engine_recommended: EngineKind,
    pub sigstop_allowed: bool,
    pub monitor_only_forced: bool,
    pub reasons: Vec<String>,
}

/// 收集到的原始事實（全部可注入）。
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub api_level: i32,
    pub release: String,
    pub kernel_release: String,
    pub arch: String,
    pub selinux_mode: SelinuxMode,
    /// `/proc/self/mountinfo` 內容。
    pub mountinfo: String,
    pub getprop: HashMap<String, String>,
    /// 實際存在的 binder 裝置節點。
    pub binder_devices: Vec<String>,
    pub binder_opened: Option<String>,
    /// 對「無 binder_proc 的 pid」發 ioctl 得到的 errno（primary）。
    pub info_errno: Option<i32>,
    /// 同上，legacy 常數。
    pub info_errno_legacy: Option<i32>,
    /// `BINDER_FREEZE` 探測到的 errno。
    pub freeze_errno: Option<i32>,
    /// `cgroup.freeze` 是否真的存在（以某個 pid 目錄為樣本）。
    pub cgroup_freeze_present: bool,
    /// 真正包含 `uid_*/pid_*/cgroup.freeze` 的目錄（可能是 `<root>/apps`）。
    pub cgroup_freeze_base: Option<String>,
    pub sample_pid_path: Option<String>,
    pub settings_value: Option<String>,
    pub device_config_value: Option<String>,
    pub root_kind: RootKind,
    pub root_allowlist_path: Option<String>,
    pub root_parser_version: Option<u16>,
    pub root_entries: u32,
    pub root_error: Option<String>,
}

/// SELinux 模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelinuxMode {
    Enforcing,
    Permissive,
    Disabled,
    #[default]
    Unknown,
}

impl SelinuxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SelinuxMode::Enforcing => "enforcing",
            SelinuxMode::Permissive => "permissive",
            SelinuxMode::Disabled => "disabled",
            SelinuxMode::Unknown => "unknown",
        }
    }
}

/// 自檢結果（`--deep` 才會有）。
#[derive(Debug, Clone, Default)]
pub struct SelfTest {
    pub performed: bool,
    pub passed: bool,
    pub steps: Vec<SelfTestStep>,
}

impl SelfTest {
    /// 沒做（淺層 probe）。
    pub fn not_performed() -> Self {
        SelfTest::default()
    }

    fn step(mut self, name: &str, ok: bool, detail: &str) -> Self {
        self.steps.push(SelfTestStep {
            step: name.to_string(),
            ok,
            detail: detail.to_string(),
        });
        self
    }

    /// 收尾：全部步驟成功才算通過。
    pub fn finish(mut self) -> Self {
        self.performed = true;
        self.passed = !self.steps.is_empty() && self.steps.iter().all(|step| step.ok);
        self
    }
}

/// 掛載點解析結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MountInfo {
    pub cgroup2_root: Option<String>,
    pub cgroup_v1_freezer_root: Option<String>,
    pub top_app_procs: Option<String>,
}

/// 解析 `/proc/self/mountinfo`。
///
/// 行格式：`id parent major:minor root mountpoint options optional… - fstype source superopts`。
/// `-` 之後的第一個欄位是 fstype。
pub fn parse_mountinfo(text: &str) -> MountInfo {
    let mut info = MountInfo::default();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(sep) = fields.iter().position(|field| *field == "-") else {
            continue;
        };
        let Some(fstype) = fields.get(sep + 1) else {
            continue;
        };
        // mountpoint 是第 5 欄（索引 4）。
        let mountpoint = fields.get(4).copied().unwrap_or("");
        if *fstype == "cgroup2" && info.cgroup2_root.is_none() {
            info.cgroup2_root = Some(mountpoint.to_string());
        }
        if *fstype == "cgroup" {
            let superopts = fields.get(sep + 3).copied().unwrap_or("");
            let source = fields.get(sep + 2).copied().unwrap_or("");
            let has_freezer = superopts.split(',').any(|opt| opt == "freezer")
                || source.contains("freezer")
                || mountpoint.contains("freezer");
            if has_freezer && info.cgroup_v1_freezer_root.is_none() {
                info.cgroup_v1_freezer_root = Some(mountpoint.to_string());
            }
        }
        if mountpoint.ends_with("top-app") || mountpoint.contains("/top-app") {
            info.top_app_procs = Some(format!("{mountpoint}/cgroup.procs"));
        }
    }
    info
}

/// 解析 `getprop` 輸出（`[key]: [value]`）。
pub fn parse_getprop(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        let Some(close) = rest.find(']') else {
            continue;
        };
        let key = &rest[..close];
        let tail = rest[close + 1..].trim_start();
        let Some(tail) = tail.strip_prefix(':') else {
            continue;
        };
        let tail = tail.trim_start();
        let Some(value) = tail.strip_prefix('[') else {
            continue;
        };
        let Some(end) = value.rfind(']') else {
            continue;
        };
        map.insert(key.to_string(), value[..end].to_string());
    }
    map
}

/// `/sys/fs/selinux/enforce` 的內容 → 模式。
pub fn selinux_mode_from_enforce(text: &str) -> SelinuxMode {
    match text.trim() {
        "1" => SelinuxMode::Enforcing,
        "0" => SelinuxMode::Permissive,
        "" => SelinuxMode::Unknown,
        _ => SelinuxMode::Unknown,
    }
}

/// 決定建議引擎與是否強制只監控（純函式）。
pub fn decide(facts: &Facts, selftest: &SelfTest) -> ProbeVerdict {
    let mounts = parse_mountinfo(&facts.mountinfo);
    let cgroup2 = mounts.cgroup2_root.is_some() && facts.cgroup_freeze_present;
    let cgroup1 = mounts.cgroup_v1_freezer_root.is_some();
    let binder_ok = facts.binder_opened.is_some()
        && info_ioctl_supported(facts)
        && freeze_ioctl_supported(facts);
    let mut reasons: Vec<String> = Vec::new();

    if facts.binder_opened.is_none() {
        reasons.push("找不到可開啟的 binder 裝置（/dev/binder 或 /dev/binderfs/binder）".into());
    } else if !info_ioctl_supported(facts) {
        reasons.push("BINDER_GET_FROZEN_INFO 不受支援（ENOTTY/ENOSYS 或未探測）".into());
    } else if !freeze_ioctl_supported(facts) {
        reasons.push("BINDER_FREEZE 不受支援（ENOTTY/ENOSYS 或未探測）".into());
    }
    if !facts.cgroup_freeze_present {
        reasons.push("找不到可寫的 cgroup.freeze".into());
    }
    if selftest.performed && !selftest.passed {
        reasons.push("凍結自檢未通過".into());
    }

    // 自檢失敗與「能力不足」同等對待：不得啟用引擎。
    let selftest_ok = !selftest.performed || selftest.passed;
    let (engine, forced) = if binder_ok && cgroup2 && selftest_ok {
        (EngineKind::CgroupV2Binder, false)
    } else if binder_ok && cgroup1 && selftest_ok {
        (EngineKind::CgroupV1Binder, false)
    } else {
        (EngineKind::None, true)
    };

    ProbeVerdict {
        engine_recommended: engine,
        // 只有在「真的沒有其他引擎」時才允許使用者選擇 SIGSTOP（仍需 ack）。
        sigstop_allowed: engine == EngineKind::None,
        monitor_only_forced: forced,
        reasons,
    }
}

fn freeze_ioctl_supported(facts: &Facts) -> bool {
    // EINVAL（沒有 binder_proc）與 EAGAIN（有待處理交易）都代表 ioctl 存在。
    errno_is_supported(facts.freeze_errno)
}

fn info_ioctl_supported(facts: &Facts) -> bool {
    // EINVAL 代表「ioctl 認得，只是這個 pid 沒有 binder_proc」→ 支援。
    errno_is_supported(facts.info_errno) || errno_is_supported(facts.info_errno_legacy)
}

fn errno_is_supported(errno: Option<i32>) -> bool {
    match errno {
        Some(0) => true,
        Some(value) => value == libc::EINVAL,
        None => false,
    }
}

/// 由事實建立完整報告。
pub fn build_report(facts: &Facts, selftest: &SelfTest, now_ms: u64) -> ProbeReport {
    let mounts = parse_mountinfo(&facts.mountinfo);
    let verdict = decide(facts, selftest);
    let version = if mounts.cgroup2_root.is_some() {
        2
    } else if mounts.cgroup_v1_freezer_root.is_some() {
        1
    } else {
        0
    };
    let (freeze_ioctl, info_ioctl) =
        if facts.info_errno_legacy.is_some() && facts.info_errno.is_none() {
            (FREEZE_LEGACY, INFO_LEGACY)
        } else {
            (FREEZE_PRIMARY, INFO_PRIMARY)
        };
    let framework_enabled = matches!(
        facts.settings_value.as_deref().map(str::trim),
        Some("enabled")
    ) || matches!(
        facts.device_config_value.as_deref().map(str::trim),
        Some("true") | Some("1")
    );
    let conflict_risk = if framework_enabled {
        if verdict.engine_recommended.is_freezer() {
            "high"
        } else {
            "low"
        }
    } else {
        "none"
    };
    let hints: Vec<String> = facts
        .getprop
        .iter()
        .filter(|(key, _)| {
            (key.starts_with("ro.miui")
                || key.starts_with("ro.oplus")
                || key.starts_with("ro.vivo")
                || key.starts_with("ro.build.version.opporom"))
                && !key.is_empty()
        })
        .map(|(key, _)| key.clone())
        .collect();

    ProbeReport {
        schema_version: crate::error::SCHEMA_VERSION,
        generated_ts_ms: now_ms,
        android: AndroidInfo {
            api_level: facts.api_level,
            release: facts.release.clone(),
            kernel_release: facts.kernel_release.clone(),
            arch: facts.arch.clone(),
            selinux_mode: facts.selinux_mode.as_str().to_string(),
        },
        cgroup: CgroupInfo {
            version,
            root: mounts.cgroup2_root.clone(),
            freeze_file: if facts.cgroup_freeze_present {
                Some("cgroup.freeze".to_string())
            } else {
                None
            },
            freezer_available: facts.cgroup_freeze_present,
            sample_pid_path: facts.sample_pid_path.clone(),
            cgroup_freeze_base: facts.cgroup_freeze_base.clone(),
        },
        binder: BinderInfo {
            devices: facts.binder_devices.clone(),
            opened: facts.binder_opened.clone(),
            freeze_ioctl,
            get_info_ioctl: info_ioctl,
            freeze_supported: freeze_ioctl_supported(facts),
            get_info_supported: info_ioctl_supported(facts),
            freeze_errno: facts.freeze_errno,
            errno_probe: BinderErrno {
                freeze: facts.freeze_errno,
                get_info: facts.info_errno,
            },
        },
        framework_freezer: FrameworkFreezerInfo {
            settings_value: facts.settings_value.clone(),
            device_config_value: facts.device_config_value.clone(),
            enabled_guess: framework_enabled,
            conflict_risk: conflict_risk.to_string(),
        },
        oem: OemInfo { hints },
        root: RootInfo {
            provider: facts.root_kind.as_str().to_string(),
            allowlist_path: facts.root_allowlist_path.clone(),
            allowlist_magic_ok: facts
                .root_parser_version
                .map(|version| (2..=4).contains(&version)),
            allowlist_version: facts.root_parser_version.map(u32::from),
            entries_parsed: facts.root_entries,
            error: facts.root_error.clone(),
        },
        self_test: SelfTestInfo {
            performed: selftest.performed,
            freeze_thaw_roundtrip: selftest.passed,
            steps: selftest.steps.clone(),
        },
        verdict,
    }
}

/// `probe --deep`：fork 一個子進程做 binder 凍結 round-trip（契約 §9.6）。
///
/// 為什麼需要 fork：`BINDER_FREEZE` 需要目標進程有 binder_proc，而 `sleep` 這類
/// 純 native 進程沒有。子進程先 `open(/dev/binder)` 取得 binder_proc，再讓父進程
/// 凍結它。
///
/// **只能在單執行緒階段呼叫**（daemon 啟動時或 CLI 的 probe），而且只在
/// `--deep` 時才會走到；失敗的每一步都會記錄在 `steps` 裡，不會 panic。
pub fn deep_self_test(device: &str) -> SelfTest {
    let mut steps: Vec<SelfTestStep> = Vec::new();

    let mut fds = [0i32; 2];
    // SAFETY: pipe 寫入兩個 fd。
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        steps.push(SelfTestStep {
            step: "pipe".into(),
            ok: false,
            detail: "建立管道失敗".into(),
        });
        return SelfTest {
            performed: true,
            passed: false,
            steps,
        };
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);

    // SAFETY: fork 在單執行緒階段呼叫。
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        steps.push(SelfTestStep {
            step: "fork".into(),
            ok: false,
            detail: "fork 失敗".into(),
        });
        // SAFETY: 關閉剛建立的 fd。
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        return SelfTest {
            performed: true,
            passed: false,
            steps,
        };
    }

    if pid == 0 {
        // === 子進程 ===
        // SAFETY: 只保留 write_fd 用來回報「已就緒」。
        unsafe {
            libc::close(read_fd);
        }
        let opened = RealBinder::open(std::path::Path::new(device)).is_ok();
        let byte: u8 = u8::from(opened);
        // SAFETY: 寫一個 byte 給父進程。
        unsafe {
            let _ = libc::write(write_fd, &byte as *const u8 as *const libc::c_void, 1);
            libc::close(write_fd);
        }
        if !opened {
            // SAFETY: 子進程直接結束。
            unsafe { libc::_exit(1) };
        }
        // 進入可被凍結的狀態（pause 會睡到收到訊號）。
        loop {
            // SAFETY: pause 只等待訊號。
            unsafe {
                libc::pause();
            }
        }
    }

    // === 父進程 ===
    // SAFETY: 只保留 read_fd。
    unsafe {
        libc::close(write_fd);
    }
    let mut byte = [0u8; 1];
    // SAFETY: 讀一個 byte；子進程一定會寫（無論成功或失敗）。
    let n = unsafe { libc::read(read_fd, byte.as_mut_ptr() as *mut libc::c_void, 1) };
    // SAFETY: 關閉讀端。
    unsafe {
        libc::close(read_fd);
    }
    let child_ready = n == 1 && byte[0] == 1;
    steps.push(SelfTestStep {
        step: "child_binder".into(),
        ok: child_ready,
        detail: if child_ready {
            format!("子進程已開啟 {device}")
        } else {
            format!("子進程無法開啟 {device}")
        },
    });

    let binder = RealBinder::open(std::path::Path::new(device)).map(|real| {
        crate::freezer::binder::Binder::new(
            Box::new(real),
            crate::freezer::binder::FREEZE_PRIMARY,
            crate::freezer::binder::INFO_PRIMARY,
            device,
        )
    });
    let binder = match binder {
        Ok(binder) => Some(binder),
        Err(err) => {
            steps.push(SelfTestStep {
                step: "parent_binder".into(),
                ok: false,
                detail: err.message,
            });
            None
        }
    };

    if let (true, Some(binder)) = (child_ready, binder.as_ref()) {
        let freeze = binder.freeze(pid, true, 200);
        steps.push(SelfTestStep {
            step: "binder_freeze".into(),
            ok: freeze.is_ok(),
            detail: freeze
                .as_ref()
                .err()
                .map(|err| format!("{:?}", err.code))
                .unwrap_or_else(|| "ok".into()),
        });
        if freeze.is_ok() {
            let info = binder.frozen_info(pid);
            steps.push(SelfTestStep {
                step: "binder_frozen_info".into(),
                ok: info.is_ok(),
                detail: info
                    .as_ref()
                    .err()
                    .map(|err| format!("{:?}", err.code))
                    .unwrap_or_else(|| "ok".into()),
            });
            let thaw = binder.freeze(pid, false, 0);
            steps.push(SelfTestStep {
                step: "binder_unfreeze".into(),
                ok: thaw.is_ok(),
                detail: thaw
                    .as_ref()
                    .err()
                    .map(|err| format!("{:?}", err.code))
                    .unwrap_or_else(|| "ok".into()),
            });
        }
    }

    // 收尾：務必殺掉子進程，避免留下孤兒。
    // SAFETY: 對我們自己 fork 的子進程送 SIGKILL。
    unsafe {
        libc::kill(pid, libc::SIGKILL);
        libc::waitpid(pid, std::ptr::null_mut(), 0);
    }

    let performed = true;
    let passed = !steps.is_empty() && steps.iter().all(|step| step.ok);
    SelfTest {
        performed,
        passed,
        steps,
    }
}

/// 真實收集（需要 `Shell` 與 root provider 狀態）。
pub fn collect(shell: &dyn Shell, root_state: &RootState) -> Facts {
    let mut facts = Facts {
        root_kind: root_state.kind,
        root_allowlist_path: None,
        root_parser_version: Some(root_state.granted.parser_version),
        root_entries: root_state.granted.uids.len() as u32,
        root_error: root_state.unavailable.clone(),
        ..Facts::default()
    };

    if let Ok(text) = fs::read_string_capped(Path::new("/proc/self/mountinfo"), 512 * 1024) {
        facts.mountinfo = text;
    }
    if let Ok(text) = shell.run("/system/bin/getprop", &[], 5_000) {
        facts.getprop = parse_getprop(&text.stdout);
    }
    facts.api_level = facts
        .getprop
        .get("ro.build.version.sdk")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    facts.release = facts
        .getprop
        .get("ro.build.version.release")
        .cloned()
        .unwrap_or_default();
    if let Some(mode) = facts.getprop.get("ro.boot.selinux") {
        facts.selinux_mode = match mode.as_str() {
            "enforcing" => SelinuxMode::Enforcing,
            "permissive" => SelinuxMode::Permissive,
            "disabled" => SelinuxMode::Disabled,
            _ => SelinuxMode::Unknown,
        };
    }
    if let Ok(text) = fs::read_string_capped(Path::new("/sys/fs/selinux/enforce"), 8) {
        facts.selinux_mode = selinux_mode_from_enforce(&text);
    }
    if let Ok(uname) = uname() {
        facts.kernel_release = uname.0;
        facts.arch = uname.1;
    }

    // binder：找裝置、開一個、用「不存在的 pid」探測 ioctl 是否被認得。
    for device in crate::freezer::binder::DEVICE_CANDIDATES {
        if Path::new(device).exists() {
            facts.binder_devices.push(device.to_string());
        }
    }
    if let Ok(real) = RealBinder::open(Path::new(crate::freezer::binder::DEVICE_CANDIDATES[0])) {
        facts.binder_opened = Some(crate::freezer::binder::DEVICE_CANDIDATES[0].to_string());
        // pid 1 幾乎不可能有 binder_proc → EINVAL 即代表 ioctl 可用。
        facts.info_errno = probe_info(&real, INFO_PRIMARY);
        facts.info_errno_legacy = probe_info(&real, INFO_LEGACY);
        facts.freeze_errno = probe_freeze(&real, FREEZE_PRIMARY);
    }

    // cgroup 樣本：Android 14+ 的 per-uid cgroup 可能在 `<root>/apps` 底下，
    // 因此用共用的 discover_base() 而不是硬找 `<root>/uid_*`（實機踩過）。
    if let Some(root) = parse_mountinfo(&facts.mountinfo).cgroup2_root {
        let root_path = std::path::Path::new(&root);
        if let Some(base) = crate::freezer::cgroup_v2::discover_base(root_path) {
            facts.cgroup_freeze_present = true;
            facts.cgroup_freeze_base = Some(base.to_string_lossy().into_owned());
            if let Some(sample) = crate::freezer::cgroup_v2::discover_sample(&base) {
                facts.sample_pid_path = Some(sample.to_string_lossy().into_owned());
            }
        }
    }

    facts.settings_value = shell
        .run(
            "/system/bin/settings",
            &["get", "global", "cached_apps_freezer"],
            5_000,
        )
        .ok()
        .map(|out| out.stdout.trim().to_string())
        .filter(|text| !text.is_empty() && text != "null");
    facts.device_config_value = shell
        .run(
            "/system/bin/device_config",
            &["get", "activity_manager_native_boot", "use_freezer"],
            5_000,
        )
        .ok()
        .map(|out| out.stdout.trim().to_string())
        .filter(|text| !text.is_empty() && text != "null");
    facts
}

/// 對不存在的 pid 探測 `BINDER_FREEZE`，回傳 errno。
///
/// EINVAL 是「有這個 ioctl，但沒有對應的 binder_proc」；這正是我們要的訊號。
fn probe_freeze(backend: &dyn BinderBackend, cmd: u32) -> Option<i32> {
    let info = crate::freezer::binder::FreezeInfo {
        pid: 0x7fff_fffe,
        enable: 1,
        timeout_ms: 0,
    };
    match backend.freeze(cmd, &info) {
        Ok(()) => Some(0),
        Err(err) => err.raw_os_error(),
    }
}

/// 對不存在的 pid 探測 `BINDER_GET_FROZEN_INFO`，回傳 errno。
fn probe_info(backend: &dyn BinderBackend, cmd: u32) -> Option<i32> {
    // 用一個幾乎不可能是真的 pid；重點是「驅動認不認這個 ioctl」。
    match backend.frozen_status(cmd, 0x7fff_fffe) {
        Ok(_) => Some(0),
        Err(err) => err.raw_os_error(),
    }
}

/// `c_char` → `u8`。`c_char` 在 x86 是 `i8`、在 aarch64 是 `u8`，因此這個轉換
/// 在 aarch64 上會被 clippy 視為多餘，但它是跨平台正確性所需。
#[allow(clippy::unnecessary_cast)]
fn c_char_to_u8(value: libc::c_char) -> u8 {
    value as u8
}

/// `uname` 的 (release, machine)。
pub fn uname() -> Result<(String, String)> {
    // SAFETY: uname 只寫入我們提供的緩衝區。
    let mut buf: libc::utsname = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::uname(&mut buf) };
    if rc != 0 {
        return Err(crate::error::AppError::from_errno(
            ErrorCode::EIo,
            std::io::Error::last_os_error().raw_os_error().unwrap_or(-1),
            "uname",
        ));
    }
    let cstr = |value: &[libc::c_char]| -> String {
        let bytes: Vec<u8> = value
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| c_char_to_u8(*c))
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok((cstr(&buf.release), cstr(&buf.machine)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTINFO: &str = "\
25 24 0:22 / /sys rw,nosuid,nodev,noexec,relatime shared:7 - sysfs sysfs rw
36 25 0:32 / /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime shared:9 - cgroup2 cgroup2 rw,nsdelegate
40 36 0:33 / /dev/cpuset rw,nosuid,nodev,noexec,relatime shared:11 - cgroup cgroup rw,cpuset
44 36 0:34 / /dev/freezer rw,nosuid,nodev,noexec,relatime shared:12 - cgroup cgroup rw,freezer
";

    #[test]
    fn parses_mountinfo_for_cgroup2_and_v1() {
        let info = parse_mountinfo(MOUNTINFO);
        assert_eq!(info.cgroup2_root.as_deref(), Some("/sys/fs/cgroup"));
        assert_eq!(info.cgroup_v1_freezer_root.as_deref(), Some("/dev/freezer"));
        assert!(info.top_app_procs.is_none());

        // top-app cpuset 也會被認出。
        let with_top =
            format!("{MOUNTINFO}50 36 0:35 / /sys/fs/cgroup/top-app rw - cgroup2 cgroup2 rw\n");
        let info = parse_mountinfo(&with_top);
        assert_eq!(
            info.top_app_procs.as_deref(),
            Some("/sys/fs/cgroup/top-app/cgroup.procs")
        );

        assert_eq!(parse_mountinfo(""), MountInfo::default());
        assert_eq!(
            parse_mountinfo("garbage without separator"),
            MountInfo::default()
        );
    }

    #[test]
    fn parses_getprop() {
        let text = "[ro.build.version.sdk]: [34]\n[ro.build.version.release]: [14]\n[ro.miui.ui.version.name]: [V816]\n";
        let map = parse_getprop(text);
        assert_eq!(
            map.get("ro.build.version.sdk").map(String::as_str),
            Some("34")
        );
        assert_eq!(
            map.get("ro.build.version.release").map(String::as_str),
            Some("14")
        );
        assert_eq!(
            map.get("ro.miui.ui.version.name").map(String::as_str),
            Some("V816")
        );
        assert!(parse_getprop("").is_empty());
        assert!(parse_getprop("[broken").is_empty());
    }

    #[test]
    fn parses_selinux_mode() {
        assert_eq!(selinux_mode_from_enforce("1\n"), SelinuxMode::Enforcing);
        assert_eq!(selinux_mode_from_enforce("0"), SelinuxMode::Permissive);
        assert_eq!(selinux_mode_from_enforce(""), SelinuxMode::Unknown);
        assert_eq!(selinux_mode_from_enforce("x"), SelinuxMode::Unknown);
    }

    fn good_facts() -> Facts {
        Facts {
            api_level: 34,
            release: "14".into(),
            kernel_release: "5.15.0".into(),
            arch: "aarch64".into(),
            selinux_mode: SelinuxMode::Enforcing,
            mountinfo: MOUNTINFO.to_string(),
            getprop: HashMap::new(),
            binder_devices: vec!["/dev/binder".into()],
            binder_opened: Some("/dev/binder".into()),
            info_errno: Some(libc::EINVAL),
            info_errno_legacy: None,
            freeze_errno: Some(libc::EINVAL),
            cgroup_freeze_present: true,
            cgroup_freeze_base: Some("/sys/fs/cgroup".into()),
            sample_pid_path: Some("/sys/fs/cgroup/uid_10234/pid_12001/cgroup.freeze".into()),
            settings_value: Some("disabled".into()),
            device_config_value: Some("false".into()),
            root_kind: RootKind::KernelSu,
            root_allowlist_path: Some("/data/adb/ksu/.allowlist".into()),
            root_parser_version: Some(4),
            root_entries: 3,
            root_error: None,
        }
    }

    #[test]
    fn recommends_cgroup_v2_binder_when_everything_is_available() {
        let facts = good_facts();
        let verdict = decide(&facts, &SelfTest::not_performed());
        assert_eq!(verdict.engine_recommended, EngineKind::CgroupV2Binder);
        assert!(!verdict.monitor_only_forced);
        assert!(!verdict.sigstop_allowed);
        assert!(verdict.reasons.is_empty(), "{:?}", verdict.reasons);
    }

    #[test]
    fn falls_back_to_v1_and_then_none() {
        // 沒有 cgroup2 → v1。
        let mut facts = good_facts();
        facts.mountinfo = MOUNTINFO.replace("cgroup2 cgroup2", "cgroup cgroup");
        facts.cgroup_freeze_present = false;
        assert_eq!(
            decide(&facts, &SelfTest::not_performed()).engine_recommended,
            EngineKind::CgroupV1Binder
        );

        // 沒有 binder → none + 強制監控 + 允許 SIGSTOP。
        let mut facts = good_facts();
        facts.binder_opened = None;
        let verdict = decide(&facts, &SelfTest::not_performed());
        assert_eq!(verdict.engine_recommended, EngineKind::None);
        assert!(verdict.monitor_only_forced);
        assert!(verdict.sigstop_allowed);
        assert!(verdict.reasons.iter().any(|r| r.contains("binder")));
    }

    #[test]
    fn unsupported_ioctl_is_detected() {
        let mut facts = good_facts();
        facts.info_errno = Some(libc::ENOTTY);
        let verdict = decide(&facts, &SelfTest::not_performed());
        assert_eq!(verdict.engine_recommended, EngineKind::None);
        assert!(verdict.monitor_only_forced);
    }

    #[test]
    fn legacy_constant_is_used_when_only_it_works() {
        let mut facts = good_facts();
        facts.info_errno = None;
        facts.info_errno_legacy = Some(libc::EINVAL);
        let report = build_report(&facts, &SelfTest::not_performed(), 1_000);
        assert_eq!(report.binder.freeze_ioctl, FREEZE_LEGACY);
        assert_eq!(report.binder.get_info_ioctl, INFO_LEGACY);
        assert_eq!(
            report.verdict.engine_recommended,
            EngineKind::CgroupV2Binder
        );
    }

    #[test]
    fn failed_self_test_forces_monitor_only() {
        let facts = good_facts();
        let selftest = SelfTest::default()
            .step("freeze", true, "ok")
            .step("thaw", false, "frozen 仍是 1")
            .finish();
        let verdict = decide(&facts, &selftest);
        assert!(verdict.monitor_only_forced);
        assert!(verdict.reasons.iter().any(|r| r.contains("自檢")));
    }

    #[test]
    fn report_shape_and_conflict_risk() {
        let mut facts = good_facts();
        facts.settings_value = Some("enabled".into());
        facts
            .getprop
            .insert("ro.miui.ui.version.name".into(), "V816".into());
        let report = build_report(&facts, &SelfTest::not_performed(), 1_234);
        let value = serde_json::to_value(&report).expect("序列化");
        for key in [
            "schema_version",
            "generated_ts_ms",
            "android",
            "cgroup",
            "binder",
            "framework_freezer",
            "oem",
            "root",
            "self_test",
            "verdict",
        ] {
            assert!(value.get(key).is_some(), "缺少欄位 {key}");
        }
        assert_eq!(value["android"]["api_level"], serde_json::json!(34));
        assert_eq!(value["cgroup"]["version"], serde_json::json!(2));
        assert_eq!(
            value["binder"]["get_info_ioctl"],
            serde_json::json!(INFO_PRIMARY)
        );
        assert_eq!(
            value["framework_freezer"]["enabled_guess"],
            serde_json::json!(true)
        );
        assert_eq!(
            value["framework_freezer"]["conflict_risk"],
            serde_json::json!("high")
        );
        assert_eq!(value["root"]["provider"], serde_json::json!("kernelsu"));
        assert_eq!(value["root"]["allowlist_version"], serde_json::json!(4));
        assert_eq!(value["oem"]["hints"].as_array().map(Vec::len), Some(1));
        assert_eq!(value["generated_ts_ms"], serde_json::json!(1_234));
    }

    #[test]
    fn v1_but_no_cgroup2_reports_version_one() {
        let mut facts = good_facts();
        facts.mountinfo = MOUNTINFO.replace("cgroup2 cgroup2", "cgroup cgroup");
        facts.cgroup_freeze_present = false;
        let report = build_report(&facts, &SelfTest::not_performed(), 0);
        assert_eq!(report.cgroup.version, 1);
        assert!(!report.cgroup.freezer_available);
    }
}
