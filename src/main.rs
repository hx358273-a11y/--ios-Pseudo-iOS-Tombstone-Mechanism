//! 進入點與組裝：argv 分派、daemon 啟動流程、主迴圈、signal。
//!
//! 契約對照：§9.1（引擎選擇）、§10.6（CLI 行為）、五（自癒）、D7（啟動順序）、§15。
//!
//! 啟動順序（D7，刻意固定）：
//! ```text
//! 鎖 → 讀設定/白名單/保護清單 → 讀 boot_id／狀態 → 建套件索引 → 載入 root 清單
//!   → probe（含引擎自檢）→ 建引擎 → 啟動自檢解凍殘留 → spawn guardian
//!   → 綁 socket + IPC 執行緒 → 主迴圈
//! ```
//!
//! 主迴圈是**單執行緒**（D41）：每 20ms 醒一次，分別檢查「喚醒輪詢」與「主 tick」
//! 是否到期。同一時間只有一個持有者能碰 binder fd 與 `Daemon`，不需要跨執行緒鎖競爭。

#![allow(dead_code)]

mod cli;
mod config;
mod daemon;
mod error;
mod filter;
mod freezer;
mod guardian;
mod handler;
mod ipc;
mod log;
mod model;
mod pkg;
mod probe;
mod rootmgr;
mod scan;
mod state;
mod stats;
mod util;
mod watch;
mod watchdog;

use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::{ProtectedCore, Settings, Whitelist};
use crate::daemon::{Daemon, DaemonInit, DaemonPaths, DisablePaths};
use crate::error::{err_envelope, ok_envelope, AppError, ErrorCode};
use crate::filter::{L5Snapshot, SysFacts};
use crate::freezer::binder::Binder;
use crate::freezer::cgroup_v2::CgroupV2;
use crate::freezer::{FreezeOpts, NoopEngine, OwnedCgroupV2BinderEngine};
use crate::handler::DaemonHandler;
use crate::ipc::IpcConfig;
use crate::model::{RootKind, WakeReason};
use crate::rootmgr::RootState;
use crate::scan::{RealProcFs, ScanConfig};
use crate::state::{BootGuard, SafeModeMarker, SafeModeReason, StateStore};
use crate::util::shell::RealShell;
use crate::util::{fs, Clock, SystemClock};

/// `SIGTERM`／`SIGINT` → 主迴圈優雅結束。
static STOP: AtomicBool = AtomicBool::new(false);
/// `SIGHUP` → 重新載入設定。
static RELOAD: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(signal: libc::c_int) {
    if signal == libc::SIGHUP {
        RELOAD.store(true, Ordering::SeqCst);
    } else {
        STOP.store(true, Ordering::SeqCst);
    }
}

/// 執行模式。
#[derive(Debug, PartialEq, Eq)]
enum RunMode {
    Daemon,
    Guardian(i32),
    Cli(Vec<String>),
}

/// argv 分派（`--daemon`／`--guardian <fd>`／其餘視為 CLI）。
fn classify_args(args: &[String]) -> RunMode {
    match args.first().map(String::as_str) {
        Some("--daemon") | Some("daemon") => RunMode::Daemon,
        Some("--guardian") => {
            let fd = args.get(1).and_then(|v| v.parse::<i32>().ok()).unwrap_or(3);
            RunMode::Guardian(fd)
        }
        _ => RunMode::Cli(args.to_vec()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match classify_args(&args) {
        RunMode::Guardian(fd) => guardian::run(fd),
        RunMode::Daemon => run_daemon(),
        RunMode::Cli(rest) => run_cli(&rest),
    };
    std::process::exit(code);
}

// ------------------------------------------------------------------- CLI ---

fn run_cli(args: &[String]) -> i32 {
    let parsed = match cli::parse(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            let now = util::now_ms();
            println!("{}", cli::render(&err_envelope("", now, &err), false));
            return err.exit_code();
        }
    };
    let now = util::now_ms();
    let response = match run_command(&parsed.command, parsed.flags.dry_run) {
        Ok(data) => ok_envelope("cli", now, data),
        Err(err) => err_envelope("cli", now, &err),
    };
    println!("{}", cli::render(&response, parsed.flags.pretty));
    cli::exit_code(&response)
}

fn run_command(command: &cli::Command, dry_run: bool) -> Result<serde_json::Value, AppError> {
    if command.is_offline() {
        return run_offline(command);
    }
    let request = cli::to_request(command, "cli", dry_run)
        .ok_or_else(|| AppError::new(ErrorCode::EInternal, "離線指令不應走到 IPC"))?;
    ipc_call(&request)
}

/// 離線指令（不需要 daemon）。
fn run_offline(command: &cli::Command) -> Result<serde_json::Value, AppError> {
    let paths = DaemonPaths::android();
    match command {
        cli::Command::Version => Ok(cli::offline_version()),
        cli::Command::Probe { .. } => {
            let shell = RealShell::new(&paths.run_dir);
            let root = load_root_state(&shell);
            Ok(cli::offline_probe(
                &shell,
                &root,
                matches!(command, cli::Command::Probe { deep: true }),
            ))
        }
        cli::Command::UnfreezeAll { force: true } => {
            let boot_id = fs::read_boot_id().unwrap_or_default();
            let store = StateStore::new(&paths.frozen_state);
            let outcome = store.load(&boot_id, util::now_ms(), std::process::id())?;
            if outcome.is_corrupt() {
                return Err(AppError::new(
                    ErrorCode::EStateCorrupt,
                    "frozen.state 無法解析，拒絕在不知道記錄的情況下任意解凍",
                ));
            }
            Ok(cli::RealUnfreezer::android().run(&outcome.state, 0))
        }
        _ => Err(AppError::new(ErrorCode::EInternal, "此指令不支援離線執行")),
    }
}

/// 走 IPC：連線 → 寫一幀 → 讀一幀。
fn ipc_call(request: &ipc::Request) -> Result<serde_json::Value, AppError> {
    let paths = DaemonPaths::android();
    let mut stream = std::os::unix::net::UnixStream::connect(&paths.sock).map_err(|err| {
        AppError::new(
            ErrorCode::EDaemonDown,
            format!("daemon 未運行（{}）：{err}", paths.sock.display()),
        )
        .with_detail("socket", serde_json::json!(paths.sock.to_string_lossy()))
    })?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_millis(8_000)))
        .ok();
    let payload = serde_json::to_vec(request)
        .map_err(|err| AppError::new(ErrorCode::EInternal, format!("請求序列化失敗：{err}")))?;
    ipc::write_frame(&mut stream, &payload)?;
    let frame = ipc::read_frame(&mut stream, ipc::MAX_FRAME_BYTES)?
        .ok_or_else(|| AppError::new(ErrorCode::EIpcTimeout, "daemon 未回應"))?;
    let value: serde_json::Value = serde_json::from_slice(&frame)
        .map_err(|err| AppError::new(ErrorCode::EJsonParse, format!("回應解析失敗：{err}")))?;
    // daemon 回的是完整 envelope；這裡拆一層再交給 run_cli 統一包裝，
    // 否則會出現 `{"data":{"data":{...}}}`（實機 bug）。
    cli::unwrap_envelope(value)
}

// ---------------------------------------------------------------- daemon ---

fn run_daemon() -> i32 {
    let paths = DaemonPaths::android();
    for dir in [
        &paths.config_dir,
        &paths.state_dir,
        &paths.run_dir,
        &paths.logs_dir,
    ] {
        if let Err(err) = fs::ensure_dir(dir, 0o700) {
            eprintln!("itombstoned: 建立 {} 失敗：{}", dir.display(), err.message);
            return 1;
        }
    }

    // 單例鎖（flock）：第二個 daemon 直接退出。
    let _lock = match acquire_lock(&paths.lock) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("itombstoned: {}", err.message);
            return err.exit_code();
        }
    };
    let _ = std::fs::write(&paths.pid, std::process::id().to_string());

    let boot_id = fs::read_boot_id().unwrap_or_default();
    // 先用預設值初始化日誌；真正的設定（含 LKG）在下面載入。
    let settings = Settings::default();
    if let Err(err) = log::init(
        &paths.logs_dir,
        "itombstoned.log",
        settings.log.max_bytes,
        settings.log.max_files,
        settings.log.level,
    ) {
        eprintln!("itombstoned: 日誌初始化失敗：{}", err.message);
    }
    log::info("daemon", &format!("啟動：pid={}", std::process::id()));
    log::info("daemon", &format!("boot_id={boot_id}"));

    // 安裝 signal handler（在建立執行緒之前）。
    // SAFETY: handler 只設定 atomic 旗標（async-signal-safe）。
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    // daemon 自己不被 lmkd 殺（契約 §9.10.1）。
    let _ = std::fs::write("/proc/self/oom_score_adj", "-1000");

    // 舊版把 whitelist.json／settings.json 放在模組目錄裡，模組更新時會被整包替換掉。
    // 這裡把舊資料搬到新的可寫資料目錄（只搬一次，不覆蓋新資料）。
    migrate_user_data(&paths);

    let shell = RealShell::new(&paths.run_dir);
    let boot_guard_path = paths.state_dir.join("boot_guard");
    let mut boot_guard = BootGuard::load(&boot_guard_path);
    let marker = SafeModeMarker::new(paths.state_dir.join("safe_mode"));

    // 設定與白名單都保留 last-known-good（D4）。
    let mut settings_lkg: Option<Settings> = None;
    let mut whitelist_lkg: Option<Whitelist> = None;
    let (loaded_settings, settings_ok) = load_settings_lkg(&paths, &mut settings_lkg);
    let mut settings = loaded_settings;
    let (whitelist, whitelist_ok) = load_whitelist_lkg(&paths, &mut whitelist_lkg);
    let core = ProtectedCore::load(&paths.protected_core).unwrap_or_else(|err| {
        log::warn(
            "config",
            &format!("protected_core.json 問題：{}（改用內建）", err.message),
        );
        ProtectedCore::builtin()
    });

    let pkg_source = pkg::AndroidPkgSource::new(&shell);
    let built = pkg::build_index(&pkg_source, util::now_ms());
    for issue in &built.issues {
        log::warn("pkg", &format!("{:?}: {}", issue.code, issue.message));
    }
    let pkg_index = built.index;

    let root_state = load_root_state(&shell);
    if !root_state.is_available() {
        log::warn(
            "root",
            &format!("root 清單不可用：{:?}", root_state.unavailable),
        );
    }

    let facts = probe::collect(&shell, &root_state);
    let report = probe::build_report(&facts, &probe::SelfTest::not_performed(), util::now_ms());
    log::info(
        "probe",
        &format!(
            "引擎建議={} 強制監控={}",
            report.verdict.engine_recommended.as_str(),
            report.verdict.monitor_only_forced
        ),
    );

    // 引擎判定以「實際能力」為準，而不是只看 probe 的建議值：
    // 實機曾出現 probe 判 none、但 binder 與 cgroup 其實都可用。
    let (binder, binder_error) = match Binder::open_default() {
        Ok(binder) => (Some(Arc::new(binder)), None),
        Err(err) => (None, Some(err.message)),
    };
    let cgroup = Arc::new(CgroupV2::android());
    let cgroup_check = cgroup_freeze_capability(cgroup.root());
    let mut engine_problems: Vec<String> = Vec::new();
    if let Some(err) = &binder_error {
        engine_problems.push(format!("binder：{err}"));
    }
    if let Err(err) = &cgroup_check {
        engine_problems.push(format!("cgroup：{err}"));
    }
    if !report.verdict.engine_recommended.is_freezer() && engine_problems.is_empty() {
        engine_problems.push(format!(
            "probe 建議 {}（保守看待）",
            report.verdict.engine_recommended.as_str()
        ));
    }
    let engine_usable = binder.is_some() && cgroup_check.is_ok();
    let opts = FreezeOpts {
        binder_timeout_ms: settings.freezer.binder_timeout_ms,
        verify_timeout_ms: u64::from(settings.freezer.verify_timeout_ms),
        unfreeze_order: settings.freezer.unfreeze_order,
    };
    let engine: Box<dyn daemon::FreezeOps> = match &binder {
        Some(binder) if engine_usable => Box::new(OwnedCgroupV2BinderEngine::new(
            binder.clone(),
            cgroup.clone(),
            opts,
        )),
        _ => Box::new(NoopEngine),
    };
    if engine_usable {
        log::info("engine", "cgroup_v2_binder 就緒");
    } else {
        log::warn(
            "engine",
            &format!("引擎不可用：{}", engine_problems.join("；")),
        );
    }

    let store = StateStore::new(&paths.frozen_state);
    let now = util::now_ms();
    let outcome = match store.load(&boot_id, now, std::process::id()) {
        Ok(outcome) => outcome,
        Err(err) => {
            log::error("state", &format!("讀取 frozen.state 失敗：{}", err.message));
            return 1;
        }
    };
    if let Some(reason) = &outcome.corrupt {
        log::error("state", &format!("frozen.state 損壞：{reason}"));
    }
    if outcome.stale_boot {
        log::info("state", "上次開機的殘留已失效（boot_id 不符）");
    }

    // 必須用真實時鐘：FixedClock 會讓 `now_ms()` 永遠停在啟動時刻，
    // 寬限期／冷卻／喚醒統計就永遠不會推進（實機 `uptime_ms: 0` 就是這個）。
    let clock = Arc::new(SystemClock);
    let mut daemon = Daemon::new(DaemonInit {
        settings: settings.clone(),
        whitelist,
        core,
        root: root_state,
        pkg: pkg_index,
        frozen: outcome.state,
        store,
        engine,
        clock: Box::new(clock.clone()),
        disable_paths: DisablePaths::android(),
        l5: L5Snapshot::unavailable(),
        sys: SysFacts::empty(),
    });
    let monitor_only_forced = report.verdict.monitor_only_forced;
    daemon.set_paths(paths.clone());
    daemon.started_ms = now;
    daemon.probe = Some(report);
    if !engine_usable {
        daemon.push_issue(crate::model::Issue::warn(
            crate::model::IssueCode::EngineUnavailable,
            format!("凍結引擎不可用：{}", engine_problems.join("；")),
        ));
    }

    // 安全模式判定（契約 §8.4）：標記 → boot guard → 設定損壞 → 引擎不可用。
    if let Some(reason) = marker.read() {
        log::warn(
            "daemon",
            &format!("偵測到安全模式標記：{}", reason.as_str()),
        );
        daemon.enter_safe_mode(reason);
        if reason == SafeModeReason::Watchdog {
            // watchdog 只看門狗一次（例如開機時 dumpsys 太慢）；
            // 只讓「本次開機」進安全模式，標記消費掉，避免永久卡住。
            if let Err(err) = marker.clear() {
                log::warn(
                    "daemon",
                    &format!("清除 watchdog 標記失敗：{}", err.message),
                );
            }
        }
    } else if boot_guard.tripped(daemon.settings.boot_guard.max_strikes) {
        log::warn(
            "daemon",
            &format!(
                "boot_guard 連續 {} 次未穩定，進入安全模式",
                boot_guard.count()
            ),
        );
        let _ = marker.write(SafeModeReason::BootGuard);
        daemon.enter_safe_mode(SafeModeReason::BootGuard);
    } else if !settings_ok || !whitelist_ok {
        log::warn("daemon", "設定檔損壞且無上次良好版本，進入安全模式");
        let _ = marker.write(SafeModeReason::ConfigInvalid);
        daemon.enter_safe_mode(SafeModeReason::ConfigInvalid);
    } else if monitor_only_forced {
        log::warn("daemon", "引擎不可用，僅監控模式");
        daemon.enter_safe_mode(SafeModeReason::EngineUnavailable);
    }

    // 啟動自檢解凍（D7：guardian 之前）。
    if let Ok(actions) = daemon.unfreeze_all(WakeReason::StartupRescue) {
        if !actions.is_empty() {
            log::info("daemon", &format!("啟動自檢解凍 {} 個項目", actions.len()));
        }
    }

    // Guardian（必須在任何執行緒之前）。
    let mut guardian = match guardian::spawn() {
        Ok(handle) => {
            log::info("guardian", "已啟動");
            Some(handle)
        }
        Err(err) => {
            log::error("guardian", &format!("啟動失敗：{}", err.message));
            None
        }
    };

    let guardian_alive = guardian.is_some();
    // IPC 執行緒。
    let shared = Arc::new(Mutex::new(daemon));
    if let Ok(mut guard) = shared.lock() {
        guard.guardian_alive = guardian_alive;
    }
    let listener = match ipc::bind(&paths.sock) {
        Ok(listener) => listener,
        Err(err) => {
            log::error("ipc", &format!("綁定 socket 失敗：{}", err.message));
            return 1;
        }
    };
    // Priming：先掃描＋tick 一次，讓 `last_scan` 有內容。
    // 否則 IPC 在第一個 tick 之前被查詢時，`list_apps` 會回空清單（Phase E 自查發現）。
    {
        let scan_cfg = ScanConfig {
            cgroup_root: cgroup.root().to_path_buf(),
            cpuset_top_app_procs: std::path::PathBuf::from("/sys/fs/cgroup/top-app/cgroup.procs"),
            ..ScanConfig::default()
        };
        let index = match shared.lock() {
            Ok(guard) => guard.pkg.clone(),
            Err(_) => pkg::PkgIndex::empty(0),
        };
        let scan = scan::scan(&RealProcFs, &index, &scan_cfg, now);
        if let Ok(mut guard) = shared.lock() {
            let _ = guard.tick(now, &scan, &[]);
        }
    }

    let ipc_cfg = IpcConfig {
        allow_shell_uid: settings.ipc.allow_shell_uid,
        ..IpcConfig::default()
    };
    let handler: Arc<Mutex<dyn ipc::Handler>> =
        Arc::new(Mutex::new(DaemonHandler::new(shared.clone())));
    let ipc_thread = std::thread::spawn(move || {
        if let Err(err) = ipc::serve(listener, handler, ipc_cfg) {
            log::error("ipc", &format!("serve 結束：{}", err.message));
        }
    });

    let heartbeat = Arc::new(AtomicU64::new(util::mono_ms()));
    let watchdog = watchdog::spawn(
        heartbeat.clone(),
        watchdog::WatchdogConfig {
            timeout_ms: 20_000,
            ..watchdog::WatchdogConfig::default()
        },
        marker.clone(),
    );
    let mut collector = filter::l5_collector::L5Collector::new(
        &shell,
        filter::l5_collector::CollectorConfig {
            min_interval_ms: u64::from(settings.l5.min_interval_ms),
            dumpsys_timeout_ms: u64::from(settings.l5.dumpsys_timeout_ms),
            ..filter::l5_collector::CollectorConfig::default()
        },
    );
    // 開機尖峰時 dumpsys 可能很慢；第一次 L5 取樣延後 5 秒。
    collector.next_allowed_ms = util::now_ms() + 5_000;
    let exit = main_loop(
        &shared,
        &paths,
        &binder,
        &cgroup,
        &shell,
        &mut settings,
        &mut collector,
        &heartbeat,
        &mut boot_guard,
    );
    // 正常關閉前先停看門狗，避免它把正在收尾的行程殺掉。
    watchdog.stop();

    // 優雅結束：先解凍（契約 五-5），再讓 guardian 看到空狀態。
    if let Ok(mut guard) = shared.lock() {
        let _ = guard.unfreeze_all(WakeReason::Shutdown);
    }
    if let Some(handle) = guardian.as_mut() {
        handle.close();
    }
    let _ = std::fs::remove_file(&paths.sock);
    drop(ipc_thread);
    exit
}

/// 主迴圈：每 20ms 醒一次，分別處理喚醒輪詢與主 tick。
///
/// 參數多達 9 個是刻意的：這些都是「組裝根」需要的長生命週期狀態，
/// 包成 struct 只是把同樣的欄位搬一次，沒有實際好處。
#[allow(clippy::too_many_arguments)]
fn main_loop(
    shared: &Arc<Mutex<Daemon>>,
    paths: &DaemonPaths,
    binder: &Option<Arc<Binder>>,
    cgroup: &Arc<CgroupV2>,
    shell: &RealShell,
    settings: &mut Settings,
    collector: &mut filter::l5_collector::L5Collector<'_>,
    heartbeat: &Arc<AtomicU64>,
    boot_guard: &mut BootGuard,
) -> i32 {
    let started_mono = util::mono_ms();
    let mut boot_guard_cleared = false;
    let stable_ms = u64::from(settings.boot_guard.stable_seconds) * 1_000;
    let scan_cfg = ScanConfig {
        cgroup_root: cgroup.root().to_path_buf(),
        cpuset_top_app_procs: std::path::PathBuf::from("/sys/fs/cgroup/top-app/cgroup.procs"),
        ..ScanConfig::default()
    };
    let procfs = RealProcFs;
    let mut next_tick = util::now_ms();
    let mut next_poll = util::now_ms();
    let mut next_pkg = util::now_ms() + 60_000;
    let mut top_app: Vec<i32> = Vec::new();

    while !STOP.load(Ordering::SeqCst) {
        let now = util::now_ms();
        // 每次迴圈更新心跳（看門狗看單調時鐘）。
        heartbeat.store(util::mono_ms(), Ordering::SeqCst);
        // 穩定運行達門檻 → 清除 boot_guard（契約 五-6）。
        if !boot_guard_cleared && util::mono_ms().saturating_sub(started_mono) >= stable_ms {
            if let Err(err) = boot_guard.clear() {
                log::warn("daemon", &format!("boot_guard 清零失敗：{}", err.message));
            } else {
                log::info("daemon", "已穩定運行，boot_guard 清零");
                boot_guard_cleared = true;
            }
        }
        if RELOAD.swap(false, Ordering::SeqCst) {
            *settings = load_settings(paths);
            if let Ok(mut guard) = shared.lock() {
                guard.settings = settings.clone();
                guard.whitelist = load_whitelist(paths);
                log::info("config", "設定與白名單已重新載入（SIGHUP）");
            }
        }

        // L5 取樣（限速 2s；失敗會讓快照不可用 → L5 fail-closed）。
        if collector.due(now) {
            let index = current_index(shared);
            let packages: std::collections::HashMap<String, u32> = index
                .all_entries()
                .iter()
                .map(|entry| (entry.package.clone(), entry.uid))
                .collect();
            heartbeat.store(util::mono_ms(), Ordering::SeqCst);
            let result = collector.collect(now, &packages);
            heartbeat.store(util::mono_ms(), Ordering::SeqCst);
            if let Ok(mut guard) = shared.lock() {
                guard.l5 = result.snapshot;
                for issue in result.issues {
                    guard.push_issue(issue);
                }
            }
        }

        // 喚醒輪詢（凍結集合非空時才啟用）。
        if now >= next_poll {
            if let Some(binder) = binder {
                if let Ok(mut guard) = shared.lock() {
                    let interval = guard.watch.interval_ms(&watch::WatchConfig {
                        frozen_poll_ms: settings.polling.frozen_poll_ms,
                        idle_poll_ms: settings.polling.idle_poll_ms,
                    });
                    if !guard.watch.is_empty() {
                        let sources = watch::WatchSources {
                            procfs: &procfs,
                            binder,
                            top_app: &top_app,
                        };
                        let wakes = watch::tick(&mut guard.watch, &sources, now);
                        if !wakes.is_empty() {
                            let actions = guard.apply_wakes(&wakes, now);
                            for action in &actions {
                                log::info("watch", &format!("{action:?}"));
                            }
                        }
                    }
                    next_poll = now.saturating_add(u64::from(interval));
                }
            } else {
                next_poll = now + 1_000;
            }
        }

        // 主 tick。
        if now >= next_tick {
            if now >= next_pkg {
                heartbeat.store(util::mono_ms(), Ordering::SeqCst);
                let source = pkg::AndroidPkgSource::new(shell);
                let built = pkg::build_index(&source, now);
                heartbeat.store(util::mono_ms(), Ordering::SeqCst);
                let complete = built.index.is_complete();
                if let Ok(mut guard) = shared.lock() {
                    guard.pkg = built.index;
                }
                // 開機時 package service 還沒起來（實機日誌：cmd package list 失敗），
                // 索引會是不完整的 → 3 秒後重試，完整後才拉長到 5 分鐘。
                next_pkg = now + if complete { 300_000 } else { 3_000 };
            }
            let index = current_index(shared);
            heartbeat.store(util::mono_ms(), Ordering::SeqCst);
            let scan = scan::scan(&procfs, &index, &scan_cfg, now);
            heartbeat.store(util::mono_ms(), Ordering::SeqCst);
            top_app = scan.top_app_pids.clone();
            if let Ok(mut guard) = shared.lock() {
                let actions = guard.tick(now, &scan, &[]);
                if !actions.is_empty() {
                    log::debug("daemon", &format!("tick 動作 {} 項", actions.len()));
                }
            }
            // 統計落盤（節流）。
            if let Ok(mut guard) = shared.lock() {
                let now2 = util::now_ms();
                let interval = u64::from(settings.stats.flush_interval_ms);
                if guard.stats.should_flush(now2, interval) {
                    let stats_path = paths.stats.clone();
                    let snapshot = guard.stats.clone();
                    guard.stats.mark_flushed(now2);
                    drop(guard);
                    if let Err(err) = snapshot.save(&stats_path) {
                        log::warn("stats", &format!("落盤失敗：{}", err.message));
                    }
                }
            }
            next_tick = now.saturating_add(u64::from(settings.polling.main_tick_ms));
        }

        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    log::info("daemon", "收到停止訊號，開始關閉");
    0
}

/// 取目前索引（掃描需要 `&PkgIndex`）。
fn current_index(shared: &Arc<Mutex<Daemon>>) -> pkg::PkgIndex {
    shared
        .lock()
        .map(|guard| guard.pkg.clone())
        .unwrap_or_else(|_| pkg::PkgIndex::empty(0))
}

// --------------------------------------------------------------- helpers ---

/// 檢查 cgroup v2 freezer 是否真的可用（回傳一個存在的 `cgroup.freeze` 路徑）。
///
/// daemon 可能被 `setsid` 拉出 session，自己的 pid 目錄不一定存在；
/// 因此先看自己的，再掃描任一 `uid_*/pid_*/cgroup.freeze`。
fn cgroup_freeze_capability(root: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let own = root
        .join(format!("uid_{}", std::process::id() % 100_000))
        .join(format!("pid_{}", std::process::id()))
        .join("cgroup.freeze");
    if own.exists() {
        return Ok(own);
    }
    let entries =
        std::fs::read_dir(root).map_err(|err| format!("無法讀取 {}：{err}", root.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("uid_") {
            continue;
        }
        if let Ok(pids) = std::fs::read_dir(entry.path()) {
            for pid in pids.flatten() {
                let freeze = pid.path().join("cgroup.freeze");
                if freeze.exists() {
                    return Ok(freeze);
                }
            }
        }
    }
    let top = root.join("cgroup.freeze");
    if top.exists() {
        return Ok(top);
    }
    Err(format!("{} 底下找不到任何 cgroup.freeze", root.display()))
}

/// 把舊位置（模組目錄內）的使用者資料搬到 `/data/adb/itombstone_pro/`。
///
/// 只在「新位置不存在、舊位置存在」時搬；搬完不刪舊檔（保底）。
fn migrate_user_data(paths: &DaemonPaths) {
    let pairs = [
        ("config/whitelist.json", &paths.whitelist),
        ("config/settings.json", &paths.settings),
    ];
    for (relative, destination) in pairs {
        let source = paths.module_dir.join(relative);
        if source == *destination || destination.exists() || !source.exists() {
            continue;
        }
        if let Some(parent) = destination.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::copy(&source, destination) {
            Ok(bytes) => log::info(
                "config",
                &format!(
                    "已遷移 {relative} → {}（{bytes} bytes）",
                    destination.display()
                ),
            ),
            Err(err) => log::warn(
                "config",
                &format!("遷移 {relative} 失敗：{err}（將使用預設值）"),
            ),
        }
    }
}

fn acquire_lock(path: &std::path::Path) -> Result<std::fs::File, AppError> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|err| AppError::io(ErrorCode::EIo, "open_lock", path, &err))?;
    // SAFETY: flock 只影響這個 fd。
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(AppError::new(
            ErrorCode::EDaemonAlreadyRunning,
            "單例鎖已被持有（daemon 已在執行）",
        ));
    }
    Ok(file)
}

/// 讀設定並保留 last-known-good（D4）。
fn load_settings_lkg(paths: &DaemonPaths, lkg: &mut Option<Settings>) -> (Settings, bool) {
    match Settings::load(&paths.settings) {
        Ok(settings) => {
            *lkg = Some(settings.clone());
            (settings, true)
        }
        Err(err) => {
            log::warn("config", &format!("settings.json 問題：{}", err.message));
            match lkg.clone() {
                Some(previous) => (previous, false),
                None => (Settings::default(), false),
            }
        }
    }
}

/// 讀白名單並保留 last-known-good（D4）。
fn load_whitelist_lkg(paths: &DaemonPaths, lkg: &mut Option<Whitelist>) -> (Whitelist, bool) {
    match Whitelist::load(&paths.whitelist) {
        Ok(whitelist) => {
            *lkg = Some(whitelist.clone());
            (whitelist, true)
        }
        Err(err) => {
            log::warn("config", &format!("whitelist.json 問題：{}", err.message));
            match lkg.clone() {
                Some(previous) => (previous, false),
                None => (Whitelist::default(), false),
            }
        }
    }
}

fn load_settings(paths: &DaemonPaths) -> Settings {
    match Settings::load(&paths.settings) {
        Ok(settings) => settings,
        Err(err) => {
            log::warn(
                "config",
                &format!("settings.json 問題：{}（改用預設）", err.message),
            );
            Settings::default()
        }
    }
}

fn load_whitelist(paths: &DaemonPaths) -> Whitelist {
    match Whitelist::load(&paths.whitelist) {
        Ok(whitelist) => whitelist,
        Err(err) => {
            log::warn(
                "config",
                &format!("whitelist.json 問題：{}（改用空清單）", err.message),
            );
            Whitelist::default()
        }
    }
}

/// 載入 root 清單（安裝套件對照給管理器偵測用）。
fn load_root_state(shell: &RealShell) -> RootState {
    let kind = rootmgr::detect_kind();
    if kind == RootKind::None {
        return RootState::none();
    }
    let mut installed: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    if let Ok(text) = fs::read_string_capped(
        std::path::Path::new(pkg::PACKAGES_LIST_PATH),
        fs::MAX_MEDIUM,
    ) {
        for line in pkg::parse_packages_list(&text) {
            installed.insert(line.package, line.uid);
        }
    }
    rootmgr::load(kind, shell, &installed)
}

/// 目前模式（診斷用）。
fn current_mode(shared: &Arc<Mutex<Daemon>>) -> crate::model::Mode {
    shared
        .lock()
        .map(|guard| guard.mode)
        .unwrap_or(crate::model::Mode::MonitorOnly)
}

/// 讓 `Clock` trait 在 `main` 有被使用（時鐘由 daemon 持有）。
fn _clock_touch(clock: &dyn Clock) -> u64 {
    clock.now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn migrates_legacy_module_config_to_data_dir() {
        let root = util::scratch_dir("migrate");
        let module = root.join("module");
        let data = root.join("data");
        std::fs::create_dir_all(module.join("config")).expect("dirs");
        std::fs::write(
            module.join("config/whitelist.json"),
            r#"{"schema_version":2,"apps":{"com.example.app":{"whitelist":true}}}"#,
        )
        .expect("old whitelist");
        let paths = DaemonPaths::layout(&module, &data);
        migrate_user_data(&paths);
        assert!(paths.whitelist.exists(), "舊白名單要搬到新位置");
        let loaded = crate::config::Whitelist::load(&paths.whitelist).expect("載入");
        assert!(loaded.is_protected("com.example.app"), "內容要保留");
        // 新位置已存在時不得覆蓋
        std::fs::write(
            module.join("config/whitelist.json"),
            r#"{"schema_version":2,"apps":{"com.other":{"whitelist":true}}}"#,
        )
        .expect("old2");
        migrate_user_data(&paths);
        let again = crate::config::Whitelist::load(&paths.whitelist).expect("載入");
        assert!(again.is_protected("com.example.app"));
        assert!(!again.is_protected("com.other"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn classifies_modes() {
        assert_eq!(classify_args(&args(&["--daemon"])), RunMode::Daemon);
        assert_eq!(classify_args(&args(&["daemon"])), RunMode::Daemon);
        assert_eq!(
            classify_args(&args(&["--guardian", "7"])),
            RunMode::Guardian(7)
        );
        assert_eq!(classify_args(&args(&["--guardian"])), RunMode::Guardian(3));
        assert_eq!(
            classify_args(&args(&["status"])),
            RunMode::Cli(args(&["status"]))
        );
        assert_eq!(classify_args(&args(&[])), RunMode::Cli(Vec::new()));
    }
}
