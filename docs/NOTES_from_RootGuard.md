# 從舊作 `RootGuard Pro v2.1.6` 繼承的技術資產

來源：`RootGuard_Pro_v2.1.6_Project.zip`（sha256 `3e92a8da…`），只取「已實機驗證過的知識」，
程式碼不直接搬（本專案的錯誤處理、狀態機、模組邊界都不同）。

| 舊作位置 | 學到的東西 | 在本專案的落點 |
| --- | --- | --- |
| `src/whitelist.rs` `read_ksu()` | KernelSU `/data/adb/ksu/.allowlist`：magic `0x7f4b5355`、version 4、entry 784B、`key@4`/`curr_uid@260`/`allow_su@264`；實機檔案 27448 = 8 + 35×784 | 契約 §9.7.1、§13 #17；Phase B `rootmgr/ksu.rs` |
| `src/whitelist.rs` `read_apatch()` | `/data/adb/ap/package_config` 是 **CSV**，表頭 `pkg,exclude,allow,uid`，`allow=="1"` 才是授權 | 契約 §9.7.2、§13 #19；`rootmgr/apatch.rs` |
| `src/whitelist.rs` `read_magisk()` | `magisk --sqlite` 兩段查詢（含 `until` 到期）、輸出以 `uid=<n>` token 解析；非空但解析不出 → 視為錯誤 | 契約 §9.7.3、§13 #20；`rootmgr/magisk.rs` |
| `src/whitelist.rs` `detect_ksu/apatch()` | 管理器包名不能硬編碼：`/data/adb/ksu/.dynamic_managers`、`/data/adb/ap/manager_package`、`ksud`/`apd`/`fpd` 內的 `<pkg>.ui.MainActivity` 與 `L…/ui/MainActivity;` | 契約 §9.7.4、§9.10.2、D33；`rootmgr/manager.rs` |
| `src/whitelist.rs` `appid()` / `packages.list` | `uid % 100000`；`packages.list` 每行 `<pkg> <uid> <debuggable> <dataDir> <seinfo> <gids>` | 契約 §5、§7.2 L1 |
| `src/action.rs` `cgroup_has_uid()` | cgroup 路徑的 `uid_<n>` 必須「後面不能接數字」才匹配，否則 `uid_10123` 會吃到 `uid_101230` | 契約 §7.5 #5；`freezer/cgroup_v2.rs` |
| `src/action.rs` `EXEMPT_NAMES` | 13 個核心進程名（`system_server`、`zygote`…）；`Name:` 被內核截斷為 15 字元，需前綴比對 | 契約 §7.5 #3；`filter/l1_system.rs` |
| `src/action.rs` `cgroup_pids()` | 略過 `/proc/<pid>/exe` 在 `/data/adb` 下的進程（管理器 daemon） | 契約 §7.5 #1、§9.10.2 |
| `src/action.rs` `framework_domain()` | SELinux `u:r:ksu:`／`u:r:su:`／`u:r:magisk:` 是管理器交派的 root shell，不可動 | 契約 §7.5 #2、§13 #43 |
| `src/action.rs` `run_capture()` | 子進程 stdout 導到**暫存檔**（避免 `dumpsys` 灌爆 pipe 造成死鎖）＋輪詢 `try_wait` ＋逾時 `kill` | 契約 §7.4 註、D25；Phase B `l5` collector |
| `src/action.rs` `Freeze`/`kill_pid()` | 一切「對 pid 動手」前先比對 `/proc/<pid>/stat` 第 22 欄 starttime，防 PID 重用 | 契約 D11、R6；`freezer/*`、`state.rs` |
| `src/main.rs` | `flock` 單例、`/proc/self/oom_score_adj = -1000`、`signal()` + `AtomicBool STOP`、`poll(inotify_fd, timeout)` 主迴圈（不忙等） | 契約 §9.10.1、D32；`daemon.rs`、`guardian.rs` |
| `src/main.rs` `setup_inotify()` | **watch 必須掛父目錄**：Android 用 rename 更新檔案，掛在檔案上的 watch 會失效 | 契約 D32；`util/fs.rs` 已實作 |
| `module/service.sh` | 等 `boot_completed`（上限 60×5s）、`disable` 即退出、第一次啟動寫預設設定、日誌過大先清空、`nohup … --daemon` | 契約 §3、Phase D |
| `module/sepolicy.rule` | 純監控用不到額外規則；要寫 cgroup 時先用 `dmesg | grep avc` 確認 | 契約 §9.9 A2、Phase D |
| `module/webroot/style.css` | 液態玻璃三層結構（`backdrop-filter` + `::before` 追手指高光 + `::after` mask-composite 折射邊）＋ `glass-off`／`@supports`／`prefers-reduced-motion` 三種降級 | 契約 §14.5 |
| `module/webroot/app.js` | `ksu.exec(cmd, '{}', cb)`：第二參數是 JSON **字串**、callback `(errno, stdout, stderr)`、舊版同步回傳字串 | 契約 §14.5 補充、§14.1 |
| `module/webroot/app.js` `renderXxx()` | 全部用 `textContent`；只有靜態模板用 `innerHTML` | 契約 §14.4、I11 |

## 明確不繼承的部分

- **SIGSTOP/SIGKILL/uninstall 的強制處置流程**：本專案是「凍結」而非「移除」，永不 kill 使用者 App。
- **`uninstall` 模式**：本專案最積極只到「積極墓碑模式」，沒有移除能力。
- **單檔 `main.rs` 巨型分派**：本專案依契約拆成 `daemon.rs`/`ipc.rs`/`cli.rs`。
- **無模擬模式的 WebUI**：本專案要求 `typeof window.ksu === 'undefined'` 時進模擬模式（規格 7.1）。
