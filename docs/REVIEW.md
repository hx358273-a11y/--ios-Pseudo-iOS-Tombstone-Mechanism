# Phase E 自我審查（規格第十章 15 條）

審查範圍：Phase B/C/D 的全部輸出（`src/`、`webroot/`、`module/`、`build.sh`、CI）。
判定：**通過 / 部分 / 不通過**；不通過者已在本輪修正或明確列為待辦。

| # | 檢查項 | 判定 | 證據與說明 |
| --- | --- | --- | --- |
| 1 | 是否任何路徑只做 cgroup freeze、沒做 Binder freeze | **部分** | `freezer/mod.rs` 一律先 binder；唯一例外是 `BINDER_FREEZE` 回 `EINVAL` 且 `/proc/<pid>` 仍存在（D21：純 native 進程沒有 binder_proc）。此例外在 `FrozenProc.binder_frozen=false` 留痕，可用 `frozen.state` 稽核。**待實機確認** `EINVAL` 與「無 binder 上下文」的一一對應。 |
| 2 | UID 判定用 `uid % 100000`、處理 isolated 與共享 UID | **通過** | `pkg/uid_map.rs`＋`model::app_id`；`is_system_or_isolated_uid`；共享 UID 在 L1 一律不凍結（保守版，見 D9 註記）。 |
| 3 | 是否依賴 `packages.xml` 純文字解析，或用 `/proc/<pid>/maps` 判系統應用 | **通過** | 全專案沒有 `packages.xml`／`/proc/*/maps` 字串（grep 驗證）。系統判定只用 `cmd package list -s -f -U`、`packages.list`、APK 路徑前綴。 |
| 4 | Root allowlist 解析失敗 fail-closed、有版本/魔數檢查 | **通過** | `ksu.rs`：magic `0x7f4b5355`、version 2..4、entry 大小 776/784、entry version、allow 0/1；失敗回 `E_ROOT_LIST_UNAVAILABLE`，L2 只放行 `allow_freeze_confirmed`。 |
| 5 | 凍結前重評七層、要求所有進程 adj ≥ 900 | **通過** | `daemon::try_freeze` 第二次 `gate_before_freeze`（I6）；`l4_foreground` 要求全部進程 ≥900（I7），有邊界測試。 |
| 6 | 解凍觸發器涵蓋 adj 下降／binder async+sync／top-app；延遲 < 100ms；空集合降頻 | **部分** | 四種觸發全部實作且有優先序測試；空集合退回 1000ms。延遲 = 50ms 輪詢 + 處置，理論 < 100ms，但**未在實機量測**。 |
| 7 | `frozen.state`／guardian／啟動自檢／disable/remove／信號／看門狗／Boot Guard 全部實作且不衝突 | **通過** | 七項皆有實作與測試；看門狗走「標記 → SIGTERM/SIGKILL → guardian 救援」，與優雅關閉（先 `unfreeze_all` 再關 guardian）不衝突。 |
| 8 | 只解凍自己凍結的；尊重系統/OEM 已凍結者 | **部分** | daemon／guardian／`unfreeze-all --force` 都只處理 `frozen.state` 記錄的 pid，且有 `starttime` 驗證；L7 對系統已凍結的 pid 直接放行。**殘餘風險**：若系統在我們凍結後「接管」（adopted），離線 `unfreeze-all --force` 會把該 pid 解開（守護進程在線時由 D12 處理）。 |
| 9 | 是否有持有 wakelock 的 App 被凍結的風險 | **部分** | L5 有 `wakelock_held`（`dumpsys power`），但解析失敗時該子項不可用；整體 L5 僅 4 個來源（無 VPN／無障礙／懸浮窗／下載）。 |
| 10 | 凍結失敗回滾並退避、無無限重試 | **通過** | 回滾有 5 個專門測試；退避 5/15/45/135/300s、達 5 次進 `blocked_this_boot`。 |
| 11 | 輪詢迴圈內是否 spawn／重複 open-close／全 `/proc` 掃描 | **部分** | 50ms 輪詢只讀小檔案＋ioctl；`dumpsys` 在主迴圈但限速 2s／每輪 2 個子命令；`/proc` 全掃只在 cgroup 不可用時（後備）。每 tick 重新 open `/proc` 檔案是刻意取捨（避免 fd 洩漏），非「重複 open 同一常駐 fd」。 |
| 12 | 統計/文案不把凍結說成釋放記憶體 | **通過** | `status.stats.estimation_note` 固定寫「估計值…凍結不會釋放記憶體」；UI 用「被凍結中的常駐記憶體」語意。 |
| 13 | WebUI：無 `innerHTML` 注入、無外部資源、隱藏停輪詢、清單虛擬化/分頁、有模擬模式 | **部分 → 已修** | 無 `innerHTML`（全 `textContent`）；無外部 CDN（`update.js` 是使用者手動觸發的 GitHub API）；`document.hidden` 停止輪詢；**本輪補上 50 筆分頁＋「載入更多」**；模擬模式在 `core.js`。 |
| 14 | 前後端欄位／單位／錯誤碼與 CONTRACT 一致 | **部分 → 已修** | 本輪修正：`status.daemon.status` 會回 `safe_mode`；`list_protected.counts` 改用 `vendor`/`dynamic`；`unfreeze_all` 補 `requested_pids`/`succeeded_pids`/`skipped`/`elapsed_ms`；`unfreeze`/`unfreeze_all` 補統計與事件；`last_fingerprint` 改存真正的指紋。 |
| 15 | `build.sh`/CI 能產出可刷入 zip（結構、權限、SELinux context） | **部分** | 已實測產出 587 KB zip、19 個項目、權限正確（`bin` 0755、`webroot` 0644）。**SELinux context 不由 zip 攜帶**（KernelSU 掛載時處理），故標「部分」。CI 尚未在 GitHub 上實跑。 |

## 本輪修正清單（已提交）

1. `src/main.rs`：IPC 執行緒啟動前先掃描＋tick 一次（避免 `list_apps` 在第一次 tick 前回空）。
2. `src/daemon.rs`：`last_fingerprint` 原本存 `package.len()`（無意義）→ 改存 `frozen.state` 中的真實指紋。
3. `src/daemon.rs`：`unfreeze_all`／`apply_wake` 補 `stats.record_unfreeze`／`record_wake`，並移除 `tick` 內的重複計數。
4. `src/handler.rs`：`unfreeze` 補統計與事件；`unfreeze_all` 回應補 `requested_pids`/`succeeded_pids`/`skipped`/`elapsed_ms`；`status` 回 `safe_mode`；`list_protected.counts` 對齊契約。
5. `webroot/js/views/process.js`：清單 50 筆分頁＋「載入更多」。
6. `src/freezer/binder.rs`（Phase D 發現）：`ioctl` request 型別改 `as _`，修正 musl 交叉編譯失敗。

## 仍未關閉（需實機或後續批次）

| 項目 | 影響 | 為什麼不在本輪修 |
| --- | --- | --- |
| L5 只有 4 個來源 | VPN／無障礙／懸浮窗／下載中的 App 可能被凍結 | 需要各 ROM 的 `dumpsys` 實際輸出才能寫解析器（§17 A11） |
| `probe --deep` 只驗 binder | cgroup round-trip 未在子進程驗證 | 需要真實 cgroup 佈局（A1/A2） |
| 認證/統計的 `daemon.status` 缺 `starting` | UI 幾乎看不到 | 啟動階段短於 1s，無實益 |
| CI 未實跑 | 可能 YAML/權限問題 | 容器無 Actions 環境；請 push 後看第一次 run |
| `#![allow(dead_code)]` 仍在 `main.rs` | 有些輔助函式未被使用 | Phase E 後續清理，不影響行為 |
