# CONTRACT.md —— iTombstone Pro (Rust Edition) v2 設計與介面契約

| 項目 | 內容 |
| --- | --- |
| 文件版本 | 2.0（Phase A 交付物） |
| schema_version | 2（所有 JSON 的唯讀欄位，永不省略） |
| 專案 | `https://github.com/hx358273-a11y/--ios-Pseudo-iOS-Tombstone-Mechanism`｜作者署名：**zako~**（不得在程式或字典中出現帳號名稱，作者資料只放 `about.json`） |
| 對應規格 | `docs/SPEC_v3.txt`（sha256 `b609eee6…0dc01e36`，使用者原文，未修改）；v2 原文保留在 `docs/SPEC_v2.txt` |
| v3 變更 | ①`list-apps` 增加 `processes[]`／`process_count`；②新增 `list-processes`；③WebUI 由四頁改為**三頁**（進程／白名單／設定），系統保護牆併入設定頁；④新增 `webroot/about.json`（作者資訊，禁止虛構）；⑤進程頁需要逐進程資料與「模擬：將被凍結」標籤 |
| 適用環境 | Android 12 ~ 16（API 31+），KernelSU / KernelSU-Next / SukiSU Ultra / APatch，KsuWebUI |
| 本階段範圍 | 僅設計與介面契約。**零實作碼**。Phase B 起依本文件實作。 |
| 一致性鐵律 | 時間戳＝毫秒整數（u64，epoch ms）；記憶體＝KB 整數（u64）；百分比＝0~100 float；識別字／JSON 欄位／CLI 參數＝英文 snake_case；解說＝繁體中文 |

本文件是前後端唯一真相（single source of truth）。Phase B/C/D 的任何欄位、單位、錯誤碼與行為，若與本文件衝突，一律以本文件為準；若要變更，先在下一輪回覆中要求「改契約」，並由我在 Phase E 統一回寫。

---

## 0. 如何使用本文件

1. 第 1 章是判讀鐵律與不可違反的不變式（invariants）。任何實作若違反其中一條，即為缺陷，不需討論效能。
2. 第 2 章列出「規格原文有矛盾／不明確／與 AOSP 事實不符」之處，以及我的決策與理由。這是規格書 0.2-3 要求我先攤開的東西。
3. 第 3～14 章是 Phase B/C/D 的直接輸入。
4. 第 17 章是「我無法驗證的假設清單」，請於實機測試後回報，我會據此修訂契約。
5. Phase A 到此為止，**請回覆「繼續」我才輸出 Phase B 的第一批 Rust 檔案**。

---

## 1. 不可違反的不變式（Invariants）

> 以下 I1～I12 會被 Phase E 逐條對照。任何一條被違反，該版本不得發布。

| ID | 不變式 | 對應規格 |
| --- | --- | --- |
| I1 | 凍結一律「先 Binder freeze，後 cgroup freeze」，缺一即放棄；**不存在只做 cgroup freeze 的路徑** | 4.1、八-3 |
| I2 | 任何資料取得失敗、解析失敗、狀態不明 → 視為「命中過濾器」→ 不凍結（fail-closed） | 三、八-1 |
| I3 | 只解凍記錄在 `state/frozen.state`（且 boot_id、pid、starttime 三者相符）的進程；系統／OEM 已凍結者一律不碰 | 4.5、L7、八-2 |
| I4 | 解凍能力不依賴 daemon 存活：guardian、啟動自檢、`unfreeze-all --force`、uninstall.sh 四條獨立路徑 | 五、八-4 |
| I5 | 首次安裝預設 `mode = monitor_only`，且 monitor_only 下**任何** freeze 系統呼叫都不得發生 | 二-1、八-5 |
| I6 | 凍結前與進入候選時各評估一次七層過濾器；兩次都必須通過 | 三 |
| I7 | 「App 全部進程」的 oom_score_adj 都 ≥ 900 才可凍結；任一進程 < 900 即整個 App 放行 | L4 |
| I8 | 所有重試有上限與退避；不存在無上限迴圈 | 八-6 |
| I9 | 輪詢迴圈（tick / 50ms poller）內不得 spawn 子進程、不得重複 open/close、不得全 `/proc` 掃描 | 二-4、九-5 |
| I10 | 統計與 UI 文案：「凍結」≠「釋放記憶體」；記憶體欄位語意為「被凍結中的常駐記憶體量」 | 6.2、十 |
| I11 | 前端不得以 `innerHTML` 注入後端字串；不得引用任何外部資源 | 7.3、七 |
| I12 | 任何時刻 `frozen.state` 與實際 cgroup 狀態不一致時，以「可還原」為第一優先：先解凍、後修狀態 | 五 |

衍生規則（實作層面的強制約束）：

- R1：daemon 內每個子系統的 tick 入口都包 `catch_unwind`；panic 只降級該子系統並記錄，不得讓主迴圈死亡。
- R2：非測試碼禁止 `unwrap()` / `expect()` / 可能 panic 的索引；`NotFound`（ENOENT / ESRCH）不是錯誤。
- R3：`frozen.state` 每次變更即 `write(tmp) + fsync + rename + fsync(dir)` 原子替換；寫入失敗時**立即解凍本次凍結**（因為無法持久化就無法保證可還原）。
- R4：任何寫入 cgroup 的動作都要先確認目標 pid 的 `starttime` 與記錄一致（防 PID 重用誤殺）。
- R5：daemon 不得修改 `protected_core.json`，也不得在執行期寫入 `config/` 以外的系統設定；`framework_assist` 模式下寫 `settings`／`device_config` 必須先備份原值。

---

## 2. 決策紀錄（規格矛盾／不明確處的裁決）

| ID | 規格原文 | 問題 | 決策 | 理由 |
| --- | --- | --- | --- | --- |
| D1 | 4.1「解凍：先 cgroup thaw、再 binder unfreeze」 | 與 AOSP 實作相反。`CachedAppOptimizer.unfreezeAppInternalLSP()` 是先 `BINDER_GET_FROZEN_INFO` 取統計 → `freezeBinder(pid,false)` → `Process.setProcessFrozen(pid,uid,false)`（cgroup thaw 在後）。 | **採用 AOSP 順序**：查 frozen info → binder unfreeze → cgroup thaw。保留 `settings.freezer.unfreeze_order`（預設 `binder_first`，可切 `cgroup_first`）供實機 A/B。 | 與系統行為一致才能避免與 framework 凍結器衝突；規格要求「參考 AOSP 並說明依據」，此即依據。 |
| D2 | 三「評估順序由低成本到高成本」＋ L5 需 `dumpsys` | L5 是唯一會 spawn 子進程的層，若照 L1→L7 順序每 tick 執行，必然違反 I9。 | 執行順序改為 **L1→L2→L3→L4→L6→L5→L7**（層編號保留，僅執行次序不同），且 L5 由獨立 collector 執行緒非同步取樣（TTL 2s、全域限速 ≥2s、快照超過 6s 視為不可用→fail-closed）。 | L5 只在「寬限期已滿足、即將凍結」時才需要；把它排在 L6 之後可讓絕大多數 tick 完全不碰 `dumpsys`。 |
| D3 | 6.2 的 state 列舉沒有「模擬模式下即將凍結」 | monitor_only 需要顯示「若啟用會凍結 N 個 App」，但沒有對應狀態。 | 新增 state `would_freeze`（僅 monitor_only 使用），語意為「真實模式下此 App 此刻會被凍結」。 | UI 不能對使用者謊稱已凍結（I5/I10）。 |
| D4 | 三「任何一層無法取得資料時視為命中」＋ 讀 `whitelist.json` | 使用者改壞 `whitelist.json` 時，若嚴格 fail-closed 會讓整個模組停擺；若忽略錯誤則可能凍結白名單 App。 | 兩段式：記憶體保留 last-known-good；有 LKG 則繼續用並回報 `issues[]`；**無 LKG（首次開機即壞檔）→ 強制 `monitor_only` + `safe_mode_reason=E_CONFIG_INVALID`**。 | 同時滿足「不誤凍」與「不因使用者手滑而完全失去保護」。 |
| D5 | L4「必須全部進程都滿足」＋ 4.1「凍結過程中出現新進程則回滾重試」 | 需要明確的「進程集合指紋」定義。 | 以 `(pid, starttime_ticks)` 排序集合的 FNV-1a 64 位元雜湊作為指紋；凍結前後各取一次，不同即回滾。 | 只看 pid 不足以識別重用。 |
| D6 | 五-7「監督執行緒 10 秒沒 heartbeat → 全數解凍」 | 未說明之後要做什麼，容易變成無限重啟迴圈。 | 看門狗→`unfreeze_all(force)`→`mode=paused`→寫 `state/safe_mode`→**不退出**，等使用者從 UI／CLI 恢復。 | 退出會讓 service.sh 反覆拉起→反覆凍結→反覆失敗，比停住更危險。 |
| D7 | 五-2「daemon 啟動時 fork guardian」 | 未說明與「啟動自檢解凍」的先後。 | 順序：載入 `frozen.state` → **啟動自檢解凍殘留** → probe → 建 socket／取得鎖 → **spawn guardian** → 進入主迴圈。guardian 之前不得有任何凍結。 | 避免 guardian 在自檢完成前就依不完整狀態動作。 |
| D8 | 4.1「對各進程（或 UID 層級）寫入 cgroup.freeze」 | UID 層級寫入會波及同 UID 的其他 App（共享 UID 情境）。 | **一律逐 pid 寫入** `uid_<uid>/pid_<pid>/cgroup.freeze`；絕不寫 `uid_<uid>/cgroup.freeze`（只在 probe 時唯讀觀察）。 | 共享 UID 下 UID 層級凍結＝凍結無關 App，違反 L1 精神。 |
| D9 | L1「共享 UID 整個 UID 視為受保護」＋ 凍結單位是 App | 共享 UID 下多個第三方 App，只要一個被凍結就會影響另一個。 | 凍結單位仍是「套件」，但若該 uid 下 >1 個套件，則要求**該 uid 全部套件都通過過濾且全部進程 adj≥900**，才以 uid 為單位一起凍結；否則全部放行。 | 與 D8 互補：寫入單位是 pid，決策單位是 uid。<br>**實作現況（第 4 批）**：L1 對 `is_shared_uid(uid)` 一律回 `Hit(shared_uid)`（保守版：共享 UID 完全不凍結）。「全 uid 通過才整體凍結」需要 daemon 持有全部 App 快照，留待第 6 批（`daemon.rs`）實作，且必須有專門測試才能開啟。 |
| D10 | 4.3 SIGSTOP 相容模式 | 「僅在完全沒有 binder 互動風險時使用」缺乏可判定的定義。 | SIGSTOP 預設關閉且**永不自動啟用**；啟用需 `settings.sigstop.enabled=true` 且 `ack_risk=true`（UI 二次確認寫入）。啟用後僅對「該 uid 無 binder fd（`/proc/<pid>/fd` 無 anon:…binder…）且無任何 service 元件」者使用，且退避上限減半。 | 把「風險」變成可檢查的條件，否則等於沒有限制。 |
| D11 | 五-1 持久化狀態 | 未處理跨開機 PID 重用與同開機 PID 重用。 | `frozen.state` 記 `boot_id`（`/proc/sys/kernel/random/boot_id`）；boot_id 不符視為過期（開機時進程已不存在，只需清狀態不解凍）。每個 pid 另存 `starttime_ticks`（`/proc/<pid>/stat` 第 22 欄）。 | 這是「只解凍自己凍結的」能安全成立的前提。 |
| D12 | 2-3「與系統共存」＋ L7 | 若系統在我們凍結後又「接手」該進程，會出現雙重主人。 | L7 判定：`cgroup.events` 的 `frozen 1` 且**不在我方 effective set** → 立即從我方 `frozen.state` 移除該 pid 並記 `adopted_by_system` 事件，之後不再管理。 | 避免我們解凍時破壞系統的凍結狀態。 |
| D13 | 6.1「CLI 是薄客戶端」 | 未定義 IPC 認證。 | Unix socket `SO_PEERCRED`，僅接受 `uid == 0`；`settings.ipc.allow_shell_uid=true` 時額外接受 `uid == 2000` 且**只允許唯讀指令**。 | KsuWebUI 的 `ksu.exec` 以 root 執行，CLI 亦同；不需要放寬。 |
| D14 | 4.4 框架輔助模式 | 未說明與獨立引擎的互斥與還原。 | `framework_assist` 為互斥模式：本模組**不凍結任何進程**，只做白名單／監控＋寫入系統開關（先備份原值到 `state/framework_backup.json`，還原時逐項寫回）。切換引擎前必須先 `unfreeze-all`。 | 兩種主人同時凍結同一進程＝必然事故。 |
| D15 | 7.4 設定頁「運作模式切換」 | `paused` 語意不明（是否保留已凍結進程）。 | `paused` = 停止新凍結 **且** 解凍所有我方凍結進程（回到原生行為）。需要「保留凍結但停止變更」的場合請用 `monitor_only`＋不切模式。 | 無人管理的凍結狀態是最危險的狀態；`paused` 必須是安全落點。 |
| D16 | 一 目錄樹（`src/` 檔案清單） | 缺少錯誤型別、設定、狀態持久化、probe 的落點。 | 新增 `src/error.rs`、`src/config.rs`、`src/state.rs`、`src/model.rs`、`src/probe.rs`、`src/stats.rs`（見第 3 章，已標註 `[新增]`）。 | 規格書的檔案清單是「至少」，不是「只能」。 |
| D17 | 6.2 `set-config <key> <value>` | 未定義 key 清單。 | 定義 18 個扁平 key（見 6.4 表），逐一校驗型別與範圍；未知 key 回 `E_CONFIG_UNKNOWN_KEY`。 | 前端與 CLI 需要同一份 key 表。 |
| D18 | 三 L1「動態加入 IME／桌面／role」 | 這些資訊每次查詢都要 spawn `cmd`／`settings`。 | 啟動時查一次；之後以 300s TTL 或 `packages.list` mtime 變動為觸發重查；查詢失敗沿用舊值並回報 `issues[]`；**完全沒有舊值時，IME／桌面相關 UID 一律保護（fail-closed）**。 | 兼顧 I9 與 I2。 |
| D19 | 0.4「記憶體一律 KB 整數」 vs `/proc/<pid>/statm` 給的是頁數 | 需明確換算。 | 統一以 `/proc/<pid>/status` 的 `VmRSS:`（本身即 kB）為準；頁數來源需乘 `page_size_kb` 後四捨五入。 | 避免兩處單位不一致。 |
| D20 | 十「是否只解凍自己凍結的進程」 | 我方記錄與實際狀態衝突（例如被別人先解凍）。 | 解凍前若 `cgroup.events` 顯示 `frozen 0` 且 binder info 回 `EINVAL`，視為「已非凍結」→ 只清狀態、記 `state_mismatch` 事件，不重試。 | 減少無意義重試與日誌噪音。 |
| D21 | 4.1「任一進程 binder freeze 失敗則整個 App 放棄本次凍結」 | `BINDER_FREEZE` 回 `EINVAL` 有兩種完全不同的原因：pid 不存在，或該進程根本沒有 binder_proc。後者其實是「不可能有 binder 交易」→ 不該視為失敗。 | 先驗證 `/proc/<pid>` 是否活著：已消失→該 pid 略過；活著且 `/proc/<pid>/fd` 無 binder→視為成功（記 `binder_absent`）；活著且有 binder fd 卻回 `EINVAL`→異常，回滾並退避。 | 失敗保守的語意是「寧可不凍結」，不是「寧可放棄整個 App、讓它一直被重試」。 |
| D22 | 4.6「以 ioctl 回傳 ENOTTY/EINVAL 判斷是否支援」 | `BINDER_GET_FROZEN_INFO` 的 `EINVAL` 主要代表「該 pid 沒有 binder_proc」，與「引擎不支援」無關。 | 引擎支援度**只用 probe 自檢**判定；執行期 `EINVAL` 一律解讀為「該 pid 無 binder proc」（`binder_absent`），不得據此停用引擎。 | 否則每個純 native 進程都會讓引擎被誤判為不可用。 |
| D23 | 4.1 ioctl 常數 | 個別 OEM 內核可能保留舊的 `_IOW('b',14,__u32)`（size=4）變體。 | probe 依序嘗試 `0x400c620e`→`0x4004620e`（FREEZE）、`0xc00c620f`→`0xc004620f`（GET_INFO），以自檢 round-trip 成功為準，並把實際採用的常數寫入 `probe.binder.freeze_ioctl`。 | 以實測取代假設；兩個都失敗才算「不支援」。 |
| D24 | 4.1「cgroup v2 常見路徑為 `/sys/fs/cgroup/...`」 | 掛載點可能被 OEM 改動。 | 一律從 `/proc/self/mountinfo` 取 `fstype=cgroup2` 的掛載點，不硬編碼；找不到才退回 `/sys/fs/cgroup`。 | 讓 probe 結果可自我解釋，而不是「剛好這台可用」。 |
| D25 | L5「單次決策不得超過一次 `dumpsys` 子進程」 | L5 有 6 個以上的資料來源，一次決策不可能只 spawn 一次。 | 解讀為「決策路徑上 0 次」：全部由 collector 執行緒以 `ttl_ms=2000`／全域 `min_interval_ms=2000` 取樣，決策只讀快照；每輪取樣最多 2 個子命令，其餘依序補齊。 | 子進程成本是主要 CPU 來源，必須移出決策路徑才能達到 < 0.5% 目標。 |
| D26 | 三「任何一層無法取得資料時視為命中」 vs 可用性 | 若某個 L5 子項在某 ROM 永遠解析失敗，全層 fail-closed 會讓模組永遠不能凍結。 | 兩級處理：(a) 快照「過期」→ 該子項視為命中（嚴格 fail-closed）；(b) 該子項連續 10 次取樣失敗 → 產生 `l5_unavailable` 橫幅，使用者可在設定關閉該子項（預設仍開）。 | 保留規格精神（預設不冒險），同時不讓單一 ROM 差異使模組徹底失效。 |
| D27 | 五-2「guardian 透過管道與父進程相連」 | 未規定 guardian 是否持有凍結清單。 | guardian **只讀 `state/frozen.state`**，不信任父進程傳來的任何資料；管道只用於 EOF 偵測（父端不寫位元組）。 | 唯一真相只有一個檔案，避免兩份狀態不同步。 |
| D28 | 7.3「寫入類操作有處理中／成功／失敗回饋」 | 未規定前端是否可直接讀寫 `state/`。 | 前端**一律經 CLI**（`ksu.exec`），不得直接讀寫 `state/`、`config/`；`frozen.state` 是內部格式，不保證跨版本穩定。 | 避免前端與 daemon 同時寫檔造成競態（6.1「單一寫入者」）。 |
| D29 | 4.1 可測試性（`Clock` trait）＋ 3 章 `util/{fs,json,time}.rs` | `time.rs` 只會有 `now_ms`／`mono_ms`／`Clock` 三個東西，獨立成檔沒有價值。 | 合併進 `src/util/mod.rs`；`util/json.rs` 保留給設定檔載入/落盤輔助。 | 檔案數少一個、匯入路徑更短，且不影響契約其他章節。 |
| D30 | 10.6「套件名 `^[A-Za-z0-9_.]+$`」 | 這個正則允許 `..`、`.foo`、`foo.`、`1com.x` 等非法名稱，會讓後續 `pm`／日誌／設定檔出現怪東西。 | 改用**更嚴格**的 Android 套件名規則（≥2 段、首段首字為字母、其餘 `[A-Za-z0-9_]`、長度 ≤255），見 `util::valid_package`；契約其他地方的「包名正則」一律以此函式為準（前端同步同一規則）。 | 舊作 RootGuard 已在實機驗證此規則；合法 App 不受影響，非法輸入在邊界就被擋掉。 |
| D31 | 11 章錯誤碼表 | 工具層需要「一般 I/O 失敗」與「檔案過大」兩個碼，原表沒有，會被迫濫用 `E_INTERNAL`（退出碼 1，語意錯誤）。 | 新增 `E_IO`、`E_FILE_TOO_LARGE`（皆退出碼 5），並在 11 章表格補上。另註明錯誤碼字串可含數字（`E_L5_UNAVAILABLE`）。 | `E_INTERNAL` 保留給「不該發生的 panic／邏輯矛盾」，讓日誌一眼看得出嚴重程度。 |
| D32 | 8.3 tick 第 2 步「refresh_configs_if_changed」 | 每秒對 5~6 個檔案 `stat` 一次，在低階機上仍是可觀的喚醒源，且 Android 以 rename 更新檔案時對「檔案」的 inotify watch 會失效。 | 主迴圈改為 `poll(inotify_fd, timeout)`：**監視父目錄**（`/data/system`、模組 `config/`、`state/`、`/data/adb/ksu`、`/data/adb/ap`），只比對檔名；inotify 不可用時降級為每秒 `stat` 指紋。 | 舊作已踩過「watch 掛在檔案上、rename 後失效」的坑；父目錄 watch + `IN_MOVED_TO` 才可靠。 |
| D34 | v3 §6.2 新增 `list-processes` | 進程頁的「扁平進程視圖」需要一次拿到所有第三方進程，若用 `list-apps` 逐 App 攤平會讓前端做聚合、且多使用者時容易重複。 | 後端新增 `list_processes`，回傳扁平 `entries[]`（`package`／`uid`／`pid`／`process_name`／`oom_score_adj`／`rss_kb`／`frozen`）＋`--filter all\|frozen`。 | 聚合邏輯只有一份；前端兩個檢視（分組／扁平）共用同一來源，欄位不可能不一致。 |
| D35 | v3 §7.4「作者資訊卡」 | 若把作者資料寫進 `app.js`／字典檔，就等於在程式裡「虛構作者資訊」。 | 一律從 `webroot/about.json` 讀取（`author_name`／`contact`／`project_url`／`description`／`credits[]`），缺欄位或空字串顯示「未設定」；**程式與字典檔都不得出現作者姓名**。 | 使用者明令「禁止虛構」，把資料與程式分離是最直接的保證。 |
| D36 | v3 §6.2 `process_name`（例如 `:push`、`:remote`） | 舊的 `ProcInfo.name` 是 `/proc/<pid>/status` 的 `Name:`，被內核截斷成 15 字元，拿不到 `com.example.app:remote` 這種全名。 | 改為 `process_name`：優先取 `/proc/<pid>/cmdline` 第一個參數（Android 會放完整進程名），取不到才退回 `Name:`；`EXEMPT_NAMES` 比對同時支援完整名與 15 字元截斷前綴。 | UI 要顯示 `:push`／`:remote`，截斷後的名稱會讓所有輔助進程看起來一樣。 |
| D37 | v3 §7.4 白名單頁三個區塊 | 只靠 `list-apps` 拿不到三種資料：Root 繼承清單、已加入但**未安裝**的白名單、`extra_protect` 的 uid。 | 新增 `list_whitelist` 指令（見 10.5.12），回傳 `custom[]`／`root_inherit[]`／`extra_protect`／`counts`，每筆帶 `installed`。 | 前端不應該自己拼湊三個來源（白名單檔、root 授權、套件索引），否則「未安裝」判斷會各寫一份。 |
| D38 | §8.3「進程列舉優先使用 cgroup 目錄」 | 部分核心／OEM 沒有 `uid_*/pid_*` 階層，或 `/sys/fs/cgroup` 被改掛；此時完全掃不到進程，模組會靜默失效（最危險的失敗）。 | 掃描器（`scan.rs`）先讀 `<cgroup_root>/uid_<uid>/`；任一 uid 目錄讀取失敗 → 標記 `cgroup_ok=false` 並改用 `/proc` 全掃（只保留 uid 在清單內的進程）。同時有硬上限：每 uid 64 個、總計 4096 個進程。 | 「掃不到」不能被誤認為「沒有 App 需要凍結」；後備路徑讓模組在異常環境仍可運作，上限則避免失控。 |
| D39 | L7「偵測到衝突風險顯示警示與建議」 | 若把「framework freezer 已啟用／偵測到 OEM 凍結機制」當成阻塞條件，所有啟用系統凍結器的機器都不能用本模組。 | 只有「候選進程已被系統凍結」會阻擋（`already_frozen_by_system`）；framework／OEM 旗標只產生 `issues[]` 警示（`conflict_hint()`），不影響判定。 | 規格要的是「共存＋提示」，不是「有系統凍結器就停用」。 |
| D40 | §9.2 步驟 8「`frozen.state` 落盤」 | 若引擎直接依賴 `StateStore`，回滾路徑就無法用假檔案測試（而回滾才是最容易出錯的地方）。 | 引擎只接受 `persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>` 回呼；回呼失敗 → 引擎先回滾再回錯。`persist` 的實作（`StateStore::save`）在 daemon。 | 讓「凍結成功但落盤失敗」這條最危險的路徑可以被單元測試（`persist_failure_rolls_back`）。 |
| D41 | §4.1 固定四條執行緒（main／poller／ipc／l5） | 兩條執行緒同時持有 binder fd 與 `Daemon` 會需要跨執行緒鎖，且 `FreezeOps` 會變成 `Send` 邊界上的难题（實測 `Box<dyn FreezeOps>` 不是 `Send`，逼得整個 `Daemon` 也不能跨執行緒）。 | **主迴圈與 poller 合併**：單一迴圈每 20ms 醒一次，分別處理「喚醒輪詢（50ms）」與「主 tick（1s）」。IPC 仍是一條獨立執行緒，用 `Arc<Mutex<Daemon>>` 序列化。 | 同一時間只有一個持有者，沒有資料競爭；`FreezeOps` 只需 `Send`（不是 `Sync`）。代價是 IPC 等鎖的時間 ≤ 單次 tick。 |
| D42 | §4.11 把 `handle()` 放在 `daemon.rs` | `daemon.rs` 已 1400 行，再加 15 個指令的 JSON 組裝會變成 2500 行，難以審查。 | 新增 `src/handler.rs`：`impl Daemon { pub fn handle() }` 與 `DaemonHandler`。對外 API 不變（仍是 `Daemon::handle`）。 | 檔案大小可控，且分派層與 FSM 可以各自測試。 |
| D56 | §9.1 cgroup2 固定掛在 `/sys/fs/cgroup` | Redmi 10C（Android 11／kernel 4.19）：probe 說 `cgroup_v2_binder`，但 `main` 的能力檢查卻回「`/sys/fs/cgroup` 底下找不到任何 cgroup.freeze」→ 引擎 none。probe 用 mountinfo 的實際 cgroup2 掛載點，`CgroupV2::android()` 卻硬寫 `/sys/fs/cgroup`。 | `CgroupV2::android()` 先用 `/proc/self/mountinfo` 的 cgroup2 掛載點（`android_roots()`），找不到再退回 `/sys/fs/cgroup`、`/sys/fs/cgroup/apps`、`/sys/fs/cgroup/system`；新增 `pick_base()` 可測。 | 與 probe 使用同一份掛載資訊，不再出現「probe 說有、main 說沒有」。 |
| D57 | §9.7.4 FolkPatch 管理器偵測（APatch 風格） | Redmi 10C 用 FolkPatch，管理器是 `me.yuki.folk`；`apd` 內建說明：「manager identity at `/data/adb/ap/sui/manager.json`、default `me.yuki.folk`、honours `/data/adb/ap/manager_package`」。我們只讀 `manager_package`（且要求已安裝）＋二進位裡的 `me.bmax.apatch.ui.MainActivity`，因此管理器沒被列入保護。 | 新增：① 讀 `/data/adb/ap/sui/manager.json`（JSON 的 package/manager 欄位或已安裝包名 token）；② FolkPatch 預設管理器 `me.yuki.folk`／`me.bmax.apatch` fallback（限已安裝）；③ `manager_package` 檔案不再要求 installed 對照表（root 可讀的權威來源）。 | 管理器在 L1／L2 以 `is_manager(package)` 受保護；即使開機時套件索引不完整也不會漏。 |
| D58 | §14.6 更新檢查（前端 `update.js`） | 使用者要求 KernelSU 管理器能直接更新：`module.prop` 加 `updateJson`，CI 每次 Release 產生 `update.json`。 | `module.prop` 加 `updateJson=https://github.com/.../releases/latest/download/update.json`；CI 在 `v*` tag 產生 `{"version","versionCode","zipUrl","changelog"}` 並與 zip 一起上傳 Release（也放進 artifact）。 | 管理器可直接從 repo 更新；`zipUrl` 指向同一 tag 的 zip。 |
| D54 | §9.1 看門狗 10s 無心跳即觸發 | 實機 v2.0.5：開機後 watchdog 在 22 秒內誤判（`主迴圈 10381ms 沒有心跳`），主因是單執行緒主迴圈在開機尖峰同步跑 2 個 `dumpsys`（最多 6s）＋套件索引重建＋掃描；且 watchdog 寫下的 `safe_mode` 標記永久保留，使用者被鎖在僅監控。 | ① 心跳在每個阻塞階段前後更新（L5 取樣／套件重建／掃描）；② 門檻 10s → **20s**；③ 首次 L5 取樣延後 5 秒；④ 啟動時讀到 `watchdog` 標記只讓**本次開機**進安全模式，標記立即消費掉。 | 不再因一次慢開機永久卡安全模式；真正卡死仍會被偵測。 |
| D55 | §10.5 沒有「清除安全模式」 | 使用者被 watchdog 安全模式鎖住、無法切積極模式；且前端把 CLI 的非零 exit code 顯示成 `errno 5`，看不到真正原因（安全模式拒絕）。 | 新增 `reset_safe_mode` 指令（CLI `reset-safe-mode`，一併清除 `state/safe_mode` 與 `boot_guard`）；安全模式橫幅加「清除安全模式」按鈕；`core.execCmd` 在 exit code 非零時**仍解析 stdout 的錯誤 envelope**，顯示真正的 `error.message`。`list_candidates` 也補進 IPC 唯讀清單。 | 使用者可自行解除安全模式；錯誤訊息不再是 `errno N`。 |
| D52 | §3 可寫資料放在模組目錄 `config/`／`state/` | 實機回報白名單「下次開機就失效、完全沒儲存」；日誌顯示每次啟動都正常、無錯誤 → 檔案根本不在（KernelSU／Magisk 重新安裝會整包替換 `/data/adb/modules/<id>/`，舊作也踩過）。 | **可寫資料移到 `/data/adb/itombstone_pro/`**（`config/whitelist.json`、`config/settings.json`、`state/`、`run/`、`logs/`），模組目錄只留唯讀資產（`protected_core.json`、`webroot/`、`bin/`）。`DaemonPaths::layout(module, data)` 明確分離；啟動時自動遷移舊位置設定（不覆蓋新檔）。`customize.sh`／`service.sh`／`post-fs-data.sh`／`uninstall.sh` 同步改用 DATA 目錄。寫入白名單後**讀回驗證**並寫入日誌。 | 模組更新／重刷不再吃使用者資料；`uninstall.sh` 保留 `DATA/config` 供重裝沿用。 |
| D53 | 日誌 `PkgCacheStale`：開機時 `cmd package list` 失敗 | 開機 20s 時 package service 尚未就緒，索引不完整（全部視為系統）→ 白名單候選為空、L1 全保護（fail-closed）。 | 主迴圈在索引 `is_complete()==false` 時每 **3 秒**重建，完整後改 5 分鐘。 | 開機後很快就有正確的第三方 App 清單。 |
| D50 | §10.5 新增「匯出日誌」 | 使用者要求把日誌匯出到任意目錄；WebView 無法直接寫檔，且 SAF 目錄選擇器在 KsuWebUI 不可靠。 | 新增 daemon 指令 `export_logs {dir}`：把事件、凍結清單、統計、設定與 `itombstoned.log` 尾端（128KB）寫成 `itombstone-logs-<ts>.txt`。路徑必須絕對、不含 `..`，且只允許 `/sdcard`、`/storage/emulated`、`/data/media/0`、`/data/local/tmp` 或模組目錄。錯誤碼新增 `E_EXPORT_FAILED`／`E_EXPORT_DIR_INVALID`。CLI：`export-logs <dir>`。 | 不需要 SAF 就能匯出到常見位置；越界路徑直接拒絕，避免 root 誤寫系統目錄。 |
| D51 | §14.2 底部導覽「點擊切換」 | 使用者要求膠囊可拖曳（參考 RootGuard 的手感）。 | `#pill` 改以像素定位；`pointerdown/move/up` 拖曳、放手吸附到最近頁並切換；拖曳後吞掉補發的 `click`，避免多切一次。`goPage` 仍可用（點擊／拖曳共用同一條路徑）。 | 拖曳與點擊行為一致，不依賴 CSS transition 的百分比計算。 |
| D48 | §10.5.12 白名單候選只來自 `list_apps` | 實機：白名單頁候選取自掃描快照，沒在跑的 App（LINE）搜不到，只能手動輸入。 | 新增 `list_candidates`（§10.5.13）：來源改為 `PkgIndex.third_party()`（已安裝第三方 App，不要求執行），支援 `query` 前綴搜尋；CLI 為 `list-candidates [query]`。 | 未啟動的 App 也能搜到並一鍵加入白名單。**顯示名稱**仍以包名為主：shell 沒有 PackageManager 的 label API（§17 A11）。 |
| D49 | §14「分頁切換與提示」 | 實機：`window.confirm` 在 KsuWebUI 的 WebView 沒有實作，靜默回 `false` → 解除 root 繼承的開關看起來「按了沒反應」；警示橫幅 `position:fixed` 捲動時遮住標題。 | ① 自訂頁內確認框 `IT.core.confirm()`（`#confirm`），取代所有 `window.confirm`；② 橫幅移入 `.viewport` 的正常流（flex 欄：橫幅 → 分頁軌道），不再 fixed；③ 開關成功後 `refresh()` 以伺服器狀態重繪。 | 開關可用、二次確認一定出現、捲動不再遮擋。 |
| D46 | §6.3 cgroup 路徑固定為 `<root>/uid_*/pid_*` | 實機（Android 16 / HyperOS）的 `/sys/fs/cgroup` 只有 `apps`、`system`，per-uid cgroup 實際在 `/sys/fs/cgroup/apps/uid_*/pid_*`，probe 因此判「找不到可寫的 cgroup.freeze」→ 引擎 none。 | 新增 `cgroup_v2::discover_base()`：依序檢查 `<root>`、`<root>/apps`、`<root>/system`，找到含 `uid_*/pid_*/cgroup.freeze` 的目錄即為 base；`CgroupV2::android()`、`probe::collect`、`main` 的能力檢查全部改用同一個探索結果。probe 另外真正探測 `BINDER_FREEZE`（EINVAL/EAGAIN 視為支援），不再用「引擎建議」反推。 | 同一份二進位可同時支援舊式 `uid_*` 佈局與 Android 14+ 的 `apps/uid_*` 佈局。 |
| D47 | §14.3「分頁用 hidden 切換」 | `.track` 是 `display:flex`；任一頁 `display:none` 會讓剩餘頁面塌陷成 1/3 寬，而 transform 仍偏移 33% → 切到白名單／設定就是空白（實機截圖）。 | 分頁改用 `aria-hidden` + `pointer-events`，**不用 `hidden`**；頁面 padding-top 由 JS 依橫幅實際高度寫入 `--banner-h`。 | 三頁都能正常顯示，且橫幅不會蓋住標題。 |
| D45 | §10.6「CLI 的 stdout 就是 §6 的外殼」 | 實機回報：`status` 印出 `{"data":{"data":{...}}}`，WebUI 因此在 `status.daemon.mode` 崩潰；同時 `uptime_ms: 0` 顯示 daemon 用了固定時鐘。 | ① `ipc_call` 拆掉 daemon envelope 後才交給 `run_cli` 包一次（`cli::unwrap_envelope`，`ok:false` 轉 `AppError`，exit code 才會正確）；② daemon 改用 `SystemClock`；③ 引擎改以「實際能力」判定（binder 開啟＋`cgroup.freeze` 存在），probe 建議值只作參考，不可用時把原因寫進 `issues`。 | 前端只會看到單層 `data`；時間相關邏輯（寬限、冷卻、喚醒）才會推進；引擎不可用時 UI 有可讀原因。 |
| D43 | v3 §7.4「設定頁」＋ 使用者要求「內建更新」 | 規格要求「完全離線、不得引用外部資源」，但使用者要內建更新檢查；自動連網會違反離線原則並洩漏使用情形。 | 更新檢查**只在使用者按下「檢查更新」時**才 `fetch` GitHub Releases API；失敗一律顯示「無法檢查（離線或被阻擋）」。不在背景自動檢查、不送任何裝置資訊。版本比較用 `tag_name` 的 `vX.Y.Z`；因此**發版必須打這種 tag**。 | 同時滿足「離線優先」與「使用者主動要更新」；請求只帶標準 HTTP header，不帶 device id。 |
| D44 | §6.4「15 個扁平 key」 | v3 的設定頁有「音訊／喚醒鎖／懸浮窗」三個獨立開關，但原本的 `set-config` 只有總開關。 | 新增 `smart_exemption_audio`、`smart_exemption_wakelock`、`smart_exemption_overlay` 三個 key（共 **18** 個），對應 `settings.smart_exemption.*`。 | 前端有開關就必須能持久化，否則按了沒反應比沒有更糟。 |
| D33 | L1「內建硬編碼保護清單」＋ 八-1 失敗保守 | 只靠硬編碼套件名保護 root 管理器會失準：KernelSU／APatch 都支援**隨機化／隱藏管理器包名**，而且改名後硬編碼清單完全失效，一旦被凍結使用者就開不了管理器。 | 管理器包名一律**從管理器自己的 daemon 二進位與設定檔推導**（`ksud`／`apd`／`fpd` 內的 `<pkg>.ui.MainActivity`、`L…/ui/MainActivity;`、`/data/adb/ksu/.dynamic_managers`、`/data/adb/ap/manager_package`、`/data/adb/fp/manager_package`），硬編碼清單只當「補充提示」。詳細見 9.7／9.10。 | 這是使用者明確要求的「防止直接殺死主管理器」：保護對象必須跟著實際安裝的管理器走，而不是跟著我的猜測走。 |

---

## 3. 目錄樹與每個檔案職責

```
itombstone_pro/                      # KernelSU 模組根（部署於 /data/adb/modules/itombstone_pro/）
├── module.prop                      # id=itombstone_pro / name / version / versionCode / author / description
├── customize.sh                     # 安裝檢查：arm64、API>=31、root 管理器偵測與版本；不符即 abort；設定權限與 SELinux context
├── post-fs-data.sh                  # [極輕量] boot_guard 計數 +1；若計數 >=3 建立 state/safe_mode；不做任何耗時操作
├── service.sh                       # 等 sys.boot_completed=1 → 延遲 20s → setsid nohup bin/itombstoned --daemon；單例（flock run/itombstoned.lock）
├── uninstall.sh                     # 先 unfreeze-all --force；失敗則依 state/frozen.state 以 shell 逐 pid 寫 cgroup.freeze=0；最後清 state/run
├── bin/
│   └── itombstoned                  # Rust 單一執行檔（daemon / CLI / --guardian 三種模式）
├── config/
│   ├── whitelist.json               # 使用者白名單、額外保護、廠商前綴豁免、建議精靈狀態（可寫）
│   ├── settings.json                # 全域設定（可寫，原子替換）
│   └── protected_core.json          # 內建核心/廠商/root 生態保護清單（唯讀，隨版本更新）
├── state/
│   ├── frozen.state                 # 我方凍結紀錄（每次變更原子寫入；含 boot_id / starttime）
│   ├── framework_backup.json        # framework_assist 模式的原始 settings 備份
│   ├── safe_mode                      # 存在即代表上次異常，UI 顯示原因
│   ├── boot_guard                   # 文字：count|last_ts_ms|last_version
│   └── stats.json                   # 統計（喚醒次數、原因分類、CPU 估計）；預設 60s 落盤一次
├── run/                             # 0700；itombstoned.sock(0600) / itombstoned.pid / itombstoned.lock / guardian 管道（匿名 pipe，不落檔）
├── logs/                            # itombstoned.log(+.1/.2)；單檔 <=512KB、最多 3 份、環形輪替
└── webroot/                         # KsuWebUI 前端（完全離線）
    ├── index.html  style.css  about.json          # about.json：作者資訊（見 14.6）
    └── js/  core.js  i18n.js  views/{process,whitelist,settings}.js  charts.js
```

開發倉庫（不進 zip）另含：

```
src/                                 # Rust 原始碼（見第 4 章）
Cargo.toml  Cargo.lock
.cargo/config.toml
build.sh
.github/workflows/build.yml
tests/fixtures/                      # 供單元測試的位元組樣本（allowlist、packages.list、/proc 假檔）
docs/SPEC_v2.txt  docs/CONTRACT.md   # 本文件
```

### 3.1 每個檔案職責（重點檔案）

| 檔案 | 職責 | 明確不做的事 |
| --- | --- | --- |
| `customize.sh` | 架構/API/管理器檢查、`set_perm_recursive`、必要時 `abort "訊息"` | 不改系統屬性、不啟用任何凍結 |
| `post-fs-data.sh` | `boot_guard` 計數、必要時建立 `safe_mode` 標記 | 不啟動 daemon、不 sleep、不解析 JSON |
| `service.sh` | 等 `sys.boot_completed`、延遲 20s、`setsid` 啟動、`flock` 單例 | 不檢查/不修改凍結狀態（那是 daemon 的啟動自檢責任） |
| `uninstall.sh` | 解凍救援（binary 優先，shell 後備）、清理 `state/`、`run/`、`logs/` | 不刪除 `config/whitelist.json` 的使用者備份以外內容（保留 `whitelist.json` 以便重安裝沿用） |
| `bin/itombstoned --daemon` | 唯一狀態寫入者：掃描、決策、凍結/解凍、IPC、統計、日誌 | 不做 UI、不監聽 TCP |
| `bin/itombstoned <cmd>` | 薄客戶端：校驗參數 → IPC → 印 JSON → 退出碼 | 不直接寫 cgroup（`unfreeze-all --force` 與 `probe` 例外） |
| `bin/itombstoned --guardian` | 阻塞讀管道直到 EOF → 依 `frozen.state` 全數解凍 → 退出 | 不做掃描、不寫日誌以外的檔案、不與 daemon 共享執行緒 |
| `config/protected_core.json` | 唯讀保護清單（核心/廠商前綴/root 生態/動態 role） | 使用者不可修改（權限 0644 root，UI 不提供寫入） |

---

## 4. Rust 模組劃分與公開函式簽名

### 4.1 全域約束

- edition 2021，`rust-version = "1.75"`，`#![forbid(unsafe_op_in_unsafe_fn)]`；unsafe 僅允許出現在 `freezer/*` 與 `util/fs.rs` 的必要 syscall 包裝，且每處必須有 `// SAFETY:` 註解。
- 依賴（版本 pin，禁止新增）：

```toml
[dependencies]
serde      = { version = "=1.0.203", features = ["derive"] }
serde_json = { version = "=1.0.117" }
libc       = "=0.2.155"

[profile.release]
opt-level = "z"; lto = true; codegen-units = 1; strip = true; panic = "unwind"
[profile.release.package."*"] opt-level = "z"
```

> 若為了 musl 靜態連結真的必須多一個 crate（例如 `rustix`），我會先在回覆中提出理由並等你同意——目前判斷：不需要。

- 執行緒模型（固定 4 條執行緒 + 1 個 guardian 進程，不得再增加）：

| 執行緒 | 週期 | 責任 |
| --- | --- | --- |
| `main`（policy loop） | `main_tick_ms`=1000（螢幕滅時 2000） | 掃描、FSM、決策、凍結/解凍、`frozen.state` 落盤 |
| `poller`（T1/T2/T3） | 50ms（frozen set 為空→1000ms） | 只讀 `/proc/<pid>/oom_score_adj`、`cgroup.events`、binder info；產生 `WakeEvent` |
| `ipc`（accept loop） | 事件驅動 | 每個連線一個短命工作（同一時間最多 4 個），回應 JSON |
| `l5`（exemption collector） | 事件驅動 + 2s 限速 | 唯一允許 spawn `dumpsys` 的地方 |
| `guardian`（獨立進程） | 阻塞讀 | 父進程死亡即救援 |

- 可測試性：所有與 `/proc`、`/sys`、`cmd`、`dumpsys` 的互動都經由 trait（`ProcSource`、`SysSource`、`ShellSource`、`Clock`），純邏輯（UID 計算、過濾器、FSM、退避、allowlist 解析、JSON 校驗）不依賴真實環境，可用 `cargo test` 在電腦上跑。

### 4.2 `src/main.rs`

```rust
pub fn main();                                        // 依 argv[0]/argv[1] 分派 daemon / guardian / cli
fn run_as_daemon() -> !;                              // 單例鎖 → Daemon::boot() → 主迴圈
fn run_as_guardian(pipe_fd: libc::c_int) -> !;        // 見 guardian.rs
fn run_as_cli(argv: &[String]) -> i32;                // 回傳退出碼
```

### 4.3 `src/error.rs` `[新增]`

```rust
pub enum ErrorCode { E_USAGE, E_DAEMON_DOWN, /* … 見第 11 章 … */ }
pub struct AppError { pub code: ErrorCode, pub message: String, pub detail: serde_json::Value }
impl AppError { pub fn new(code: ErrorCode, msg: impl Into<String>) -> Self;
                pub fn with_detail(self, key: &str, v: serde_json::Value) -> Self;
                pub fn from_errno(code: ErrorCode, errno: i32, ctx: &str) -> Self;
                pub fn exit_code(&self) -> i32; }
pub type Result<T> = std::result::Result<T, AppError>;
impl From<std::io::Error> for AppError;               // NotFound/ESRCH 對應 E_NOT_FOUND 而非失敗
```

### 4.4 `src/config.rs` `[新增]`

```rust
pub struct Settings { /* 見 6.2，欄位與 JSON 一一對應 */ }
impl Settings { pub fn load(path: &Path) -> Result<Settings>;      // 缺檔→建立預設
                pub fn validate(&self) -> Result<()>;
                pub fn save_atomic(&self, path: &Path) -> Result<()>;
                pub fn get_flat(&self, key: &str) -> Option<serde_json::Value>;
                pub fn set_flat(&mut self, key: &str, raw: &str) -> Result<serde_json::Value>; }
pub struct Whitelist { /* 見 6.1 */ }
impl Whitelist { pub fn load(path: &Path) -> Result<Whitelist>;
                 pub fn save_atomic(&self, path: &Path) -> Result<()>;
                 pub fn is_whitelisted(&self, pkg: &str) -> bool;
                 pub fn toggle(&mut self, pkg: &str) -> bool;                     // 回傳新狀態
                 pub fn set_root_inherit(&mut self, pkg: &str, on: bool) -> bool; }
pub struct ProtectedCore { pub core_packages: Vec<String>, pub core_prefixes: Vec<String>,
                           pub vendor_prefixes: Vec<String>, pub root_eco_packages: Vec<String> }
impl ProtectedCore { pub fn load(path: &Path) -> Result<ProtectedCore>;          // 內嵌 fallback 於 binary
                    pub fn is_core(&self, pkg: &str) -> Option<&'static str>; }  // 回傳保護理由
```

### 4.5 `src/model.rs` `[新增]`

```rust
pub struct AppKey { pub package: String, pub uid: u32, pub user_id: u32 }
pub struct ProcInfo { pub pid: i32, pub starttime_ticks: u64, pub oom_score_adj: i32,
                      pub process_name: String, pub runtime_protected: Option<RuntimeProtection>,
                      pub rss_kb: u64, pub utime_ms: u64, pub stime_ms: u64,
                      pub in_top_app_cpuset: bool, pub binder_fd: bool }
pub struct AppSnapshot { pub key: AppKey, pub label: Option<String>, pub procs: Vec<ProcInfo>,
                         pub fingerprint: u64, pub ts_ms: u64 }
pub enum AppState { Foreground, RunningBg, GraceCountdown, WouldFreeze, Freezing, Frozen, Thawing,
                    Cooldown, ExemptActive, Backoff, BlockedThisBoot, ProtectedSystem, ProtectedCore,
                    ProtectedRoot, ProtectedUser, ProtectedVendor, ProtectedSelf, Unknown }
pub enum EngineKind { CgroupV2Binder, CgroupV1Binder, Sigstop, FrameworkAssist, None }
pub enum WakeReason { T1AdjDrop, T2AsyncRecv, T2SyncRecv, T3TopApp, T4Event, UserCmd, ModeChange,
                      Shutdown, Watchdog, Guardian, StartupRescue, ModuleDisabled }
pub enum Layer { L1System, L2Root, L3User, L4Foreground, L5Active, L6Grace, L7Coexist }
pub enum Verdict { Pass, Hit { layer: Layer, reason: &'static str }, Unknown { layer: Layer } }
pub struct FreezePlan { pub app: AppKey, pub pids: Vec<(i32 /*pid*/, u64 /*starttime*/)>,
                        pub engine: EngineKind, pub fingerprint: u64 }
pub struct FreezeReport { pub app: AppKey, pub frozen_pids: Vec<i32>, pub elapsed_ms: u64 }
pub struct WakeEvent { pub app: AppKey, pub pid: i32, pub reason: WakeReason, pub ts_ms: u64 }
```

### 4.6 `src/pkg/mod.rs`、`system_detect.rs`、`uid_map.rs`

```rust
pub trait PkgSource { fn packages_list(&self) -> Result<Vec<u8>>;
                      fn system_packages(&self) -> Result<String>;              // cmd package list -s -f -U
                      fn mtime(&self) -> Option<(i64, u64)>; }
pub struct PkgIndex { /* pkg → {uid, apk_path, is_system}; uid → Vec<pkg>; 共享 uid 標記 */ }
impl PkgIndex { pub fn rebuild(src: &dyn PkgSource, now_ms: u64) -> Result<PkgIndex>;
                pub fn lookup(&self, pkg: &str) -> Option<&PkgEntry>;
                pub fn uid_packages(&self, uid: u32) -> &[String];
                pub fn is_system_pkg(&self, pkg: &str) -> bool;
                pub fn third_party_apps(&self) -> impl Iterator<Item = &PkgEntry>;
                pub fn stale(&self, now_ms: u64) -> bool; }
pub fn app_id(uid: u32) -> u32;                       // uid % 100000
pub fn is_system_uid(uid: u32) -> bool;               // app_id(uid) < 10000 || >= 90000（isolated）
pub fn parse_packages_list(bytes: &[u8]) -> Vec<RawPkgLine>;
pub fn parse_cmd_packages(stdout: &str) -> Vec<RawSystemPkg>;
```

### 4.7 `src/rootmgr/*`（含 `manager.rs` `[新增]`）

```rust
pub enum RootKind { KernelSu, KernelSuNext, SukiSu, Apatch, FolkPatch, Magisk, None }

pub trait RootProvider {
    fn kind(&self) -> RootKind;
    fn manager_package(&self) -> Option<&str>;
    fn allowlist_path(&self) -> Option<&Path>;
    fn fingerprint(&self) -> Result<(i64 /*mtime*/, u64 /*size*/)>;
    fn list_granted_uids(&self) -> Result<GrantedSet>;   // 失敗 → Err，呼叫端進入 root_list_unavailable
}

pub struct GrantedSet { pub uids: Vec<u32>, pub packages: Vec<(String, u32)>, pub parser_version: u16 }
pub fn detect() -> Box<dyn RootProvider>;            // 依序 KernelSU 家族 → APatch/FolkPatch → Magisk

/// 三種 allowlist 解析器：全部「魔數/版本/長度」三重校驗，任何不符即 Err（fail-closed）。
pub fn parse_ksu_allowlist(bytes: &[u8]) -> Result<GrantedSet>;          // magic 0x7f4b5355, v2..=4
pub fn parse_apatch_package_config(bytes: &[u8]) -> Result<GrantedSet>;  // CSV: pkg,exclude,allow,uid
pub fn parse_magisk_policies(stdout: &str) -> Result<GrantedSet>;        // 逐 token 取 `uid=<n>`

// manager.rs：管理器包名偵測（不硬編碼，支援隱藏/隨機化包名）
pub struct ManagerInfo { pub kind: RootKind, pub package: String, pub brand: String, pub source: ManagerSource }
pub enum ManagerSource { DynamicManagers, ManagerPackageFile, DaemonComponent, KnownList, MagiskFixed, NoneFound }
pub fn detect_managers(pkg_uid: &std::collections::HashMap<String, u32>) -> Vec<ManagerInfo>;
pub fn is_manager_package(pkg: &str, kind: RootKind) -> bool;
pub fn manager_uids(pkg_uid: &std::collections::HashMap<String, u32>) -> Vec<u32>;
pub fn components_in_binary(data: &[u8]) -> Vec<String>;      // `<pkg>.ui.MainActivity` / `L…/ui/MainActivity;`
pub fn installed_packages_in(data: &[u8], known: &std::collections::HashMap<String, u32>) -> Vec<String>;
```

### 4.8 `src/filter/*`

```rust
pub struct DecisionCtx<'a> { pub app: &'a AppSnapshot, pub now_ms: u64,
                             pub pkg: &'a PkgIndex, pub wl: &'a Whitelist,
                             pub core: &'a ProtectedCore, pub root: &'a RootState,
                             pub l5: &'a L5Snapshot, pub sys: &'a SysState }
pub trait Filter { fn layer(&self) -> Layer; fn evaluate(&self, ctx: &DecisionCtx) -> Verdict; }
pub struct FilterChain { /* L1..L7 實例 */ }
impl FilterChain { pub fn new(cfg: &ProtectedCore) -> Self;
                   pub fn pre_gate(&self, ctx: &DecisionCtx) -> Verdict;     // L1,L2,L3
                   pub fn state_gate(&self, ctx: &DecisionCtx) -> Verdict;   // L4
                   pub fn active_gate(&self, ctx: &DecisionCtx) -> Verdict;  // L5
                   pub fn coexist_gate(&self, ctx: &DecisionCtx) -> Verdict; // L7
                   pub fn full(&self, ctx: &DecisionCtx) -> Verdict; }       // 依 D2 順序
```

### 4.9 `src/freezer/*`

```rust
pub trait FreezeEngine {
    fn kind(&self) -> EngineKind;
    fn available(&self) -> bool;
    fn freeze(&mut self, plan: &FreezePlan, opts: &FreezeOpts) -> Result<FreezeReport>;
    fn unfreeze(&mut self, pids: &[(i32, u64)], opts: &FreezeOpts) -> Result<UnfreezeReport>;
    fn health(&self) -> EngineHealth;
}
pub struct FreezeOpts { pub binder_timeout_ms: u32, pub verify_timeout_ms: u32,
                        pub unfreeze_order: UnfreezeOrder }
impl CgroupV2BinderEngine { pub fn probe(sys: &dyn SysSource) -> ProbeEngineResult; }
impl Binder {
    pub fn open(dev: &Path) -> Result<Binder>;                   // 常駐 fd，不 mmap
    pub fn freeze(&self, pid: i32, enable: bool, timeout_ms: u32) -> Result<()>;
    pub fn frozen_info(&self, pid: i32) -> Result<FrozenInfo>;   // sync_recv / async_recv
}
pub struct FrozenInfo { pub pid: i32, pub sync_recv: u32, pub async_recv: u32 }
pub fn cgroup_freeze_path(uid: u32, pid: i32) -> PathBuf;        // /sys/fs/cgroup/uid_X/pid_Y/cgroup.freeze
pub fn read_frozen_flag(uid: u32, pid: i32) -> Result<Option<u8>>;   // cgroup.events 的 frozen
pub fn write_freeze_flag(uid: u32, pid: i32, on: bool) -> Result<()>;
```

### 4.10 `src/watch/*`

```rust
pub struct WatchSet { /* 目前凍結中的 pid → (uid, starttime, app) */ }
impl WatchSet { pub fn rebuild(&mut self, st: &FrozenState);
                pub fn tick(&mut self, src: &dyn ProcSource, now_ms: u64) -> Vec<WakeEvent>;
                pub fn is_empty(&self) -> bool;
                pub fn interval_ms(&self) -> u32; }             // 空集合 → 1000
pub fn read_oom_score_adj(src: &dyn ProcSource, pid: i32) -> Result<i32>;
pub fn in_top_app_cpuset(src: &dyn ProcSource, pid: i32) -> Result<bool>;
```

### 4.11 `src/state.rs` `[新增]`、`daemon.rs`、`ipc.rs`、`guardian.rs`、`log.rs`、`stats.rs`、`probe.rs`

```rust
// state.rs
pub struct FrozenState { pub boot_id: String, pub entries: Vec<FrozenEntry> }
impl FrozenState { pub fn load(path: &Path) -> Result<FrozenState>;
                   pub fn save_atomic(&self, path: &Path) -> Result<()>;
                   pub fn effective_pids(&self) -> Vec<(u32 /*uid*/, i32 /*pid*/, u64 /*starttime*/)>;
                   pub fn upsert(&mut self, e: FrozenEntry); pub fn remove(&mut self, pkg: &str); }
// daemon.rs
impl Daemon {
    pub fn boot() -> Result<Daemon>;                       // 鎖 → 載入設定/狀態 → 啟動自檢解凍 → probe → guardian
    pub fn run(&mut self) -> Result<()>;                   // 主迴圈（含 catch_unwind 與 heartbeat）
    pub fn handle(&mut self, req: &Request) -> Response;    // IPC 指令分派（唯一狀態寫入點）
    pub fn tick(&mut self);                                // 單次決策週期（可注入時鐘，供測試）
}
// ipc.rs
pub fn serve(sock: &Path, handler: Arc<Mutex<Daemon>>) -> Result<()>;
pub fn request(sock: &Path, req: &Request, timeout: Duration) -> Result<Response>;
pub fn read_frame<R: Read>(r: &mut R) -> Result<Vec<u8>>;   // u32 BE 長度 + JSON，上限 4 MiB
pub fn write_frame<W: Write>(w: &mut W, body: &[u8]) -> Result<()>;
pub fn peer_is_root(stream: &UnixStream) -> bool;           // SO_PEERCRED
// guardian.rs
pub fn spawn() -> Result<GuardianHandle>;                   // fork + pipe；父端只保留寫端
pub fn run(pipe_fd: RawFd) -> !;
// log.rs
pub fn init(dir: &Path, level: Level, max_bytes: u64, max_files: u8) -> Result<()>;
pub fn log(level: Level, module: &str, msg: &str);
pub fn tail(n: usize) -> Result<Vec<String>>;
// stats.rs
pub fn record_freeze(app: &AppKey, engine: EngineKind, elapsed_ms: u64);
pub fn record_unfreeze(app: &AppKey, reason: WakeReason, latency_ms: u64, info: Option<FrozenInfo>);
pub fn record_wake(reason: WakeReason);
pub fn roll_24h(now_ms: u64);
// probe.rs
pub fn run(deep: bool) -> ProbeReport;                      // deep=true 時執行 freeze/thaw 自檢
```

---

## 5. 資料模型與單位

| 概念 | 定義 | 單位／型別 |
| --- | --- | --- |
| `uid` | Linux uid（含多用戶 100000*n 偏移） | u32 |
| `app_id` | `uid % 100000`；<10000 系統、90000~99999 isolated | u32 |
| `user_id` | `uid / 100000` | u32 |
| 時間戳 | epoch 毫秒 | u64 `*_ts_ms` |
| 時長 | 毫秒 | u64 `*_ms` |
| 記憶體 | KB | u64 `*_kb` |
| 百分比 | 0~100 | f64 `*_pct` |
| 進程識別 | `(pid, starttime_ticks)`；`starttime` 取 `/proc/<pid>/stat` 第 22 欄（clock ticks since boot） | i32 / u64 |
| 指紋 | 進程集合雜湊（FNV-1a 64） | u64 hex string |

### 5.1 狀態列舉（對外字串，全部 snake_case）

`AppState` → 字串：`foreground`、`running_bg`、`grace_countdown`、`would_freeze`、`freezing`、`frozen`、`thawing`、`cooldown`、`exempt_active`、`backoff`、`blocked_this_boot`、`protected_system`、`protected_core`、`protected_root`、`protected_user`、`protected_vendor`、`protected_self`、`unknown`。

> 規格 6.2 已列者：`frozen`／`grace_countdown`／`running_bg`／`foreground`／`protected_root`／`protected_user`／`protected_vendor`／`exempt_active`／`backoff` 全部保留原名；其餘為補充（`would_freeze` 為 D3 決策，`protected_system`／`protected_core` 用來區分 L1 的「系統」與「硬編碼核心」）。

### 5.2 其他列舉

- `EngineKind`：`cgroup_v2_binder`｜`cgroup_v1_binder`｜`sigstop`｜`framework_assist`｜`none`
- `Mode`：`active`｜`monitor_only`｜`paused`
- `DaemonStatus`：`starting`｜`running`｜`safe_mode`｜`shutting_down`｜`daemon_down`（僅 CLI 端合成）
- `RootKind`：`kernelsu`｜`kernelsu_next`｜`sukisu`｜`apatch`｜`folkpatch`｜`magisk`｜`none`
- `ProtectionSource`：`protected_core_list`｜`system_flag`｜`system_path`｜`vendor_prefix`｜`root_allowlist`｜`user_whitelist`｜`self`｜`shared_uid`｜`dynamic_role`｜`ime`｜`launcher`
- `ExemptReason`：`audio_active`｜`media_session_active`｜`call_active`｜`camera_active`｜`mic_active`｜`fg_service_with_notification`｜`vpn_active`｜`accessibility_service`｜`notification_listener`｜`device_admin`｜`ime_active`｜`wallpaper`｜`app_widget_host`｜`wakelock_held`｜`download_active`｜`bound_service`｜`overlay_window`
- `WakeReason`：`t1_adj_drop`｜`t2_async_recv`｜`t2_sync_recv`｜`t3_top_app`｜`t4_event`｜`user_cmd`｜`mode_change`｜`shutdown`｜`watchdog`｜`guardian`｜`startup_rescue`｜`module_disabled`
- `IssueCode`（UI 橫幅）：`root_list_unavailable`｜`root_list_empty`｜`oem_freezer_conflict`｜`config_invalid`｜`state_corrupt`｜`engine_unavailable`｜`safe_mode`｜`pkg_cache_stale`｜`l5_unavailable`｜`selinux_denied`｜`binder_ioctl_unsupported`｜`severity ∈ info/warn/error`
- 設定列舉（§6.2 的對應值）：`ScreenPolicy`＝`freeze_always`/`screen_off_only`；`EnginePreference`＝`auto`/`cgroup_v2_binder`/`cgroup_v1_binder`/`framework_assist`；`UnfreezeOrder`＝`binder_first`/`cgroup_first`；`UiLanguage`＝`auto`/`zh-TW`/`zh-CN`/`en`（**大小寫敏感**）；`ReducedMotion`＝`auto`/`on`/`off`；`LogLevel`＝`error`/`warn`/`info`/`debug`
- `RuntimeProtection`（掃描階段判定、L1 直接採信）：`exempt_name`｜`data_adb_exe`｜`root_framework_domain`｜`root_uid`
- `FailStage`（只寫在日誌與 `state_detail.backoff_reason`）：`binder_pending_txn`｜`binder_ioctl`｜`binder_no_proc_conflict`｜`cgroup_write`｜`cgroup_verify_timeout`｜`procs_changed`｜`state_write`｜`engine_unavailable`｜`filter_changed`

---

## 6. 設定檔與狀態檔 Schema

### 6.1 `config/whitelist.json`

```json
{
  "schema_version": 2,
  "updated_ts_ms": 1765521234567,
  "inherit_root_allowlist": true,
  "apps": {
    "jp.naver.line.android": { "whitelist": true, "root_inherit": true, "allow_freeze_confirmed": false, "note": "" },
    "com.example.game":      { "whitelist": false, "root_inherit": false, "allow_freeze_confirmed": true, "note": "測試用" }
  },
  "extra_protect": { "packages": ["com.example.bank"], "uids": [] },
  "vendor_waived_packages": ["com.vivo.gamebox"],
  "suggestions": { "dismissed_categories": [], "accepted_packages": [] }
}
```

| 欄位 | 型別 | 必填 | 預設 | 範圍／驗證 |
| --- | --- | --- | --- | --- |
| `schema_version` | int | 是 | 2 | 必須 == 2，否則 `E_CONFIG_INVALID` |
| `updated_ts_ms` | u64 | 是 | 寫入時自動 | > 0 |
| `inherit_root_allowlist` | bool | 是 | `true` | — |
| `apps` | map<package, object> | 是 | `{}` | key 符合 `^[A-Za-z0-9_.]+$`，長度 1..128；最多 2000 筆 |
| `apps.*.whitelist` | bool | 否 | `false` | 缺省視為 `false` |
| `apps.*.root_inherit` | bool | 否 | `true` | `false` = 使用者已二次確認「解除繼承保護」 |
| `apps.*.note` | string | 否 | `""` | ≤ 200 字元，僅存不影響決策 |
| `apps.*.allow_freeze_confirmed` | bool | 否 | `false` | **僅在 `root_list_unavailable=true` 時有意義**：L2 解析失敗後，只有此旗標為 `true` 的 App 會被凍結（規格 L2 的「非明確由使用者確認者一律不凍結」）；其餘情況不影響決策 |
| `extra_protect.packages` | array<string> | 否 | `[]` | 同 package 規則；語意＝額外永不凍結 |
| `extra_protect.uids` | array<u32> | 否 | `[]` | 10000..199999 |
| `vendor_waived_packages` | array<string> | 否 | `[]` | 廠商前綴保護的豁免（需二次確認寫入） |
| `suggestions.*` | array<string> | 否 | `[]` | 僅 UI 狀態 |

規則：`whitelist=true` **且** `root_inherit=true` 時兩者為「或」關係（任一成立即保護）；`root_inherit=false` 只代表「不因 root 授權而繼承」，不影響使用者白名單。

### 6.2 `config/settings.json`

```json
{
  "schema_version": 2,
  "mode": "monitor_only",
  "grace_seconds": 10,
  "smart_exemption": {
    "enabled": true,
    "audio_playing": true, "media_session": true, "call_active": true,
    "camera_or_mic": true, "overlay_or_pip": true, "wakelock_held": true,
    "download_active": true, "bound_service": true, "accessibility_service": true,
    "notification_listener": true, "device_admin": true, "vpn_active": true,
    "fg_service_with_notification": true
  },
  "exemption_delay_seconds": 30,
  "wake_on_async": { "enabled": true, "duration_seconds": 5, "max_per_hour": 30 },
  "screen_policy": "freeze_always",
  "screen_off_delay_minutes": 5,
  "engine_preference": "auto",
  "sigstop": { "enabled": false, "ack_risk": false },
  "polling": { "main_tick_ms": 1000, "frozen_poll_ms": 50, "idle_poll_ms": 1000, "screen_off_tick_ms": 2000 },
  "grace": { "reentry_cooldown_seconds": 10 },
  "backoff": { "base_seconds": 5, "multiplier": 3, "max_seconds": 300, "max_failures_per_boot": 5 },
  "freezer": { "binder_timeout_ms": 200, "verify_timeout_ms": 200, "unfreeze_order": "binder_first" },
  "l5": { "ttl_ms": 2000, "min_interval_ms": 2000, "stale_ms": 6000, "dumpsys_timeout_ms": 3000 },
  "boot_guard": { "stable_seconds": 120, "max_strikes": 3 },
  "grayscale": { "enabled": false, "packages": [] },
  "ui": { "language": "auto", "liquid_glass": true, "reduced_motion": "auto" },
  "log": { "level": "info", "max_bytes": 524288, "max_files": 3 },
  "ipc": { "allow_shell_uid": false },
  "stats": { "flush_interval_ms": 60000, "window_ms": 86400000 }
}
```

| 路徑 | 型別 | 預設 | 合法範圍 | 備註 |
| --- | --- | --- | --- | --- |
| `mode` | enum | `monitor_only` | `active`/`monitor_only`/`paused` | 切到 `active` 前必須 `probe` 成功且引擎可用 |
| `grace_seconds` | int | 10 | 3..60 | L6 寬限期 |
| `smart_exemption.enabled` | bool | true | — | 總開關 |
| `smart_exemption.*` | bool | true | — | 各 L5 細項（全 true 為預設） |
| `exemption_delay_seconds` | int | 30 | 0..600 | L5 命中後的「智能豁免延遲」 |
| `wake_on_async.enabled` | bool | true | — | T2 async 暫時喚醒 |
| `wake_on_async.duration_seconds` | int | 5 | 1..60 | — |
| `wake_on_async.max_per_hour` | int | 30 | 1..600 | 超過則改為直接解凍（不放回凍結） |
| `screen_policy` | enum | `freeze_always` | `freeze_always`/`screen_off_only` | — |
| `screen_off_delay_minutes` | int | 5 | 0..60 | 僅 `screen_off_only` 有效 |
| `engine_preference` | enum | `auto` | `auto`/`cgroup_v2_binder`/`cgroup_v1_binder`/`framework_assist` | `sigstop` 不在此列（見下） |
| `sigstop.enabled` | bool | false | — | 需 `ack_risk=true` 才生效 |
| `sigstop.ack_risk` | bool | false | — | UI 二次確認寫入 |
| `polling.main_tick_ms` | int | 1000 | 500..5000 | — |
| `polling.frozen_poll_ms` | int | 50 | 20..1000 | 凍結集合非空時的 T1 週期 |
| `polling.idle_poll_ms` | int | 1000 | 500..5000 | 集合為空時 |
| `polling.screen_off_tick_ms` | int | 2000 | 1000..10000 | 螢幕滅時主迴圈 |
| `grace.reentry_cooldown_seconds` | int | 10 | 0..600 | 解凍後再進入保護 |
| `backoff.base_seconds` | int | 5 | 1..60 | 序列 5s→15s→45s→135s→300s（`base×mult^(n-1)`，上限 300s；規格原文的 5/15/60/300 只是「例如」） |
| `backoff.multiplier` | int | 3 | 2..5 | — |
| `backoff.max_seconds` | int | 300 | 10..3600 | — |
| `backoff.max_failures_per_boot` | int | 5 | 1..20 | 達標 → `blocked_this_boot` |
| `freezer.binder_timeout_ms` | int | 200 | 0..2000 | 0 = 不等待（不建議） |
| `freezer.verify_timeout_ms` | int | 200 | 50..2000 | `cgroup.events` 確認上限 |
| `freezer.unfreeze_order` | enum | `binder_first` | `binder_first`/`cgroup_first` | D1 |
| `l5.ttl_ms` / `min_interval_ms` / `stale_ms` / `dumpsys_timeout_ms` | int | 2000/2000/6000/3000 | ttl≥1000、interval≥2000、stale≥ttl、timeout 500..8000 | 固定下限以保護 CPU |
| `boot_guard.stable_seconds` | int | 120 | 30..600 | 清除 `boot_guard` 的門檻 |
| `boot_guard.max_strikes` | int | 3 | 1..10 | 達標 → 下次開機 `safe_mode` |
| `grayscale.enabled` | bool | false | — | 灰度：只有 `packages` 內的 App 會被凍結 |
| `grayscale.packages` | array<string> | [] | package 規則，≤ 50 | — |
| `ui.language` | enum | `auto` | `auto`/`zh-TW`/`zh-CN`/`en` | — |
| `ui.liquid_glass` | bool | true | — | 關閉即降級為純半透明 |
| `ui.reduced_motion` | enum | `auto` | `auto`/`on`/`off` | — |
| `log.level` | enum | `info` | `error`/`warn`/`info`/`debug` | — |
| `log.max_bytes` | int | 524288 | 65536..4194304 | 規格上限 512KB，允許上調至 4MB |
| `log.max_files` | int | 3 | 1..5 | — |
| `ipc.allow_shell_uid` | bool | false | — | true 時 uid 2000 可唯讀 |
| `stats.flush_interval_ms` | int | 60000 | 10000..600000 | — |
| `stats.window_ms` | int | 86400000 | 固定 | 24 小時窗 |

### 6.3 `config/protected_core.json`（唯讀）

```json
{
  "schema_version": 2,
  "core_packages": ["android", "com.android.systemui", "com.google.android.gms",
                    "com.google.android.gsf", "com.android.vending", "com.android.phone",
                    "com.android.server.telecom", "com.android.bluetooth", "com.android.nfc",
                    "com.google.android.webview", "com.android.webview"],
  "core_prefixes": ["com.android.", "com.google.android.gms.", "com.google.android.trichromelibrary"],
  "vendor_prefixes": ["com.xiaomi.", "com.miui.", "com.mi.", "com.oplus.", "com.coloros.",
                      "com.heytap.", "com.vivo.", "com.samsung.", "com.huawei.", "com.hihonor."],
  "root_eco_packages": ["me.weishu.kernelsu", "me.bmax.apatch", "com.topjohnwu.magisk",
                        "com.rifsxd.ksunext", "moe.shizuku.privileged.api",
                        "org.lsposed.manager", "io.github.vvb2060.mahoshojo"],
  "self_packages": ["com.itombstone.pro"],
  "dynamic_roles": ["ime", "launcher", "dialer", "sms", "contacts", "home"]
}
```

唯讀規則：`core_packages`／`core_prefixes`／`self_packages` 一律不可凍結、UI 不提供按鈕。`vendor_prefixes` 命中者，若 `is_system=false` 且使用者在 UI 二次確認（寫入 `whitelist.vendor_waived_packages`）才可解除。

### 6.4 `set-config` 可接受的扁平 key（D17／D44，共 18 個）

| key | 對應路徑 | 型別 | 範圍 |
| --- | --- | --- | --- |
| `mode` | `mode` | enum | active/monitor_only/paused（有額外守門） |
| `grace_seconds` | `grace_seconds` | int | 3..60 |
| `smart_exemption_enabled` | `smart_exemption.enabled` | bool | true/false |
| `exemption_delay_seconds` | `exemption_delay_seconds` | int | 0..600 |
| `wake_duration_seconds` | `wake_on_async.duration_seconds` | int | 1..60 |
| `screen_policy` | `screen_policy` | enum | freeze_always/screen_off_only |
| `screen_off_delay_minutes` | `screen_off_delay_minutes` | int | 0..60 |
| `engine_preference` | `engine_preference` | enum | auto/cgroup_v2_binder/cgroup_v1_binder/framework_assist |
| `sigstop_enabled` | `sigstop.enabled` | bool | 需 `sigstop.ack_risk=true`，否則 `E_SIGSTOP_NEED_ACK` |
| `main_tick_ms` | `polling.main_tick_ms` | int | 500..5000 |
| `frozen_poll_ms` | `polling.frozen_poll_ms` | int | 20..1000 |
| `ui_language` | `ui.language` | enum | auto/zh-TW/zh-CN/en |
| `liquid_glass` | `ui.liquid_glass` | bool | true/false |
| `log_level` | `log.level` | enum | error/warn/info/debug |
| `grayscale_enabled` | `grayscale.enabled` | bool | true/false |
| `smart_exemption_audio` | `smart_exemption.audio_playing` | bool | true/false |
| `smart_exemption_wakelock` | `smart_exemption.wakelock_held` | bool | true/false |
| `smart_exemption_overlay` | `smart_exemption.overlay_or_pip` | bool | true/false |

### 6.5 `state/frozen.state`

```json
{
  "schema_version": 2,
  "boot_id": "3f1c2a4e-....",
  "written_ts_ms": 1765521234567,
  "daemon_pid": 4321,
  "entries": [
    {
      "package": "com.example.app",
      "uid": 10234,
      "engine": "cgroup_v2_binder",
      "frozen_ts_ms": 1765521230000,
      "fingerprint": "9f2c41a8b3d07e55",
      "procs": [
        { "pid": 12001, "starttime_ticks": 884422, "binder_frozen": true, "cgroup_frozen": true, "sigstop": false }
      ],
      "rss_kb": 98765,
      "cpu_ms_before": 12800
    }
  ]
}
```

規則：
- `boot_id` 取自 `/proc/sys/kernel/random/boot_id`；載入時不符 → 清空 entries（進程已隨開機消失），記 `stale_state_discarded`。
- `procs[].starttime_ticks` 必須存在，否則該筆視為不可解凍的舊格式 → 解凍時跳過並記 `state_mismatch`。
- 必須逐 entry 與逐 proc 可獨立解凍（`unfreeze-all --force` 的容錯基礎）。

### 6.6 `state/stats.json`（摘要，完整欄位見 12.3）

```json
{ "schema_version": 2, "generated_ts_ms": 0,
  "totals": { "freeze_count": 0, "unfreeze_count": 0, "freeze_fail_count": 0, "wake_count": 0 },
  "wake_by_reason": { "t1_adj_drop": 0, "t2_async_recv": 0, "t2_sync_recv": 0, "t3_top_app": 0, "t4_event": 0 },
  "per_app": { "com.example.app": { "freeze_count": 0, "wake_count_total": 0, "wake_count_24h": 0,
                "sync_recv_count": 0, "async_recv_count": 0, "last_freeze_ts_ms": null,
                "last_wake_ts_ms": null, "last_wake_reason": null, "cpu_rate_milli_pct": 0 } },
  "cpu_estimate": { "window_ms": 86400000, "est_saved_cpu_ms": 0 } }
```

### 6.7 `state/boot_guard`

純文字單行：`<count>|<last_ts_ms>|<version>\n`。`post-fs-data.sh` 只做「讀第一欄 +1 寫回」與門檻判斷，禁止在此解析 JSON。

---

## 7. 七層安全過濾器

### 7.1 評估管線（D2）

每一輪 tick 對每個「非系統」App 執行下列管線；**層編號保留規格原文**，實際執行次序為 L1→L2→L3→L4→L6→L5→L7：

```
tick(app):
  1. pre_gate      = L1 ∪ L2 ∪ L3         # 純記憶體/快取查詢
  2. state_gate    = L4                   # /proc/<pid>/oom_score_adj + cpuset
  3. grace_gate    = L6                   # 純計時器
  4. active_gate   = L5                   # 只讀 collector 快照（不 spawn）
  5. coexist_gate  = L7                   # cgroup.events + framework 旗標
  6. 若 mode == monitor_only → state = would_freeze，結束
  7. commit_freeze(app)：進入引擎前**重跑 1~5**（第二次評估，I6）
```

- 任一步的 `Verdict::Hit` → 立即放行，且**不進行後續較貴的層**。
- `Verdict::Unknown`（該層資料不可用）→ 依 I2 視為 `Hit`，並依 7.3 記錄對應 `IssueCode`。
- 兩次評估之間的狀態差異（例如第二次 L1 命中）→ 放棄凍結、回 `running_bg`。

### 7.2 各層的資料來源、成本、快取、失敗策略

| 層 | 判定內容 | 資料來源 | 單次成本 | 快取策略 | 失敗策略（fail-closed） |
| --- | --- | --- | --- | --- | --- |
| **L1** 系統／核心零容忍 | `app_id = uid % 100000`；`app_id<10000` → 系統；`90000..99999` → isolated（隨宿主 App）；`protected_core.json` 的 core/前綴/self；`is_system`（`-s` 旗標）；APK 路徑前綴 `/system/`、`/system_ext/`、`/product/`、`/vendor/`、`/odm/`、`/apex/`；共享 UID（同 uid 任一 pkg 受保護→整個 uid）；root 生態清單；動態 IME／桌面／role | ①掃描時讀到的 uid ②`PkgIndex`（`cmd package list packages -s -f -U --user <id>` + `/data/system/packages.list` 交叉驗證）③記憶體中的 `ProtectedCore` ④`settings get secure default_input_method`／`enabled_input_methods`、`cmd role get-role-holders`、`cmd shortcut get-default-launcher` | 快取命中 < 1µs；重建 30~150ms（spawn 一次 `cmd`） | `PkgIndex`：TTL 60s ＋ `packages.list` 的 `(mtime,size)` 變更即重建；重建期間**整體暫停凍結**（`pkg_cache_stale`）。動態 role：TTL 300s，失敗沿用舊值 | uid 不在索引／`is_system` 未知／APK 路徑不可得 → 視為命中（保護）；完全沒有動態 role 資料 → 該 uid 保護 |
| **L2** Root 白名單繼承 | 被授權 root 的套件／uid 一律保護（`root_inherit` 未關閉）；管理器本身保護 | `RootProvider::list_granted_uids()`；KernelSU 系讀 `/data/adb/ksu/.allowlist`（magic `0x7f4b5355`、version 2..4、v4 entry 784B、pre-v4 776B）；Magisk 取 `magisk --sqlite "select uid,policy from policies"`；APatch 待驗證 | 每秒 1 次 `stat`（< 5µs）；變更才解析整檔（≤ 64KB，< 1ms） | `(mtime,size)` 指紋，變更才重解析 | 解析失敗／魔數不符／版本不支援 → `root_list_unavailable=true`，**只凍結 `allow_freeze_confirmed=true` 的 App**，UI 顯示紅色橫幅 |
| **L3** 使用者白名單＋額外保護 | `apps.*.whitelist`、`extra_protect.packages/uids`、`vendor_waived_packages` | `whitelist.json` | 快取命中 < 1µs | `(mtime,size)` 變更即重載；LKG 保留於記憶體（D4） | 檔案壞 → 用 LKG；無 LKG → 強制 `monitor_only` + `config_invalid` |
| **L4** 前台與可感知保護 | 該 App **所有**進程 `oom_score_adj >= 900`；且無進程在 top-app cpuset | 掃描時批次讀 `/proc/<pid>/oom_score_adj`、`/proc/<pid>/stat`；cpuset 由 probe 決定的路徑（`/dev/cpuset/top-app/cgroup.procs` 或 cgroup v2 的 `top-app` 群組） | 每 pid 1 次 read（~2µs）；cpuset 只在成為候選時查 | 無（adj 變動快，不快取） | 讀不到 adj／cpuset 判斷失敗 → 視為 `adj<900`（即命中，不凍結） |
| **L5** 活動中行為豁免 | 音訊／通話／相機麥克風／前景服務通知／VPN／無障礙／通知監聽／裝置管理／IME／桌布／小工具／wakelock／下載／bound service／懸浮窗 | 獨立 `l5` collector 執行緒：`dumpsys audio`、`dumpsys media_session`、`dumpsys telephony.registry`、`dumpsys power`（wakelock）、`dumpsys activity services`（bound service）… 全部解析成 `L5Snapshot` | collector 一次 20~300ms（**不在決策路徑**）；決策端讀快照 < 1µs | 每次取樣給 `ts_ms`；`ttl_ms=2000`、全域 `min_interval_ms=2000`、`stale_ms=6000`；`dumpsys power` 週期放大到 20s | 快照過期（> `stale_ms`）→ 該子項視為命中；該子項永久不可用 → 仍視為命中但同時產生 `l5_unavailable` 橫幅，使用者可在設定關閉該子項（D26） |
| **L6** 退後台寬限期＋再進入保護 | `Σ(adj>=900)` 連續達 `grace_seconds`；解凍後需再過 `reentry_cooldown_seconds` | 記憶體（`grace_started_ts_ms`、`cooldown_until_ts_ms`） | 0 | — | 計時器狀態不明（重啟後）→ 重新起算寬限期（保守） |
| **L7** OEM／系統凍結器共存 | 候選 pid 是否已被系統凍結（`cgroup.events` 的 `frozen 1` 且不在我方 state）；框架凍結器是否啟用；OEM 凍結機制線索 | 每個候選 pid 讀 `uid_X/pid_Y/cgroup.events`；全域旗標：`settings get global cached_apps_freezer`、`device_config get activity_manager_native_boot use_freezer`（TTL 300s） | 每 pid 1 次 read（~5µs） | 全域旗標 TTL 300s；per-pid 不快取 | `cgroup.events` 讀不到 → 視為 `Hit`（可能有別人在管，不碰）；旗標查不到 → `oem_freezer_conflict` 提示但不禁用（因為 flag 只是提示） |

### 7.3 各層命中後的狀態映射

| 命中層／原因 | `AppState` | `protection_sources[]` |
| --- | --- | --- |
| L1 `app_id<10000` 或 `is_system` 或系統路徑 | `protected_system` | `system_flag`／`system_path` |
| L1 `protected_core.json` core／前綴／self／root 生態 | `protected_core`（self 為 `protected_self`） | `protected_core_list` |
| L1 廠商前綴且 `is_system=false`、未豁免 | `protected_vendor` | `vendor_prefix` |
| L1 共享 UID（同 uid 內僅第三方套件） | `running_bg`（`state_detail.reason=shared_uid_multi_app`，代表「不可獨立凍結」） | `shared_uid` |
| L2 root 授權 | `protected_root` | `root_allowlist` |
| L3 使用者白名單／額外保護 | `protected_user` | `user_whitelist` |
| L4 有進程 adj<900 | `foreground`（存在 adj<700 或 top-app）／`running_bg`（其餘） | — |
| L5 命中 | `exempt_active`（`exempt_reason` 記錄原因，`exempt_until_ts_ms` = now + `exemption_delay_seconds`） | — |
| L6 尚未到期 | `grace_countdown`（`grace_remaining_ms`） | — |
| L7 已被他人凍結 | `running_bg` + `issues[]` 帶 `adopted_by_system` 事件 | — |
| 全部通過且 monitor_only | `would_freeze` | — |
| 全部通過且 active | `freezing` → `frozen` | — |

> 註：共享 UID 命中時，若同 uid 內有系統套件則為 `protected_system`；若僅有「多個第三方套件」則為 `running_bg` 並在 `state_detail.reason` 標 `shared_uid_multi_app`（因為沒有單一套件該被宣告為「受保護」，而是「不可獨立凍結」）。

### 7.4 L5 子項與資料來源對照

| `ExemptReason` | 判定依據（解析後） | 對應 `smart_exemption` 開關 |
| --- | --- | --- |
| `audio_active` | `dumpsys audio` 中該 uid 為 active player／recorder | `audio_playing` |
| `media_session_active` | `dumpsys media_session` 中該 package 的 session 為 `state=playing` | `media_session` |
| `call_active` | `dumpsys telephony.registry` 的 `mCallState != 0`（全域，非 per-app） | `call_active` |
| `camera_active` / `mic_active` | `dumpsys media.camera`／`dumpsys audio` 的 recorder client uid | `camera_or_mic` |
| `fg_service_with_notification` | `dumpsys activity services` 中該 package 有 `isForeground=true` | `fg_service_with_notification` |
| `vpn_active` | `dumpsys activity services` 中該 package 有 `VpnService` 綁定 | `vpn_active` |
| `accessibility_service` | `settings get secure enabled_accessibility_services`（TTL 300s） | `accessibility_service` |
| `notification_listener` | `settings get secure enabled_notification_listeners`（TTL 300s） | `notification_listener` |
| `device_admin` | `dumpsys device_policy` 的 active admins | `device_admin` |
| `ime_active` | L1 的動態 IME 清單（本層重複保護） | 固定啟用 |
| `wallpaper` / `app_widget_host` | `dumpsys wallpaper` 的目前桌布 package／`dumpsys appwidget` 的 host | 固定啟用 |
| `wakelock_held` | `dumpsys power` 的 `Wake Locks` 區段中出現該 package | `wakelock_held` |
| `download_active` | `dumpsys activity services` 中該 package 綁定 `DownloadManager` | `download_active` |
| `bound_service` | `dumpsys activity services` 中該 package 的 service 有 `bindings:` 來自其他 uid | `bound_service` |
| `overlay_window` | `dumpsys window windows` 中該 package 有 `TYPE_APPLICATION_OVERLAY` 可見視窗 | `overlay_or_pip` |

> 所有 `dumpsys` 一律以絕對路徑 `/system/bin/dumpsys` 執行，`timeout_ms` 內未完成即 `SIGKILL` 子進程；輸出 > 2MB 即截斷並視為不可用（fail-closed）。**這是全模組唯一允許 spawn 的地方。**

---

### 7.4.1 第 6 批實作註記

- `scan.rs` 是唯一把 `/proc`／cgroup 事實轉成 [`ProcInfo`] 的地方；L1 只讀
  `runtime_protected` 旗標，因此「掃描器有沒有正確判定」會直接決定 L1 的行為。
- L5 只吃 `L5Snapshot`：**快照過期 → `Unknown`（不凍結）**；總開關關閉 → `Pass`
  （使用者明確不要豁免）。`ime_active`／`wallpaper`／`app_widget_host` 沒有獨立開關，
  永遠視為啟用。
- L7 對「系統已凍結的 pid」回 `Hit(already_frozen_by_system)`；framework／OEM 旗標
  只產生警示（D39）。
- `FilterChain::is_complete()` 在本批之後回 `true`；daemon 進入 `active` 前仍必須
  通過 probe（binder／cgroup 自檢）。

### 7.5 L1 的補充判定（來自舊作實機驗證）

除了 7.2 表格的項目，L1 還必須逐 pid 做下列「低成本、零誤判容忍」的檢查；任一命中即保護：

| # | 檢查 | 方法 | 理由 |
| --- | --- | --- | --- |
| 1 | 進程可執行檔在 `/data/adb` 之下 | `readlink /proc/<pid>/exe` 以 `/data/adb` 或模組目錄開頭 | root 管理器 daemon（`ksud`／`apd`／`fpd`／`magisk`）與模組自己的進程絕不可凍結 |
| 2 | SELinux domain 屬於 root 框架 | `/proc/<pid>/attr/current` 以 `u:r:ksu:`／`u:r:su:`／`u:r:magisk:` 開頭 | 這是管理器交派出去的 root shell（含隱藏包名管理器的 WebUI shell），凍結它等於鎖死 root |
| 3 | 進程名在 `EXEMPT_NAMES` | `/proc/<pid>/status` 的 `Name:`（**內核截斷為 15 字元**，需用前綴比對） | `system_server`／`zygote`／`surfaceflinger`／`servicemanager`／`lmkd`／`init` 等即使出現在 App 的 cgroup 內也不可碰 |
| 4 | `uid == 0` 的進程 | `/proc/<pid>/status` 的 `Uid:` | 只處理「使用者 App 的進程」；uid 0 一律不動（不區分它是不是 App 的 root shell） |
| 5 | cgroup 路徑的 uid token 必須**完全相等** | 解析 `/proc/<pid>/cgroup` 時比對 `uid_<uid>` 後面不能接數字 | 否則 `uid_10123` 會誤匹配 `uid_101230`（真實 bug 類型，舊作已有單元測試） |
| 6 | 管理器包名（9.7.4／9.10） | 見 9.10 | 隱藏包名的管理器只能靠二進位字串推導 |

`EXEMPT_NAMES`（比對時需支援 15 字元前綴）：
`system_server`、`zygote`、`zygote64`、`surfaceflinger`、`servicemanager`、`hwservicemanager`、
`vndservicemanager`、`vold`、`netd`、`logd`、`lmkd`、`init`、`ueventd`。
另加本模組自身：`itombstoned`（`protected_self`）。

### 7.6 喚醒觸發器（T1／T2／T3，第 8 批實作）

| 觸發 | 判定 | 優先序 | 動作 |
| --- | --- | --- | --- |
| T2 sync | `BINDER_GET_FROZEN_INFO.sync_recv != 0` | **3（最高）** | 立即解凍（呼叫方在等，可能是 system_server） |
| T3 | pid ∈ top-app cpuset | 2 | 立即解凍 |
| T1 | `/proc/<pid>/oom_score_adj < 900` | 1 | 立即解凍 |
| T2 async | `async_recv != 0` | 0（最低） | 依 `wake_on_async` 暫時喚醒 |

- 同一個 pid 同時命中多個觸發時，只產生**一個**事件，取優先序最高者（避免統計重複計數）。
- 觸發後立刻把 pid 從 `WatchSet` 移除；daemon 解凍失敗時由 `frozen.state` 重新建立（不會漏監視）。
- `/proc/<pid>/oom_score_adj` 回 `ENOENT` → 視為進程已消失，移除且**不產生事件**（不寫統計）。
- 讀取失敗（權限／競態）或 binder ioctl 失敗 → 這一輪跳過，**不得**把進程當成死的，也**不得**誤觸發。
- 輪詢週期：集合非空 50ms、空 1000ms（`polling.frozen_poll_ms`／`idle_poll_ms`）。

## 8. 凍結／解凍狀態機

### 8.1 全域（daemon）狀態機

| 狀態 | 說明 | 允許凍結 | 允許新凍結 | 進入條件 |
| --- | --- | --- | --- | --- |
| `starting` | 程序已起，尚未載入設定 | 否 | 否 | 啟動 |
| `rescuing` | 依 `frozen.state` 啟動自檢解凍 | 否（只解凍） | 否 | 設定載入成功 |
| `probing` | 引擎探測＋自檢 round-trip | 否 | 否 | 解凍完成 |
| `running_monitor` | `mode=monitor_only` | 否 | 否（只產生 `would_freeze`） | probe 完成且模式為 monitor_only |
| `running_active` | `mode=active` | 是 | 是 | probe 完成、引擎可用、模式為 active |
| `paused` | 停止管理 | 否 | 否 | 使用者切 `paused`（進入前先 `unfreeze_all`） |
| `safe_mode` | 安全模式（boot guard／config 壞／watchdog 觸發） | 否 | 否 | 見 8.4 |
| `shutting_down` | 收到 SIGTERM/SIGINT 或 `disable`/`remove` | 解凍中 | 否 | 見 8.4 |

轉換條件：

```
starting → rescuing           : 設定與 state 載入成功（設定壞 → safe_mode）
rescuing → probing            : 所有可解凍項目處理完畢（部分失敗 → 仍前進，記 issues）
probing  → running_monitor    : probe.verdict.engine != none 或 使用者指定 monitor_only
probing  → running_active     : probe 成功 + engine 可用 + mode==active
probing  → safe_mode          : probe 顯示 binder/cgroup 皆不可用（I1 無法滿足）
running_monitor ↔ running_active : set-mode（→ active 需 probe.verdict.engine_available）
running_*  → paused           : set-mode paused（先 unfreeze_all(force)）
paused     → running_monitor/active : set-mode（重新 probe 輕量版）
任意       → safe_mode        : watchdog／config_invalid（無 LKG）／連續失敗／boot_guard 超標
任意       → shutting_down    : SIGTERM/SIGINT/SIGHUP? (SIGHUP=reload)／detect disable|remove
shutting_down → exit(0)       : unfreeze_all 完成
```

### 8.2 每個 App 的狀態機

狀態語意（對外即 `state` 欄位）：

| 狀態 | 語意 | 可否被凍結 |
| --- | --- | --- |
| `foreground` | 至少一個進程 adj < 700，或存在於 top-app cpuset | 否 |
| `running_bg` | 所有進程 700 ≤ adj < 900（服務／上一個 App 等） | 否（尚未達標） |
| `grace_countdown` | 所有進程 adj ≥ 900，寬限期計時中 | 倒數結束才可 |
| `would_freeze` | monitor_only 下「此刻會被凍結」 | 否（模擬） |
| `freezing` | 凍結流程進行中（暫態，通常 < 300ms） | — |
| `frozen` | 已由我方凍結並記錄 | 是（維持） |
| `thawing` | 解凍流程進行中（暫態） | — |
| `cooldown` | 剛解凍，等待 `reentry_cooldown_seconds` | 否 |
| `exempt_active` | L5 命中，豁免至 `exempt_until_ts_ms` | 否 |
| `backoff` | 凍結失敗，退避至 `backoff_until_ts_ms` | 到期才可 |
| `blocked_this_boot` | 本次開機不再嘗試（失敗次數超標） | 否 |
| `protected_system` / `protected_core` / `protected_root` / `protected_user` / `protected_vendor` / `protected_self` | 被過濾器永久保護 | 否 |
| `unknown` | 資料不足（例如剛啟動、快取未建立） | 否 |

轉換表（`Event` 為 tick 內的事件，`Guard` 為必須成立條件）：

| # | From | Event | Guard | Action | To |
| --- | --- | --- | --- | --- | --- |
| 1 | `unknown` | SCAN | App 首次出現在索引 | 建立記錄；設 `grace_started_ts_ms=now` | 依下一列判定 |
| 2 | 任意 | SCAN | L1 命中（系統／核心／廠商／self） | 設定 `protection_sources` | `protected_*` |
| 3 | 任意 | SCAN | L2 命中且 `root_inherit==true` | 同上 | `protected_root` |
| 4 | 任意 | SCAN | L3 命中 | 同上 | `protected_user` |
| 5 | `protected_*` | SCAN | 保護來源全部消失（例如使用者移除白名單） | 清空 `protection_sources` | `running_bg`（下一次 tick 重判） |
| 6 | `running_bg` | SCAN | 存在進程 adj < 700 或 top-app | 重置 `grace_started_ts_ms=now` | `foreground` |
| 7 | `foreground` | SCAN | 全部進程 adj ≥ 700 但仍 < 900 | 重置 grace | `running_bg` |
| 8 | `running_bg` | SCAN | 全部進程 adj ≥ 900 | `grace_started_ts_ms = now`（若尚未設定） | `grace_countdown` |
| 9 | `grace_countdown` | SCAN | 任一進程 adj < 900 | 重置 grace | `foreground`／`running_bg` |
| 10 | `grace_countdown` | GRACE_ELAPSED | `now-grace_started >= grace_seconds*1000` 且 L5/L7 通過 | monitor_only：記 `would_freeze`；active：發 FREEZE | `would_freeze`／`freezing` |
| 11 | `grace_countdown` | GRACE_ELAPSED | L5 命中 | `exempt_until = now+exemption_delay` | `exempt_active` |
| 12 | `exempt_active` | SCAN | L5 仍命中 | 延長 `exempt_until` | `exempt_active` |
| 13 | `exempt_active` | EXEMPT_EXPIRED | 豁免到期且 L5 不再命中 | 重置 grace | `grace_countdown` |
| 14 | `freezing` | FREEZE_OK | 引擎回報全部 pid 已凍結且 `frozen.state` 已落盤 | 記 stats、`frozen_ts_ms` | `frozen` |
| 15 | `freezing` | FREEZE_FAIL | 引擎回滾完成 | `fail_count+=1`；`backoff_until = now + backoff(fail_count)` | `backoff`（超標 → `blocked_this_boot`） |
| 16 | `freezing` | PROCSET_CHANGED | 凍結中集合指紋改變（新進程／進程消失） | 回滾、重置 grace | `grace_countdown` |
| 17 | `frozen` | WAKE(t1/t2/t3/user) | 觸發器命中 | 發 UNFREEZE，記 `wake_latency_ms` | `thawing` |
| 18 | `frozen` | SYSTEM_ADOPTED | L7 發現已被系統凍結／已非凍結 | 從 state 移除（不寫 cgroup） | `running_bg` |
| 19 | `thawing` | THAW_OK | 引擎回報解凍（或已非凍結） | 記 stats、`cooldown_until = now+cooldown` | `cooldown` |
| 20 | `thawing` | THAW_FAIL | 重試上限（3 次） | 保留 `frozen` 記錄並 `issues[]`（不得謊報已解凍） | `frozen` |
| 21 | `cooldown` | COOLDOWN_ELAPSED | `now >= cooldown_until` | 重置 grace | `grace_countdown`／`running_bg` |
| 22 | `backoff` | BACKOFF_ELAPSED | `now >= backoff_until` | 重置 grace | `grace_countdown` |
| 23 | 任意 | MODE_PAUSED | 全域切 `paused` | 若 `frozen` → 先解凍 | `running_bg` |
| 24 | 任意 | DISABLED | 偵測到 `disable`／`remove`／shutdown | unfreeze_all | `—`（daemon 結束） |
| 25 | `would_freeze` | SCAN | 任一進程 adj < 900（使用者回來了） | 清 `would_freeze`、重置 grace | `foreground`／`running_bg` |
| 26 | `would_freeze` | MODE_ACTIVE | 使用者切到 `active` 且本 tick 重跑 L1..L7 全通過 | 發 FREEZE | `freezing` |
| 27 | `blocked_this_boot` | RESET_FAILURES | 使用者按「重設失敗計數」 | `fail_count=0`、清 `backoff` | `grace_countdown` |

不變式：
- `frozen` 是我方唯一會寫入 cgroup 的狀態；進入前必須兩次通過 L1..L7（I6）。
- `grace_countdown` 的計時器在任何「非全部 adj≥900」的觀測下立刻歸零（#9）。
- `thawing` 失敗不得回到 `cooldown`（#20），避免狀態與實際不一致被誤判為「已解凍」。
- `blocked_this_boot` 只可被重啟或 UI 的「重設失敗計數」清除。

### 8.3 每輪 tick 的執行順序（固定，不得重排）

```
1. detect_disable_or_remove()          # stat 兩個檔案，命中即 unfreeze_all + exit
2. refresh_configs_if_changed()          # inotify（父目錄）命中才重讀；不可用時每秒 stat 指紋（D32）
3. scan_processes()                    # cgroup v2 目錄優先，/proc 後備
4. update_fsm_all_apps()               # 表 8.2，只產生決策，不做 I/O 凍結
5. process_wake_events()               # 50ms poller 累積的事件，優先處理（解凍永遠優先於凍結）
6. process_freeze_queue()              # 最多 2 個 App/tick（避免長尾阻塞）
7. persist_state_if_dirty()
8. update_heartbeat()
```

- 第 6 步「每個 tick 最多凍結 2 個 App」是延遲預算控制：單次凍結最壞 200ms(binder)+200ms(verify)，2 個即上限 800ms，仍在 tick 內。
- 解凍（第 5 步）不設上限（延遲優先）。
- 若第 6 步超時（> 1500ms），剩餘項目延到下個 tick 並記 `tick_overrun`。

### 8.4 安全模式（safe_mode）進入條件

| 條件 | 檢測點 | 行為 |
| --- | --- | --- |
| `state/boot_guard` 計數 ≥ `max_strikes` | 啟動 | `mode=monitor_only`（強制），`safe_mode_reason="boot_guard"`，UI 提供「重新啟用」 |
| `settings.json` / `whitelist.json` 無 LKG 且解析失敗 | 啟動／reload | 同上，`safe_mode_reason="config_invalid"` |
| probe 顯示 binder freeze 與 cgroup freezer 皆不可用 | 啟動 | `safe_mode_reason="engine_unavailable"`，引擎 `none` |
| watchdog 10s 無 heartbeat | 執行期 | 先 `unfreeze_all(force)`，再 `mode=paused`，`safe_mode_reason="watchdog"`，**不退出**（D6） |
| 同一 App 連續失敗 ≥ `max_failures_per_boot` | 執行期 | 僅該 App `blocked_this_boot`，非全域安全模式 |

---

## 9. 凍結引擎與 Probe

### 9.1 引擎組合與選擇

| 引擎 | 條件 | 說明 |
| --- | --- | --- |
| `cgroup_v2_binder` | cgroup v2 + `cgroup.freeze` 可寫 + `BINDER_FREEZE` 可用 + 自檢 round-trip 通過 | 預設首選 |
| `cgroup_v1_binder` | 無 cgroup v2 freezer，但有 v1 freezer 且 binder freeze 可用 | 次選，僅在 probe 實測通過後啟用 |
| `framework_assist` | 使用者明確選擇 | 本模組不凍結，只設定系統開關＋監控 |
| `sigstop` | 使用者明確啟用且 `ack_risk=true`，且 binder/cgroup 皆不可用時仍可選 | 預設永不自動 |
| `none` | 以上皆不可用 | 強制 `monitor_only` |

### 9.2 凍結流程（`cgroup_v2_binder`）

```
freeze(app):
 0. 若 mode != active → 拒絕（I5）
 1. 重跑 L1..L7（第二次評估）           # 失敗 → 記 filter_changed，回 running_bg
 2. snapshot = pids(uid, sorted) + starttime；F1 = fingerprint(snapshot)
 3. binder = 既有常駐 fd（啟動時 open 一次）；若不可用 → E_ENGINE_UNAVAILABLE
 4. 對每個 pid（升序）：
       ioctl(binder_fd, BINDER_FREEZE, {pid, enable=1, timeout_ms=200})
       - ok(0)             → binder_frozen.push(pid)
       - errno == EAGAIN   → 有未完成交易：rollback_binder()；回 FREEZE_FAIL(binder_pending_txn)
       - errno == EINVAL   → 該 pid 無 binder proc：
                               a) /proc/<pid> 已消失 → 視為 PROC_GONE，忽略此 pid
                               b) 活著且 /proc/<pid>/fd 無 binder → 視為「無 binder 上下文」，視同成功
                               c) 活著且有 binder fd → 異常：rollback、退避（D21）
       - 其他 errno        → rollback_binder()；回 FREEZE_FAIL(binder_ioctl_errno)
 5. 對每個 pid：write("1", /sys/fs/cgroup/uid_<uid>/pid_<pid>/cgroup.freeze)
       - ENOENT（pid_ 目錄消失）→ 該 pid 已死，略過（正常）
       - 其他錯誤 → 記 cgroup_frozen 失敗清單 → rollback_all()
 6. verify：最多 verify_timeout_ms(200ms)，每 10ms 讀 cgroup.events 確認 frozen==1
       - 超時 → rollback_all()；回 FREEZE_FAIL(verify_timeout)
 7. snapshot2 = pids + starttime；F2 = fingerprint(snapshot2)
       - F1 != F2 → rollback_all()；回 FREEZE_FAIL(procs_changed)
 8. FrozenState.upsert(entry) 並原子寫入
       - 寫入失敗 → rollback_all() 並回 FREEZE_FAIL(state_write)（R3：無法持久化即不得凍結）
 9. 記 stats、事件（freeze / engine / elapsed_ms / rss_kb / cpu_ms_before），回 FREEZE_OK

rollback_all()（順序固定，D1 的凍結方向對稱）：
   a. binder unfreeze 所有 binder_frozen（enable=0；失敗只記錄，不中斷）
   b. 對 cgroup_frozen 每個 pid 寫 "0" 到 cgroup.freeze（失敗記 log，不中斷）
   c. 從 FrozenState 移除 entry（若已寫入）
   d. 記 freeze_fail 事件含失敗階段
```

- 引擎介面（第 7 批實作）：
  ```rust
  CgroupV2BinderEngine::freeze(&FreezePlan, rss_kb, cpu_ms_before, persist: &mut dyn FnMut(&FrozenEntry) -> Result<()>) -> Result<FreezeReport>
  CgroupV2BinderEngine::unfreeze(&FrozenEntry) -> Result<UnfreezeReport>
  ```
  回滾順序固定 `binder unfreeze → cgroup thaw`；`unfreeze()` 只有在**所有** pid 都確認
  `frozen=0` 時才回 `Ok`，否則回 `E_CGROUP_VERIFY_TIMEOUT`（呼叫端必須保留 entry）。
- 失敗退避（指數）：`delay = min(base * multiplier^(fail_count-1), max_seconds)`，預設 5s→15s→45s→135s→300s（`multiplier=3`、上限 300s）；`fail_count >= max_failures_per_boot` → `blocked_this_boot`。
  > 契約修正 C1（Phase B 第 2 批）：規格原文的「5s、15s、60s、5min」不是等比數列，實作以 `base`／`multiplier`／`max_seconds` 三個可設定參數為準，文件不再寫死序列。
- 退避計數在「成功凍結一次」或「使用者手動 unfreeze」時歸零。

### 9.3 解凍流程

```
unfreeze(app, reason):
 0. entry = FrozenState.find(pkg)；不存在 → 回 E_NOT_FROZEN（僅清狀態）
 1. 對每個 proc，若 starttime 不符 → 跳過（PID 重用，記 state_mismatch）
 2. 讀 binder info（BINDER_GET_FROZEN_INFO）取得 sync_recv/async_recv（失敗不中斷）
      - errno EINVAL → 該 pid 無 binder proc（正常）
 3. 依 unfreeze_order（預設 binder_first）：
      a. binder unfreeze（BINDER_FREEZE enable=0）—— 失敗記 log，繼續
      b. write("0", cgroup.freeze) —— 同上
 4. verify：100ms 內讀 cgroup.events 期望 frozen==0；失敗重試至 3 次（每次 100ms）
       - 仍失敗 → 保留 entry（不得謊報成功）並回 THAW_FAIL
 5. FrozenState.remove(pkg) → 原子寫入
 6. stats/metrics：`wake_latency_ms = now - trigger_ts_ms`（T1/T2/T3 皆記錄）
 7. 若為 T2 sync_recv → `sync_recv_count += 1`，連續 ≥3 次在 UI 建議加入白名單（不自動）
```

`unfreeze-all --force`（不依賴 daemon）額外規則：
- 先嘗試載入 `frozen.state`；不可讀 → 掃描 cgroup v2 `uid_*/pid_*`，但**只對「有 `state` 記錄」者動作**（I3），因此 state 不可讀時只解凍「有記錄的 pid」，無記錄者一律不碰並在報告中列出。
- 每項失敗不中止，最終輸出完整報告（成功／失敗／略過＋原因），退出碼 0（部分失敗仍回 0，但 `data.failed` 非空且 `ok=true`；若「完全無法載入 state」則 `ok=false`, `E_STATE_CORRUPT`）。

### 9.4 Binder ioctl 規格（請以實機內核標頭核對）

依據 `include/uapi/linux/android/binder.h`（android12-5.10 / android13-5.15 / android14-6.1 / mainline 皆相同）：

```c
struct binder_freeze_info {          // 12 bytes
    __u32 pid; __u32 enable; __u32 timeout_ms;
};
struct binder_frozen_status_info {   // 12 bytes
    __u32 pid;                       // in
    __u32 sync_recv;                 // out: bit0 = 凍結後收到同步交易, bit1 = 凍結期間有新 pending 同步交易
    __u32 async_recv;                // out: 凍結後收到非同步交易
};
#define BINDER_FREEZE           _IOW('b', 14, struct binder_freeze_info)
#define BINDER_GET_FROZEN_INFO  _IOWR('b', 15, struct binder_frozen_status_info)
```

自行計算的等價常數（`_IOC(dir,type,nr,size) = dir<<30 | size<<16 | type<<8 | nr`）：

| 巨集 | dir | size | 常數 | 可信度 |
| --- | --- | --- | --- | --- |
| `BINDER_FREEZE` = `_IOW('b',14,struct binder_freeze_info)` | 1 (WRITE) | 12 | `0x400c620e` | 確定（標頭四處一致） |
| `BINDER_GET_FROZEN_INFO` = `_IOWR('b',15,struct binder_frozen_status_info)` | 3 (READ\|WRITE) | 12 | `0xc00c620f` | 確定 |

補充（重要，來源：`drivers/android/binder.c` 的 `binder_ioctl()`）：
- `BINDER_FREEZE` **不做** `_IOC_SIZE` 檢查（只有 `BINDER_WRITE_READ` 檢查），但 **cmd 數值本身含 size 欄位**，所以 size 用錯（例如 4）會落到 `default: EINVAL`。因此必須用 12。
- `pid` 必須是**目標進程的 tgid**；驅動以 `binder_proc->pid` 比對，找不到回 `EINVAL`。
- `enable=1` 且 `timeout_ms>0`：驅動設定 `is_frozen=1` 後等待 `outstanding_txns` 清空；超時但無 pending 交易仍算成功（回 0）；有 pending 交易則回 `EAGAIN`。
- `enable=0`：清 `sync_recv`/`async_recv`/`is_frozen`，並排入 unfreeze work。
- `BINDER_GET_FROZEN_INFO` 對不存在的 binder proc 回 `EINVAL`（**不代表引擎不支援**，D22）。
- 建議 probe 時同時試 `0x400c620e` 與 legacy 變體 `0x4004620e`（size=4，部分舊/OEM 內核），成功者即採用（D23）。
- 使用方式：`open("/dev/binder" 或 "/dev/binderfs/binder", O_RDWR|O_CLOEXEC)` 後僅發 ioctl，**不需要 mmap**、不需要 `BINDER_VERSION` 協商。若 SELinux 拒絕 open → 記 `selinux_denied` 並停用引擎。

### 9.5 cgroup 路徑探測

```
1. 讀 /proc/self/mountinfo，找 fstype == "cgroup2" 的掛載點（通常 /sys/fs/cgroup）→ CG2_ROOT
2. 檢查 CG2_ROOT/uid_<my_uid>/pid_<mypid>/cgroup.freeze 是否存在（root 用 uid_0/pid_* 可能不存在 → 
   改用「任一 uid_* 目錄下的 pid_* 是否含 cgroup.freeze」判定）
3. 檢查 CG2_ROOT/cgroup.controllers 是否含 "freezer"（v2 的 freezer 為內建，非 controller；此步僅記錄）
4. 無 cgroup2 → 找 fstype == "cgroup" 且 super options 含 "freezer" 的掛載點 → CG1_ROOT
   （路徑樣式 <CG1_ROOT>/uid_<uid>/pid_<pid>/freezer.state；確切層級以實機為準，待驗證）
5. cpuset：同樣由 mountinfo 找 "cpuset" 控制器；v2 為 <CG2_ROOT>/top-app/cgroup.procs
6. 全部結果寫入 ProbeReport，並在 `state/` 快取 24h（或每次啟動重探）
```

寫入前必檢：目標檔存在、可寫（`access(W_OK)`）、`cgroup.events` 可讀。任一不成立 → 不啟用該引擎。

### 9.6 Probe 檢查清單（`itombstoned probe --json`）

| # | 檢查 | 方法 | 失敗含意 |
| --- | --- | --- | --- |
| 1 | Android API / 版本 / 核心 | `getprop ro.build.version.sdk`、`ro.build.version.release`、`uname`（libc） | 決定是否支援（API ≥ 31） |
| 2 | 架構 | `uname().machine` | 非 aarch64 → 拒絕 |
| 3 | SELinux 模式 | `getprop ro.boot.selinux` / 讀 `/sys/fs/selinux/enforce` | Enforcing 下寫 cgroup 可能被拒 → 自檢確認 |
| 4 | cgroup 版本與掛載點 | mountinfo | 無 cgroup2/v1 freezer → 引擎不可用 |
| 5 | `cgroup.freeze` 可寫 | 對**自身**建立測試 cgroup 或對自己 pid 目錄寫（不影響他人） | 權限不足 → 引擎不可用 |
| 6 | binder 裝置 | `/dev/binder`、`/dev/binderfs/binder`、`/dev/hwbinder`（僅記錄，不使用） | 皆不可開 → 引擎不可用 |
| 7 | binder ioctl 支援 | 對**測試子進程**發 freeze/unfreeze，觀察 ENOTTY/EINVAL/ENOSYS | 不支援 → 引擎不可用 |
| 8 | cgroup freeze → `frozen 1` | 測試子進程寫 1 後讀 `cgroup.events` | 讀不到 → 引擎不可用 |
| 9 | 解凍回 `frozen 0` | 反向 | 不成立 → 引擎不可用 |
| 10 | 框架凍結器狀態 | `settings get global cached_apps_freezer`、`device_config get activity_manager_native_boot use_freezer` | 記錄＋衝突提示 |
| 11 | OEM 凍結線索 | `getprop ro.miui.ui.version.name`、`ro.build.version.opporom`、`ro.vivo.os.version`、`ro.build.version.emui`、`persist.sys.` 關鍵字 [待驗證] | 記錄＋提示 |
| 12 | Root 提供者 | 見 9.7 | `root_list_unavailable` |
| 13 | allowlist 可解析 | 魔數/版本/長度校驗 | fail-closed |
| 14 | 套件來源可讀 | `/data/system/packages.list`、`cmd package list packages -s -f -U --user 0` | 不可讀 → 只能 monitor_only |
| 15 | 建議引擎 | 綜合 4~9 | `engine_recommended` |

自檢（第 7~9 項）流程：`fork()` → 子進程 `pause()` → 父進程對子 pid 走完整 freeze/verify/thaw → `kill(SIGKILL)` 子進程 → 記結果。**自檢必須在 `probing` 狀態、且在進入主迴圈前完成**；monitor_only 下也執行（唯讀性質？不，會凍結子進程——但只凍結自己的子進程，可接受，且必須在 `probing` 狀態下進行）。

> `probe --json` 由 CLI 直接執行（不需 daemon），但若 daemon 正在運行則應改為向 daemon 查詢快取結果，避免同時兩個 probe 凍結測試進程。

### 9.7 Root 提供者與管理器偵測（已由舊作 `RootGuard Pro v2.1.6` 實機驗證）

偵測順序（只看「真的裝了」的框架，避免誤判）：

```
1. /data/adb/ksu/ 存在            → KernelSU 家族（ksu / KernelSU-Next / SukiSU Ultra）
   · 由 allowlist 路徑與二進位字串細分 brand
2. /data/adb/ap/ 或 /data/adb/fp/ → APatch ／ FolkPatch
3. /data/adb/magisk/ 或 magisk.db → Magisk
4. 皆無 → None（記 info，L2 不生效）
```

#### 9.7.1 KernelSU 家族：`/data/adb/ksu/.allowlist`

| 偏移 | 大小 | 內容 |
| --- | --- | --- |
| 0 | 4 | magic `0x7f4b5355`（LE，即 `' KSU'`） |
| 4 | 4 | 檔案 version（解析器支援 2..=4，實機為 `4`） |
| 8 + i*E | E | 第 i 筆 `app_profile`；`E = 776`（version<4）或 `784`（version==4） |
| +0 | 4 | entry version（必須等於檔案 version） |
| +4 | 256 | `key`：套件名（NUL 補滿） |
| +260 | 4 | `curr_uid`（i32；`-1` 表示 preserve，不是授權） |
| +264 | 1 | `allow_su`（0/1；其他值視為檔案損壞） |

實機驗證樣本：檔案 27448 bytes = `8 + 35 × 784`（35 筆授權）。與 `kernel/policy/allowlist.c`
的 `FILE_FORMAT_VERSION 4`、`kAppProfileSizePreV4 = 776` 完全吻合。
解析規則：
- 檔案長度必須 `>= 8` 且 `(len-8) % E == 0`，否則 `Err`（**猜測比失敗更危險**）。
- 每筆 `entry version` 必須等於檔案 version；`allow_su > 1` 即 `Err`。
- 只採 `allow_su == 1 && curr_uid >= 0` 的項目。
- 檔案不存在（policy 被關閉）→ 回 `Ok(空集合)`，並在 `issues[]` 標 `root_list_empty`（**不是** `root_list_unavailable`）。

#### 9.7.2 APatch ／ FolkPatch

- 授權清單：`/data/adb/ap/package_config`，**CSV**，第一行是表頭 `pkg,exclude,allow,uid`。
  解析：`len(fields) >= 4`、`fields[2] == "1"` 才算授權；uid 取 `fields[3]`，解析失敗時以
  「套件名 → uid」索引回推；欄位數不足或表頭以外的行壞掉 → 記錯誤但繼續（逐行容錯）。
- 管理器包名：先讀 `/data/adb/ap/manager_package`（FolkPatch 為 `/data/adb/fp/manager_package`），
  這是**權威來源**；讀不到才退回去 `apd`／`fpd` 二進位內的元件字串。

#### 9.7.3 Magisk

```
magisk --sqlite "SELECT uid FROM policies WHERE policy=2 AND (until=0 OR until>strftime('%s','now'))"
（失敗時退回）SELECT uid FROM policies WHERE policy=2
```

- 依序嘗試 `magisk`、`/data/adb/magisk/magisk64`、`/data/adb/magisk/magisk`（絕對路徑、5s timeout）。
- 輸出逐 token 解析：只接受 `uid=<n>` 形式；輸出非空但一筆都解析不出 → `Err`（版本差異，不可當成「沒有授權」）。

#### 9.7.4 管理器包名偵測（防「隱藏／隨機化包名」）

KernelSU／APatch 都允許把管理器改名（隨機包名、暫存管理器）。硬編碼 `me.weishu.kernelsu`
在這種機器上完全失效，因此依下列優先序推導，且**只接受實際安裝的套件**：

1. `/data/adb/ksu/.dynamic_managers`（KernelSU 記錄「允許當管理器」的套件，可能含憑證資訊）
   → 抽出租件名並與 `packages.list` 交集。
2. `/data/adb/ap/manager_package`、`/data/adb/fp/manager_package`（純文字包名）。
3. `ksud`／`apd`／`fpd` 二進位內的管理器元件字串：
   `<pkg>.ui.MainActivity`（Java 元件）或 `L<pkg>/ui/MainActivity;`（JNI descriptor）。
4. FolkPatch 特例：`apd` 內只有一般套件字串（例如 APK 路徑樣板 `me.yuki.folk-*`），
   因此允許「二進位內出現的已安裝套件名」作為最後手段。
5. `/data/adb/itombstone_pro/config/known_managers.txt`（使用者自訂，一行 `"<kind> <package>"`）。
6. Magisk 固定包名 `com.topjohnwu.magisk`。

安全性：步驟 3/4 只在「該框架目錄確實存在」時執行，且結果必須在 `packages.list` 中；
因此偽造同名 App 無法讓自己被當成管理器（反過來說，也無法讓真管理器被排除）。

### 9.8 框架輔助模式（`framework_assist`）
### 9.8 框架輔助模式（`framework_assist`）

- 進入：先 `unfreeze_all(force)`；備份原值到 `state/framework_backup.json`（`settings get global cached_apps_freezer`、`device_config get activity_manager_native_boot use_freezer`）。
- 寫入：`settings put global cached_apps_freezer enabled`、`device_config put activity_manager_native_boot use_freezer true`（需 `cmd device_config`；以 root 執行）。
- 還原：切離此模式或卸載時逐項寫回原值；原值為空 → `settings delete global cached_apps_freezer`。
- 本模式下 `freeze()` 永遠回 `E_ENGINE_UNAVAILABLE`（不得偷偷凍結）。
- 缺點（寫進 UI）：無法逐 App 控制、無法得知凍結延遲、de-bounce 由系統決定。

### 9.9 SIGSTOP 條件（預設關閉）

允許清單（全部成立才可用）：`sigstop.enabled && sigstop.ack_risk`；該 uid 所有進程 `/proc/<pid>/fd` 無 `anon_inode:binder`；`dumpsys activity services` 顯示該 package 無任何 service 元件；該 App 無 `ContentProvider` 對外匯出（由 `cmd package dump` 取得，TTL 300s，取不到即不可用）。
解凍：`SIGCONT`（逐 pid）。guardian 在 SIGSTOP 模式下同樣送 `SIGCONT`。

---

### 9.10 自體保護與 root 管理器保護（防「直接殺死主管理器」）

這一節回答兩個問題：**如何不讓自己被殺**、**如何不把管理器弄死**。

#### 9.10.1 daemon 與 guardian 的自體保護

| 手段 | 實作 | 作用 |
| --- | --- | --- |
| `oom_score_adj = -1000` | 啟動時 `write("/proc/self/oom_score_adj", "-1000")` | lmkd 不會因為記憶體壓力殺掉 daemon；這是「不被殺」的第一道，**但對 SIGKILL 無效**，所以仍需 9.10.2 |
| `flock` 單例 | `run/itombstoned.lock` 上 `LOCK_EX|LOCK_NB`；查詢端用 `LOCK_SH|LOCK_NB` 判存活 | 避免兩個 daemon 互相解凍／凍結 |
| guardian 管道 | 父端只持有寫端且**永不關閉** | 父進程以任何方式死亡（含 SIGKILL）→ 管道 EOF → guardian 救援（五-2） |
| 看門狗 | 主迴圈每 tick 更新 heartbeat（`mono_ms`），監督執行緒 10s 未更新即視為卡死 | 卡死時先 `unfreeze_all(force)`，再進 `safe_mode`（D6） |
| `disable`／`remove` 偵測 | 每 tick `stat` 兩個標記檔 | 使用者停用模組時立刻全數解凍並退出 |
| 不自我暫停 | 任何 FSM 路徑都不得對 `uid==0`／本模組 pid 動作 | 避免「自己把自己凍結」造成永久卡死 |

> 注意：`oom_score_adj=-1000` 對 `guardian` 也必須設定（guardian 是獨立進程，不會繼承父進程的 adj
> 寫入結果以外的狀態）。此值只影響「誰先被 lmkd 殺」，不影響任何其他進程。

#### 9.10.2 永不凍結的清單（依序）

1. `protected_core.json` 的 `core_packages`／`core_prefixes`／`self_packages`。
2. **實際偵測到的 root 管理器**（9.7.4）：`pkg` 命中或 `uid` 命中皆保護；這是 L2 的一部分，但
   即使 `root_inherit=false`（使用者手動解除繼承），管理器本身**仍然不可凍結**（硬保護，
   UI 只顯示、不提供按鈕）。
3. 所有 `uid==0` 進程、`/proc/<pid>/exe` 在 `/data/adb` 下的進程。
4. `EXEMPT_NAMES` 內的核心進程（7.5）。
5. SELinux 屬 root 框架 domain 的進程（7.5）。

#### 9.10.3 為什麼不能只靠套件名

- KernelSU 允許管理員「隨機化包名」，改名後硬編碼清單失效。
- APatch／FolkPatch 的管理器包名也存在 `manager_package`，不同版本／不同 fork 不同名。
- 因此管理器保護必須「動態推導 + 只認實際安裝的套件」（9.7.4 的六道來源 + `packages.list` 交集）。
- 誤判方向必須是「多保護」而不是「少保護」：偵測不到管理器時，寧可把整個 `ksu`／`apatch`
  目錄相關的 uid 全部保護，也不要在 UI 上顯示可凍結。

## 10. IPC 與 CLI 協議

### 10.1 通道

| 項目 | 規格 |
| --- | --- |
| socket | `run/itombstoned.sock`，`AF_UNIX` + `SOCK_STREAM`，權限 0600、目錄 0700、owner root |
| framing | 4 bytes 大端 u32 長度（不含自身）＋ UTF-8 JSON；單幀上限 4 MiB；超過即斷線記 `E_IPC_PROTOCOL` |
| 逾時 | 客戶端 8s（`probe` 30s、`unfreeze_all` 20s）；伺服器讀取 5s |
| 併發 | 每連線一次請求一次回應；同時間最多 4 個工作執行緒 |
| 認證 | `SO_PEERCRED`：uid 必須為 0；`ipc.allow_shell_uid=true` 時 uid 2000 僅可 `status/list_apps/list_protected/events_tail/probe/version`（D13） |
| 排序 | daemon 是唯一寫入者；所有 mutating 指令在 `daemon.handle()` 內序列化執行 |

### 10.2 請求格式

```json
{"schema_version":2,"id":"r-7","cmd":"toggle_whitelist","args":{"package":"com.example.app"},"dry_run":false}
```

| 欄位 | 型別 | 必填 | 說明 |
| --- | --- | --- | --- |
| `schema_version` | int | 是 | 必須 2，否則 `E_SCHEMA_MISMATCH` |
| `id` | string | 是 | 1..64 字元 `[A-Za-z0-9._-]`；回應原樣帶回 |
| `cmd` | string | 是 | 見 10.4 |
| `args` | object | 否 | 指令參數，預設 `{}` |
| `dry_run` | bool | 否 | `true` 時只回報將執行的動作 |

### 10.3 回應格式

成功：

```json
{"ok":true,"schema_version":2,"ts_ms":1765521234567,"id":"r-7","data":{"...":"..."}}
```

失敗：

```json
{"ok":false,"schema_version":2,"ts_ms":1765521234567,"id":"r-7",
 "error":{"code":"E_NOT_FROZEN","message":"該 App 目前不在凍結清單中","detail":{"package":"com.example.app"}}}
```

| 欄位 | 型別 | 說明 |
| --- | --- | --- |
| `ok` | bool | 語意成功（非退出碼） |
| `schema_version` | int | 固定 2 |
| `ts_ms` | u64 | 伺服器回應時間 |
| `id` | string | 回顯；daemon 端解析失敗時為 `""` |
| `data` | object | 成功時必有（可為 `{}`） |
| `error.code` | string | 見第 11 章 |
| `error.message` | string | 繁體中文，可直接顯示給使用者（不做 HTML） |
| `error.detail` | object | 除錯用（`errno`、`path`、`pid`、`stage` 等） |

### 10.4 指令表

| `cmd` | CLI | 需 daemon | 會變更狀態 | `dry_run` | 說明 |
| --- | --- | --- | --- | --- | --- |
| `status` | `status` | 是（否則回 `daemon_down`） | 否 | — | 守護進程與引擎總覽 |
| `list_apps` | `list-apps [--filter all\|frozen\|whitelist]` | 是 | 否 | — | 第三方 App 清單 |
| `list_protected` | `list-protected` | 是 | 否 | — | 唯讀保護名單 |
| `list_processes` | `list-processes [--filter all\|frozen]` | 是 | 否 | — | 扁平進程清單（v3 §6.2，見 10.5.11） |
| `list_whitelist` | `list-whitelist` | 是 | 否 | — | 白名單頁三個區塊（v3 §7.4，見 10.5.12） |
| `toggle_whitelist` | `toggle-whitelist <pkg>` | 是 | 是 | 支援 | 切換使用者白名單 |
| `toggle_root_inherit` | `toggle-root-inherit <pkg> <true\|false>` | 是 | 是 | 支援 | 切換 root 繼承 |
| `set_mode` | `set-mode <active\|monitor_only\|paused>` | 是 | 是 | 支援 | 切換模式 |
| `set_config` | `set-config <key> <value>` | 是 | 是 | 支援 | 扁平 key（6.4） |
| `get_config` | `get-config [key]` | 是 | 否 | — | 取設定（無 key 回全部） |
| `unfreeze` | `unfreeze <pkg>` | 是 | 是 | 支援 | 解凍單一 App |
| `unfreeze_all` | `unfreeze-all [--force]` | 否（`--force` 可離線） | 是 | 支援 | 全數解凍 |
| `events_tail` | `events tail [--lines N]` | 是 | 否 | — | 事件日誌 |
| `probe` | `probe [--deep] --json` | 否（可離線） | 否（deep 會用到測試子進程） | — | 能力探測 |
| `version` | `version` | 否 | 否 | — | 版本資訊 |
| `reset_failures` | `reset-failures [pkg]` | 是 | 是 | 支援 | 清除 `blocked_this_boot` 與退避 |

### 10.5 各指令 `data` 欄位表

#### 10.5.1 `status`

| 欄位 | 型別 | 單位 | 說明 |
| --- | --- | --- | --- |
| `daemon.pid` | u32 | — | daemon pid |
| `daemon.status` | enum | — | `starting`/`running`/`safe_mode`/`shutting_down` |
| `daemon.version` | string | — | 例 `2.0.0` |
| `daemon.started_ts_ms` | u64 | ms | 啟動時間 |
| `daemon.uptime_ms` | u64 | ms | 執行時長 |
| `daemon.mode` | enum | — | `active`/`monitor_only`/`paused` |
| `daemon.safe_mode` | bool | — | 是否安全模式 |
| `daemon.safe_mode_reason` | string? | — | `boot_guard`/`config_invalid`/`engine_unavailable`/`watchdog` |
| `daemon.boot_guard_count` | u32 | 次 | 連續未穩定開機次數 |
| `daemon.watchdog_ok` | bool | — | heartbeat 正常 |
| `daemon.guardian_alive` | bool | — | guardian 進程存在 |
| `daemon.config_error` | string? | — | 最近一次設定錯誤 |
| `engine.kind` | enum | — | 見 5.2 |
| `engine.available` | bool | — | 目前可用 |
| `engine.detail` | object | — | 見 10.5.9 的子集 |
| `frozen.app_count` | u32 | 個 | 凍結中的 App 數 |
| `frozen.proc_count` | u32 | 個 | 凍結中的進程數 |
| `frozen.rss_kb_total` | u64 | KB | **被凍結中的常駐記憶體量**（非節省量） |
| `frozen.entries[]` | object[] | — | `{package, uid, pids[], engine, frozen_since_ts_ms, frozen_duration_ms}` |
| `stats.freeze_count` | u64 | 次 | 累計凍結 |
| `stats.unfreeze_count` | u64 | 次 | 累計解凍 |
| `stats.freeze_fail_count` | u64 | 次 | 累計失敗 |
| `stats.wake_count_total` | u64 | 次 | 累計攔截喚醒 |
| `stats.wake_by_reason` | object | 次 | `{t1_adj_drop,t2_async_recv,t2_sync_recv,t3_top_app,t4_event}` |
| `stats.est_saved_cpu_ms` | u64 | ms | **估計**節省的背景 CPU（24h 視窗，標 `estimation_note`） |
| `stats.estimation_note` | string | — | 說明估計方法與不可靠性 |
| `protection.root_provider` | enum | — | `kernelsu`/`kernelsu_next`/`sukisu`/`apatch`/`folkpatch`/`magisk`/`none` |
| `protection.root_inherit_count` | u32 | 個 | 繼承保護的 App 數 |
| `protection.root_list_unavailable` | bool | — | L2 解析失敗 |
| `protection.root_list_error` | string? | — | 失敗原因 |
| `protection.user_whitelist_count` | u32 | 個 | — |
| `protection.core_protected_count` | u32 | 個 | — |
| `protection.vendor_protected_count` | u32 | 個 | — |
| `issues[]` | object[] | — | `{code, severity, message}`，`severity ∈ info/warn/error` |
| `monitor.would_freeze_count` | u32 | 個 | monitor_only 下的預估 |

範例：

```json
{"ok":true,"schema_version":2,"ts_ms":1765521234567,"id":"r-1",
 "data":{"daemon":{"pid":4321,"status":"running","version":"2.0.0","started_ts_ms":1765510000000,
   "uptime_ms":11234567,"mode":"monitor_only","safe_mode":false,"safe_mode_reason":null,
   "boot_guard_count":0,"watchdog_ok":true,"guardian_alive":true,"config_error":null},
  "engine":{"kind":"cgroup_v2_binder","available":true,"detail":{"binder_dev":"/dev/binder"}},
  "frozen":{"app_count":0,"proc_count":0,"rss_kb_total":0,"entries":[]},
  "stats":{"freeze_count":0,"unfreeze_count":0,"freeze_fail_count":0,"wake_count_total":0,
    "wake_by_reason":{"t1_adj_drop":0,"t2_async_recv":0,"t2_sync_recv":0,"t3_top_app":0,"t4_event":0},
    "est_saved_cpu_ms":0,"estimation_note":"以凍結前 CPU 速率移動平均 × 凍結時長估算，非實測"},
  "protection":{"root_provider":"kernelsu","root_inherit_count":3,"root_list_unavailable":false,
    "root_list_error":null,"user_whitelist_count":5,"core_protected_count":42,"vendor_protected_count":87},
  "issues":[{"code":"oem_freezer_conflict","severity":"warn","message":"偵測到系統快取凍結器已啟用，建議改用框架輔助模式"}],
  "monitor":{"would_freeze_count":12}}}
```

#### 10.5.2 `list_apps`

`data.filter`（string）、`data.total`（u32）、`data.generated_ts_ms`（u64）、`data.entries[]`：

| 欄位 | 型別 | 說明 |
| --- | --- | --- |
| `package` | string | 套件名 |
| `label` | string? | 人類可讀名稱（取不到為 null） |
| `uid` / `user_id` / `app_id` | u32 | 見 5 章 |
| `pids[]` | i32[] | 目前進程（相容欄位；與 `processes[]` 同步） |
| `processes[]` | object[] | 逐進程：`pid`／`process_name`／`oom_score_adj`／`rss_kb`／`frozen`（v3 新增） |
| `process_count` | u32 | 進程數（v3 由 `proc_count` 改名） |
| `state` | enum | 5.1 |
| `state_detail` | object | `{reason?, remaining_ms?, frozen_since_ts_ms?, exempt_reason?, backoff_reason?, failure_count?}` |
| `protection_sources[]` | enum[] | 5.2 |
| `engine` | enum? | 凍結中才有 |
| `frozen_duration_ms` | u64? | 凍結中才有 |
| `grace_remaining_ms` | u64? | `grace_countdown` 才有 |
| `rss_kb_total` | u64 | 目前 RSS 合計 |
| `wake_count_24h` | u32 | 24h 喚醒次數 |
| `sync_recv_count` | u32 | 累計同步交易次數（T2 建議白名單依據） |
| `is_whitelisted` | bool | — |
| `root_inherit` | bool | — |
| `would_freeze` | bool | monitor_only 預估 |

範例：

```json
{"ok":true,"schema_version":2,"ts_ms":1765521234567,"id":"r-2",
 "data":{"filter":"all","total":1,"generated_ts_ms":1765521234567,
  "entries":[{"package":"com.example.app","label":"範例","uid":10234,"user_id":0,"app_id":10234,
    "pids":[12001],"proc_count":1,"state":"grace_countdown",
    "state_detail":{"remaining_ms":6200},"protection_sources":[],"engine":null,
    "frozen_duration_ms":null,"grace_remaining_ms":6200,"rss_kb_total":98765,
    "wake_count_24h":3,"sync_recv_count":1,"is_whitelisted":false,"root_inherit":true,
    "would_freeze":true}]}}
```

`--filter` 語意：`all`＝全部第三方；`frozen`＝`state==frozen`；`whitelist`＝`is_whitelisted==true` 或 `protection_sources` 含 `user_whitelist`/`root_allowlist`。

#### 10.5.3 `list_protected`

`data.counts{core,vendor,dynamic,root_eco,self}`、`data.core[]{package,reason}`、`data.vendor[]{package,matched_prefix}`、`data.dynamic[]{role,package}`、`data.root_eco[]string`、`data.self_packages[]string`、`data.readonly=true`。

#### 10.5.4 `toggle_whitelist`

`data{package, whitelisted_before, whitelisted_after, changed, protection_sources[], dry_run}`；`dry_run=true` 時 `changed` 為「將變更」的預測值，`would_execute=true` 另開欄位 `planned_actions[]`。

#### 10.5.5 `toggle_root_inherit`

`data{package, root_inherit_before, root_inherit_after, changed, warning?}`（`warning` 在設為 `false` 時固定帶入風險說明字串）。

#### 10.5.6 `set_mode` / `set_config`

`set_mode`：`data{mode_before, mode_after, changed, unfrozen_count, probe_required}`。
`set_config`：`data{key, value_before, value_after, changed}`；值以 JSON 原生型別回傳。
`get_config`：`data{settings:{...}}` 或 `data{key, value}`。

#### 10.5.7 `unfreeze` / `unfreeze_all`

`unfreeze`：`data{package, unfrozen, pids[], failed_pids[], elapsed_ms, already_unfrozen?}`。
`unfreeze_all`：`data{requested_apps, requested_pids, succeeded_pids, failed[{package,pid,code,message}], skipped[{package,pid,reason}], elapsed_ms, force, mode_after}`。

範例（`--force`、部分失敗）：

```json
{"ok":true,"schema_version":2,"ts_ms":1765521234567,"id":"r-9",
 "data":{"requested_apps":3,"requested_pids":5,"succeeded_pids":4,
  "failed":[{"package":"com.example.app","pid":12001,"code":"E_CGROUP_WRITE","message":"寫入 cgroup.freeze 失敗"}],
  "skipped":[{"package":"com.example.old","pid":9999,"reason":"starttime_mismatch"}],
  "elapsed_ms":87,"force":true,"mode_after":"paused"}}
```

#### 10.5.8 `events_tail`

`data{count, truncated, lines[]}`，每行：

```json
{"ts_ms":1765521234567,"level":"info","action":"freeze","package":"com.example.app","uid":10234,
 "engine":"cgroup_v2_binder","reason":null,"result":"ok","elapsed_ms":142,
 "wake_latency_ms":null,"frozen_duration_ms":null}
```

`action ∈ freeze|unfreeze|freeze_fail|thaw_fail|wake|scan|config|mode|boot|state_mismatch|adopted_by_system`。

#### 10.5.9 `probe`

| 欄位 | 型別 | 說明 |
| --- | --- | --- |
| `android.api_level` | i32 | `ro.build.version.sdk` |
| `android.release` | string | — |
| `android.kernel_release` | string | `uname -r` |
| `android.arch` | string | `aarch64` |
| `android.selinux_mode` | enum | `enforcing`/`permissive`/`unknown` |
| `cgroup.version` | i32 | 1/2/0（未知） |
| `cgroup.root` | string? | 掛載點 |
| `cgroup.freeze_file` | string? | 例 `cgroup.freeze` |
| `cgroup.freezer_available` | bool | — |
| `cgroup.sample_pid_path` | string? | 實測到的 `uid_X/pid_Y` 樣本 |
| `binder.devices[]` | string[] | 存在的裝置節點 |
| `binder.opened` | string? | 實際開啟者 |
| `binder.freeze_ioctl` | u32 | 實際採用的常數（十進位） |
| `binder.get_info_ioctl` | u32 | 同上 |
| `binder.freeze_supported` | enum | `yes`/`no`/`unknown` |
| `binder.get_info_supported` | enum | 同上 |
| `binder.errno_probe` | object | `{freeze, get_info}` 的原始 errno |
| `framework_freezer.settings_value` | string? | `cached_apps_freezer` |
| `framework_freezer.device_config_value` | string? | `use_freezer` |
| `framework_freezer.enabled_guess` | bool | — |
| `framework_freezer.conflict_risk` | enum | `none`/`low`/`high`/`unknown` |
| `oem.hints[]` | string[] | 命中的 OEM 線索 |
| `root.provider` | enum | 5.2 |
| `root.allowlist_path` | string? | — |
| `root.allowlist_magic_ok` | bool | — |
| `root.allowlist_version` | i32? | — |
| `root.entries_parsed` | u32 | — |
| `root.error` | string? | — |
| `self_test.performed` | bool | — |
| `self_test.freeze_thaw_roundtrip` | bool | — |
| `self_test.steps[]` | object[] | `{step, ok, detail}` |
| `verdict.engine_recommended` | enum | 5.2 |
| `verdict.sigstop_allowed` | bool | — |
| `verdict.monitor_only_forced` | bool | — |
| `verdict.reasons[]` | string[] | 人類可讀原因 |

#### 10.5.10 `version`

`data{name,version,version_code,build_target,git_sha?,daemon_schema_version,rules_version}`。

#### 10.5.11 `list_processes`（v3 §6.2）

`data{filter, total, generated_ts_ms, entries[]}`，`entries[]` 每筆：

| 欄位 | 型別 | 說明 |
| --- | --- | --- |
| `package` | string | 所屬套件 |
| `uid` | u32 | — |
| `pid` | i32 | — |
| `process_name` | string | 完整進程名（`pkg` 或 `pkg:suffix`） |
| `oom_score_adj` | i32 | −1000..1000 |
| `rss_kb` | u64 | KB |
| `frozen` | bool | 是否被我方凍結 |

- `--filter all`：所有第三方進程；`frozen`：只列 `frozen=true`。
- 系統應用／系統 UID／isolated 一律不出現（後端已過濾，前端不得自行加回）。
- 依 `uid, pid` 升序排序，確保前端差異比對穩定。

範例：

```json
{"ok":true,"schema_version":2,"ts_ms":1765521234567,"id":"r-p1",
 "data":{"filter":"all","total":2,"generated_ts_ms":1765521234567,
  "entries":[{"package":"com.example.app","uid":10234,"pid":12001,
    "process_name":"com.example.app","oom_score_adj":950,"rss_kb":98765,"frozen":true},
   {"package":"com.example.app","uid":10234,"pid":12002,
    "process_name":"com.example.app:push","oom_score_adj":950,"rss_kb":5120,"frozen":true}]}}
```

#### 10.5.12 `list_whitelist`（v3 §7.4 白名單頁）

`data{custom[], root_inherit[], extra_protect{packages[],uids[]}, vendor_waived[], counts{}}`：

| 區塊 | 每筆欄位 | 說明 |
| --- | --- | --- |
| `custom[]` | `package`、`installed`(bool)、`note`、`source` (`user`/`extra_package`) | 自訂白名單（藍色標籤）；`installed=false` 顯示為灰色可移除 |
| `root_inherit[]` | `package`、`uid`、`installed`、`inherit`(bool)、`waived`(bool) | Root 繼承（綠色標籤）；`waived=true` 表示已解除繼承 |
| `extra_protect` | 同 `whitelist.json` | 額外保護（UI 以唯讀標籤呈現） |
| `counts` | `custom`、`root_inherit`、`uninstalled`、`uid_only` | `uid_only`＝只拿得到 uid、無法對應套件的授權數量（UI 顯示「另有 N 筆 uid 授權」） |

範例：

```json
{"ok":true,"schema_version":2,"ts_ms":1765521234567,"id":"r-w1",
 "data":{"custom":[{"package":"jp.naver.line.android","installed":true,"note":"","source":"user"}],
  "root_inherit":[{"package":"com.example.rooted","uid":10235,"installed":true,"inherit":true,"waived":false}],
  "extra_protect":{"packages":["com.example.bank"],"uids":[]},
  "vendor_waived":[],"counts":{"custom":1,"root_inherit":1,"uninstalled":0,"uid_only":0}}}
```

### 10.6 CLI 通用行為

| 項目 | 規格 |
| --- | --- |
| 輸出 | stdout 一律是單一 JSON 物件（成功或失敗），**不含**額外文字；`--pretty` 才縮排 |
| 日誌 | stderr，僅在 `--verbose` 時輸出追蹤訊息 |
| 參數校驗 | 套件名 `^[A-Za-z0-9_.]+$`（長度 1..128）；枚舉白名單；數值範圍；shell 跳脫只在必要時（`probe`/`framework_assist` 的 `getprop`、`settings` 呼叫）使用固定模板 + 單引號跳脫 |
| daemon 未運行 | `status`→`E_DAEMON_DOWN`；`probe`/`version`/`unfreeze-all --force` 可離線；其餘回 `E_DAEMON_DOWN`（退出碼 3） |
| `dry-run` | `itombstoned dry-run <cmd> ...` 等價於 `{"dry_run":true}`；輸出 `data.planned_actions[]`：`{action, package, pids[], engine, blocked_by, would_execute}` |

### 10.7 退出碼

| 碼 | 意義 |
| --- | --- |
| 0 | 成功（含「部分項目失敗但整體完成」，詳見 `data.failed`） |
| 1 | 未預期的內部錯誤（`E_INTERNAL`） |
| 2 | 參數錯誤（`E_USAGE`／`E_CONFIG_*`／`E_SCHEMA_*`） |
| 3 | daemon 未運行（`E_DAEMON_DOWN`） |
| 4 | 平台不支援（`E_PLATFORM_UNSUPPORTED`／`E_ENGINE_UNAVAILABLE`） |
| 5 | 操作失敗（其他 `E_*`） |

---

## 11. 錯誤碼表

`error.code` 一律是 `E_` 開頭的大寫蛇形字串；`error.message` 是可直接顯示的繁體中文；`error.detail` 為物件（可空）。

| code | 退出碼 | 觸發情境 | `detail` 常見鍵 |
| --- | --- | --- | --- |
| `E_USAGE` | 2 | CLI 參數數量／格式錯誤 | `usage` |
| `E_SCHEMA_MISMATCH` | 2 | 請求 `schema_version != 2` | `expected`,`got` |
| `E_JSON_PARSE` | 2 | 請求／設定檔 JSON 解析失敗 | `path`,`line` |
| `E_IPC_PROTOCOL` | 5 | 幀長度非法、超過 4 MiB、非 UTF-8 | `len`,`limit` |
| `E_IPC_AUTH` | 5 | `SO_PEERCRED` 的 uid 不符 | `peer_uid` |
| `E_IPC_TIMEOUT` | 5 | 客戶端等待回應逾時 | `timeout_ms` |
| `E_DAEMON_DOWN` | 3 | 需要 daemon 但 socket 不存在／拒絕連線 | `socket` |
| `E_DAEMON_ALREADY_RUNNING` | 5 | 單例鎖已被持有 | `pid` |
| `E_PLATFORM_UNSUPPORTED` | 4 | 非 aarch64／API < 31／缺 cgroup | `arch`,`api_level` |
| `E_ENGINE_UNAVAILABLE` | 4 | 引擎不可用（binder freeze 或 cgroup 缺失／模式為 framework_assist 卻要求凍結） | `engine`,`reason` |
| `E_BINDER_OPEN` | 5 | 開啟 `/dev/binder` 失敗 | `path`,`errno` |
| `E_BINDER_IOCTL` | 5 | `BINDER_FREEZE` 回非預期 errno | `pid`,`errno`,`stage` |
| `E_BINDER_PENDING_TXN` | 5 | `BINDER_FREEZE` 回 `EAGAIN`（有未完成同步交易） | `pid`,`timeout_ms` |
| `E_BINDER_NO_PROC` | 5 | `BINDER_GET_FROZEN_INFO` 回 `EINVAL`（該 pid 無 binder proc） | `pid` |
| `E_CGROUP_NOT_FOUND` | 5 | 找不到 `uid_X/pid_Y/cgroup.freeze` | `path` |
| `E_CGROUP_WRITE` | 5 | 寫入 `cgroup.freeze` 失敗（含 EACCES/EROFS） | `path`,`errno` |
| `E_CGROUP_VERIFY_TIMEOUT` | 5 | 在 `verify_timeout_ms` 內未觀察到 `frozen` 值變化 | `pid`,`expected`,`timeout_ms` |
| `E_PROC_GONE` | 5 | 目標進程在流程中消失（**通常在內部視為正常**，只在指令層回報） | `pid` |
| `E_PROCSET_CHANGED` | 5 | 凍結中進程集合指紋改變 | `fingerprint_before`,`fingerprint_after` |
| `E_STATE_WRITE` | 5 | `frozen.state` 原子寫入失敗（此時必須已回滾） | `path`,`errno` |
| `E_STATE_CORRUPT` | 5 | `frozen.state` 無法解析且無法安全略過 | `path` |
| `E_NOT_FOUND` | 5 | 套件／uid／pid 不存在 | `package` |
| `E_NOT_FROZEN` | 5 | 對未凍結的 App 執行 `unfreeze` | `package` |
| `E_PROTECTED` | 5 | 對受保護 App 要求凍結（UI 不應發出此請求） | `package`,`layer` |
| `E_MODE_REJECTED` | 5 | 模式切換被拒（例如 probe 未通過卻切 `active`；`paused` 中有凍結項未清） | `from`,`to`,`reason` |
| `E_SIGSTOP_NEED_ACK` | 5 | 未完成風險確認 | `key` |
| `E_CONFIG_INVALID` | 2 | 設定檔結構／schema_version 錯誤 | `path`,`field` |
| `E_CONFIG_UNKNOWN_KEY` | 2 | `set-config` 的 key 不在 6.4 表 | `key` |
| `E_CONFIG_RANGE` | 2 | 值超出合法範圍／型別錯誤 | `key`,`min`,`max`,`got` |
| `E_CONFIG_IO` | 5 | 設定檔讀寫失敗 | `path`,`errno` |
| `E_ROOT_LIST_UNAVAILABLE` | 5 | L2 root 清單不可解析（fail-closed） | `provider`,`reason` |
| `E_PKG_CACHE_STALE` | 5 | 套件索引重建中／不可用 | `age_ms` |
| `E_L5_UNAVAILABLE` | 5 | L5 快照過期且需要它才能決策 | `stale_ms` |
| `E_SAFE_MODE` | 5 | 安全模式下拒絕變更性操作 | `reason` |
| `E_BUSY` | 5 | 同一 App 的狀態轉換進行中 | `package`,`state` |
| `E_TIMEOUT` | 5 | 一般逾時（外部指令） | `op`,`timeout_ms` |
| `E_IO` | 5 | 一般 I/O 失敗（開啟／讀寫／stat／inotify） | `stage`,`path`,`errno` |
| `E_FILE_TOO_LARGE` | 5 | 檔案超過讀取上限（`/proc`、`dumpsys` 轉存、設定檔） | `path`,`limit` |
| `E_INTERNAL` | 1 | 未預期錯誤（含 catch_unwind 捕捉到的 panic） | `panic` |

> 註：錯誤碼字串允許數字（`E_L5_UNAVAILABLE`、`E_IO`），但一律大寫蛇形、以 `E_` 開頭。

對應關係：`ok:false` 的 `error.code` 決定退出碼（上表）；`ok:true` 但含部分失敗時退出碼 0，呼叫端需檢查 `data.failed`。

---

## 12. 日誌、事件與統計

### 12.1 檔案日誌格式

```
<ts_ms> <level> <module> <message> [| <json detail>]
例：1765521234567 INFO freezer freeze_ok package=com.example.app pids=1 elapsed_ms=142 | {"engine":"cgroup_v2_binder","rss_kb":98765}
```

- `level ∈ ERROR|WARN|INFO|DEBUG`；`module ∈ daemon|ipc|filter|freezer|watch|pkg|root|state|config|probe|guardian|stats`。
- 環形：單檔 > `log.max_bytes` → `itombstoned.log.1`（舊 `.1`→`.2`，`.2` 刪除），最多 `max_files` 份。
- 不記錄任何使用者私密資料（只記套件名、uid、pid、errno）。

### 12.2 事件環（`events tail` 的來源）

- 記憶體環形 500 筆（重啟清空）；每筆同時寫入檔案日誌（INFO）。
- 每筆欄位見 10.5.8；`action` 列舉固定，不得自創（新增需改契約）。

### 12.3 `stats.json` 完整 schema

| 路徑 | 型別 | 單位 | 說明 |
| --- | --- | --- | --- |
| `totals.freeze_count` | u64 | 次 | 成功凍結 |
| `totals.unfreeze_count` | u64 | 次 | 成功解凍 |
| `totals.freeze_fail_count` | u64 | 次 | 凍結失敗（回滾） |
| `totals.wake_count` | u64 | 次 | 攔截喚醒（T1/T2/T3/T4） |
| `wake_by_reason.*` | u64 | 次 | 五個原因分桶 |
| `per_app.<pkg>.freeze_count` | u64 | 次 | — |
| `per_app.<pkg>.wake_count_total` | u64 | 次 | — |
| `per_app.<pkg>.wake_count_24h` | u32 | 次 | 24h 滾動窗 |
| `per_app.<pkg>.sync_recv_count` | u64 | 次 | T2 同步交易累計（建議白名單依據） |
| `per_app.<pkg>.async_recv_count` | u64 | 次 | T2 非同步交易累計 |
| `per_app.<pkg>.last_freeze_ts_ms` | u64? | ms | — |
| `per_app.<pkg>.last_wake_ts_ms` | u64? | ms | — |
| `per_app.<pkg>.last_wake_reason` | enum? | — | 5.2 `WakeReason` |
| `per_app.<pkg>.cpu_rate_milli_pct` | u32 | ‰% | 凍結前 CPU 速率移動平均（EMA，每 10s 更新一次） |
| `cpu_estimate.window_ms` | u64 | ms | 固定 86400000 |
| `cpu_estimate.est_saved_cpu_ms` | u64 | ms | Σ(min(凍結時長, 視窗) × cpu_rate) |
| `per_app` 上限 | 500 | 筆 | 超過丟棄最久未更新的 |
| 落盤 | 60s | — | `stats.flush_interval_ms`；原子替換 |

> `est_saved_cpu_ms` 是**估計**：CPU 時間不會「被節省」，只是「該 App 在被凍結期間沒有機會使用 CPU」。UI 文案固定使用「估計避免的背景 CPU 時間」。

---

## 13. 內核／系統介面對照表

可信度定義：`確定`＝有權威原始碼／標頭直接佐證且跨版本一致；`常見`＝主流 ROM 普遍如此，但可能有版本差異；`待驗證`＝名稱、路徑或格式我不確定，必須 probe 或以失敗降級處理。

| # | 介面 | 位置／數值 | 可信度 | 依據與備註 |
| --- | --- | --- | --- | --- |
| 1 | `BINDER_FREEZE` | `_IOW('b',14,struct binder_freeze_info)` = `0x400c620e`，struct 12B | 確定 | `include/uapi/linux/android/binder.h`（5.10/5.15/6.1/mainline 一致）；`binder.c` 以 `copy_from_user(sizeof(info))` 讀取 |
| 2 | `BINDER_GET_FROZEN_INFO` | `_IOWR('b',15,struct binder_frozen_status_info)` = `0xc00c620f`，struct 12B | 確定 | 同上 |
| 3 | `BINDER_FREEZE` 錯誤語意 | `EAGAIN`=有 pending 同步交易；`EINVAL`=找不到 binder_proc | 確定 | `binder.c: binder_ioctl_freeze()`／`binder_ioctl()` |
| 4 | 凍結順序 | 先 binder freeze → 後 cgroup freeze | 確定 | `CachedAppOptimizer.freezeProcess()`（註解明寫 flush pending transactions） |
| 5 | 解凍順序 | 先 `BINDER_GET_FROZEN_INFO` → binder unfreeze → cgroup thaw | 確定 | `CachedAppOptimizer.unfreezeAppInternalLSP()`；**與規格原文相反**（D1） |
| 6 | cgroup v2 路徑樣式 | `<root>/uid_<uid>/pid_<pid>/`，root 通常 `/sys/fs/cgroup` | 確定（樣式）／常見（root 位置） | `platform_system_core/libprocessgroup/processgroup.cpp`：`ConvertUidPidToPath` = `%s/uid_%d/pid_%d` |
| 7 | `cgroup.freeze` | 內容 `0`/`1`，寫入後非同步生效 | 確定 | cgroup v2 內核文件；framework 經 `SetProcessProfiles(uid,pid,{"Frozen"})` 最終寫此檔 |
| 8 | `cgroup.events` | `frozen 1` / `frozen 0` 文字行 | 確定 | cgroup v2 內核文件 |
| 9 | `oom_score_adj` | `/proc/<pid>/oom_score_adj`，-1000..1000 | 確定 | 內核 procfs |
| 10 | Android ADJ 常數 | `CACHED_APP_MIN_ADJ=900`、`CACHED_APP_MAX_ADJ=999`、`PREVIOUS_APP_ADJ=700`、`HOME_APP_ADJ=600`、`SERVICE_ADJ=500`、`PERCEPTIBLE_APP_ADJ=200`、`VISIBLE_APP_ADJ=100`、`FOREGROUND_APP_ADJ=0`、`PERSISTENT_PROC_ADJ=-800`、`SYSTEM_ADJ=-900`、`UNKNOWN_ADJ=1001` | 常見 | `frameworks/base/.../ProcessList.java`；OEM 可能微調，但 900 門檻穩定 |
| 11 | `packages.list` | `/data/system/packages.list`，每行 `pkg uid debuggable dataDir seinfo …`（空白分隔） | 常見 | 欄位數隨版本變動 → 只取前 3 欄 |
| 12 | `packages.xml` | `/data/system/packages.xml`，Android 12+ 多為 ABX 二進位 | 常見 | **禁止解析**（規格明令） |
| 13 | 系統套件列舉 | `cmd package list packages -s -f -U --user <id>` | 常見 | `-s` 系統、`-f` APK 路徑、`-U` UID；`pm list packages` 為別名 |
| 14 | 框架凍結器開關 | `settings global cached_apps_freezer`（`enabled`/`disabled`/空） | 確定 | `CachedAppOptimizer.updateUseFreezer()` |
| 15 | 框架凍結器 DeviceConfig | `device_config activity_manager_native_boot use_freezer`（namespace `activity_manager_native_boot`） | 確定 | 同上（`KEY_USE_FREEZER="use_freezer"`） |
| 16 | 設定 DeviceConfig | `cmd device_config put activity_manager_native_boot use_freezer true` | 常見 | `cmd device_config` 為標準工具；權限需 root/shell |
| 17 | KernelSU allowlist | `/data/adb/ksu/.allowlist`：magic `0x7f4b5355`、u32 version(2..4)、entry `app_profile`（v4=784B、pre-v4=776B；entry version@0、`key[256]@4`、`curr_uid@260`、`allow_su@264`） | 確定 | ①uapi 標頭 ②`allowlist.c` ③**實機檔案 `27448 = 8 + 35×784`** 三處吻合（舊作 RootGuard 已驗證） |
| 18 | KernelSU-Next／SukiSU 格式 | 與 KernelSU 同路徑；若擴充 profile 則 version > 4 | 常見 | 舊作同一套解析器在 SukiSU Ultra 可運作；version/長度不符 → `root_list_unavailable`（fail-closed） |
| 19 | APatch／FolkPatch | `/data/adb/ap/package_config`：CSV，表頭 `pkg,exclude,allow,uid`，`allow=="1"` 即授權；管理器包名在 `/data/adb/ap/manager_package`（FolkPatch：`/data/adb/fp/…`） | 確定 | 舊作實機驗證；逐行容錯、整體不完整即 fail-closed |
| 20 | Magisk policies | `magisk --sqlite "SELECT uid FROM policies WHERE policy=2 AND (until=0 OR until>strftime('%s','now'))"`，輸出逐 token 取 `uid=<n>` | 常見 | `policy=2` 為 allow；`until` 支援到期時間；輸出非空卻解析不出 → `Err`（不可當成「無授權」） |
| 21 | Root 管理員套件名 | **不硬編碼**：由 `.dynamic_managers`／`manager_package`／`ksud|apd|fpd` 二進位元件字串推導；硬編碼清單（`me.weishu.kernelsu`、`com.rifsxd.ksunext`、`com.sukisu.*`、`me.bmax.apatch`、`me.yuki.folk`、`com.topjohnwu.magisk`）只作提示 | 確定 | 舊作實測：隱藏包名的管理器只能靠二進位字串偵測（D33／9.7.4） |
| 22 | 預設 IME | `settings get secure default_input_method`、`enabled_input_methods` | 常見 | 值為 `pkg/cls` 形式，取 `/` 前段 |
| 23 | role holders | `cmd role get-role-holders android.app.role.{HOME,DIALER,SMS,CONTACTS}` | 常見 | 部分 ROM 可能缺 role 服務 → 失敗降級 |
| 24 | 預設桌面 | `cmd shortcut get-default-launcher` | 待驗證 | 失敗 → 改用 role HOME + `dumpsys wallpaper` |
| 25 | top-app cpuset（v1） | `/dev/cpuset/top-app/cgroup.procs` | 待驗證 | 由 mountinfo 探測；Android 12+ 多為 v2 |
| 26 | top-app cpuset（v2） | `<cg2root>/top-app/cgroup.procs` | 待驗證 | 同上 |
| 27 | cgroup v1 freezer | `<freezer_mount>/uid_<uid>/pid_<pid>/freezer.state`，值 `FROZEN`/`THAWED`/`FREEZING` | 待驗證 | 舊 Android 才有；層級依 ROM 而異 |
| 28 | OEM 凍結機制 | 小米 Millet／Greeze、OPLUS Hans、vivo 等專有實作 | 待驗證 | 只做 `getprop` 線索偵測與提示，不嘗試控制 |
| 29 | `SO_PEERCRED` | `getsockopt(SOL_SOCKET, SO_PEERCRED, struct ucred)` | 確定 | Linux/POSIX |
| 30 | 進程 starttime | `/proc/<pid>/stat` 第 22 欄（clock ticks since boot） | 確定 | procfs；注意 `comm` 可能含空格 → 解析時以最後一個 `)` 定位 |
| 31 | boot id | `/proc/sys/kernel/random/boot_id`（UUID 文字） | 確定 | 用於跨開機狀態失效 |
| 32 | RSS | `/proc/<pid>/status` 的 `VmRSS:`（kB） | 確定 | 不用 `statm`（頁數需換算，D19） |
| 33 | CPU 時間 | `/proc/<pid>/stat` 第 14/15 欄（utime/stime，clock ticks） | 確定 | 乘 `1000/USER_HZ`（`sysconf(_SC_CLK_TCK)`） |
| 34 | `dumpsys` 輸出格式 | `dumpsys audio` / `media_session` / `power` / `activity services` / `telephony.registry` / `window windows` / `device_policy` | 待驗證 | 格式跨版本差異大 → 解析器必須「找不到就當不可用」 |
| 35 | SELinux 對 cgroup 寫入 | root（KernelSU su domain）寫 `cgroup.freeze` 是否被拒 | 待驗證 | 以 probe 自檢實測；被拒 → 引擎不可用（`selinux_denied`） |
| 36 | KsuWebUI `ksu.exec` | `window.ksu.exec(cmd: string, options: object|string, callbackName: string)`，callback `(errno, stdout, stderr)` | 待驗證 | 各版本簽名可能不同 → 前端需 feature detection + 模擬模式 |
| 37 | KsuWebUI 套件 API | `ksu.listPackages`、`ksu.getPackagesInfo`、`ksu://icon/<pkg>` | 待驗證 | 不可用即降級為純文字包名 |
| 38 | `cmd package dump <pkg>` | 用於「是否有 service／provider」判定 | 待驗證 | 僅 SIGSTOP 模式需要；失敗即該 App 不適用 SIGSTOP |
| 39 | `/data/adb/ksu/.dynamic_managers` | 記錄可當管理器的套件（含憑證資訊） | 常見 | 舊作實機驗證；只取「已安裝」的套件名 |
| 40 | `/data/adb/ap/manager_package`、`/data/adb/fp/manager_package` | 純文字管理器包名（權威來源） | 常見 | 舊作實機驗證（APatch／FolkPatch） |
| 41 | `ksud`／`apd`／`fpd` 二進位內的 `<pkg>.ui.MainActivity`、`L<pkg>/ui/MainActivity;` | 管理器元件字串 | 常見 | 舊作以字串掃描＋`packages.list` 交集實作；對隱藏包名的管理器有效 |
| 42 | `PR_SET_PDEATHSIG` / `oom_score_adj = -1000`（對 `/proc/self/oom_score_adj` 寫入） | daemon 自體保護 | 確定 | 舊作實測可行；只影響自己的 daemon/guardian，不動別人 |
| 43 | SELinux domain 判定 | `/proc/<pid>/attr/current` 以 `u:r:ksu:`／`u:r:su:`／`u:r:magisk:` 開頭 | 常見 | 舊作實機驗證：root 框架交派的 su 進程不可凍結／不可殺 |
| 44 | `inotify` 監視**父目錄** | `IN_CLOSE_WRITE|IN_MOVED_TO|IN_CREATE` 於 `/data/system`、`config/` 等 | 確定 | 舊作已踩坑：watch 掛在檔案上，Android 以 rename 更新後即失效 |

---

## 14. 前端契約摘要（供 Phase C）

### 14.1 橋接層（`js/core.js`）

```js
// 唯一允許的後端呼叫方式
async function execCmd(argv) -> { ok: boolean, data?: object, error?: {code, message, detail} }

// 實作約定：
// 1. 命令模板固定：BIN = '/data/adb/modules/itombstone_pro/bin/itombstoned'
//    cmd = [BIN, ...argv].map(shellQuote).join(' ')
// 2. shellQuote: 以單引號包住，內部 ' 轉義為 '\''；argv 元素必須先通過前端白名單校驗
//    （package: ^[A-Za-z0-9_.]+$；mode/config key/數值：列舉與範圍）
// 3. window.ksu.exec(cmd, { cwd: '/' }, callbackName)；
//    callbackName = '__itomb_cb_' + (++seq) + '_' + Date.now()，完成後 delete window[callbackName]
// 4. 逾時 8000ms（probe 30000ms、unfreeze-all 20000ms）→ reject({code:'E_IPC_TIMEOUT'})
// 5. JSON.parse 包 try/catch → {code:'E_JSON_PARSE'}
// 6. errno !== 0 且無 JSON → {code:'E_IPC_PROTOCOL', detail:{errno, stderr}}
// 7. typeof window.ksu === 'undefined' → 模擬模式（MOCK_DB），所有指令回傳內建假資料
```

### 14.2 三頁版面與資料依賴（v3 §7.4）

底部膠囊導覽列共 **3 頁**：`process`（進程，預設首頁）／`whitelist`（白名單）／`settings`（設定）。每頁頂部固定一條迷你狀態列（模式／引擎／已凍結 App 數／警示橫幅）。

| 分頁 | 指令 | 主要欄位 | 輪詢 |
| --- | --- | --- | --- |
| 進程 `process`（預設） | `list_apps --filter <x>`（2s）／切到扁平視圖時改用 `list_processes --filter <x>`（2s）＋`status`（3s，只取迷你列） | `entries[]`（含 `processes[]`）、`frozen.*`、`daemon.*` | 1~2s（可見時） |
| 白名單 `whitelist` | `list_whitelist`（進入頁面＋每次變更後）＋`list_apps`（新增白名單的候選清單） | 見 10.5.12 | 不快取輪詢；變更後重抓 |
| 設定 `settings` | `get_config`（進入頁面一次）、`list_protected`（收合區塊，展開時抓一次）、`probe`（按鈕觸發）、`events_tail`（診斷） | `settings`／`probe.data`／`list_protected` | 不快取輪詢 |

進程頁的兩個檢視（v3）：
1. **依 App 分組**（預設）：`list_apps` 的一列 = 一個 App；點擊展開 `processes[]`（PID／進程名／adj／RSS／是否凍結）。
2. **扁平進程視圖**：`list_processes`；可依 PID／記憶體／狀態排序。

狀態標籤與顏色（對應 `state`）：冰藍 `frozen`、橘 `grace_countdown`（附剩餘秒數）、灰 `running_bg`、綠 `foreground`、紫 `exempt_active`（附原因）、紅 `backoff`；`monitor_only` 下 `would_freeze` 顯示「模擬：將被凍結」，**不得**顯示成已凍結。

- `document.hidden === true` 時**停止所有輪詢**，`visibilitychange` 恢復時立即抓一次。
- 寫入類操作：按鈕立即 `disabled`、顯示處理中；成功後**不假設結果**，重抓一次對應清單。
- 清單項目 > 100 時使用虛擬捲動（固定行高）或分頁 50 筆。

### 14.3 i18n key（頂層，`js/i18n.js`）

`nav.process`、`nav.whitelist`、`nav.settings`、`process.title`、`process.view_grouped`、`process.view_flat`、`process.search`、`process.filter_all`、`process.filter_frozen`、`process.filter_grace`、`process.filter_bg`、`process.filter_fg`、`process.tag_frozen`、`process.tag_grace`、`process.tag_bg`、`process.tag_fg`、`process.tag_exempt`、`process.tag_backoff`、`process.tag_monitor_preview`、`process.proc_pid`、`process.proc_name`、`process.proc_adj`、`process.proc_rss`、`process.proc_frozen`、`process.add_whitelist`、`process.unfreeze`、`process.empty`、`whitelist.add_title`、`whitelist.search_installed`、`whitelist.manual_input`、`whitelist.not_installed_confirm`、`whitelist.suggest_wizard`、`whitelist.custom_section`、`whitelist.root_section`、`whitelist.uninstalled_section`、`whitelist.remove`、`whitelist.removed_undo`、`whitelist.release_inherit`、`whitelist.total`、`whitelist.empty`、`settings.about`、`settings.author`、`settings.version`、`settings.language`、`settings.mode`、`settings.grace_seconds`、`settings.smart_exemption`、`settings.screen_policy`、`settings.engine`、`settings.sigstop`、`settings.appearance`、`settings.shield`、`settings.diagnostics`、`settings.copy_probe`、`settings.export_config`、`settings.import_config`、`settings.emergency_unfreeze`、`about.unset`、`overview.daemon_status`、`overview.engine`、`overview.mode`、`overview.frozen_apps`、`overview.frozen_rss`、`overview.est_cpu`、`overview.wake_total`、`overview.wake_breakdown`、`overview.timeline`、`overview.unfreeze_all`、`overview.monitor_preview`、`apps.search`、`apps.filter_all`、`apps.filter_frozen`、`apps.filter_grace`、`apps.filter_whitelist`、`apps.filter_backoff`、`apps.tag_root_inherit`、`apps.tag_user_whitelist`、`apps.tag_vendor`、`apps.tag_frozen`、`apps.tag_exempt`、`apps.add_whitelist`、`apps.remove_whitelist`、`apps.release_root_inherit`、`apps.suggest_whitelist`、`apps.suggest_reason`、`shield.title`、`shield.core`、`shield.vendor`、`shield.dynamic`、`shield.root_eco`、`shield.readonly`、`settings.grace_seconds`、`settings.smart_exemption`、`settings.screen_policy`、`settings.engine`、`settings.sigstop`、`settings.mode`、`settings.diagnostics`、`settings.copy_probe`、`settings.export_config`、`settings.import_config`、`settings.emergency_unfreeze`、`common.confirm`、`common.cancel`、`common.processing`、`common.success`、`common.failed`、`common.risk_ack`、`banner.root_list_unavailable`、`banner.oem_conflict`、`banner.safe_mode`、`banner.config_invalid`、`banner.monitor_only_hint`。

> 三語（`zh-TW` 預設、`zh-CN` 完整簡體、`en`）；`navigator.language` 推導預設；選擇寫回後端 `ui.language`，失敗退回 `localStorage`。

### 14.4 安全與效能硬規則

- 一律 `textContent`；`innerHTML` 只允許用於自身靜態模板字串（不得串接後端資料）。
- 無外部 CDN／字型／圖示庫；圖示用內嵌 inline SVG。
- 同一畫面 `backdrop-filter` 圖層 ≤ 3；清單項目用純半透明底色（不做 backdrop）。
- 「液態玻璃」關閉 → 停止背景光斑動畫、移除 `backdrop-filter`。
- 遵守 `prefers-reduced-motion`；`transform`/`opacity` 動畫優先，禁止動畫化 `backdrop-filter`。

---

### 14.5 液態玻璃的具體實作要點（舊作 `RootGuard Pro v2.1.6` 驗證過的寫法）

**設計 token（CSS 變數集中管理）**

```css
:root {
  --bg:#070b12; --fg:#eef4ff; --muted:#93a4bd;
  --line:rgba(255,255,255,.12); --line-strong:rgba(255,255,255,.22);
  --card:rgba(255,255,255,.055); --card-2:rgba(255,255,255,.09);
  --accent:#5eead4; --accent-2:#60a5fa; --danger:#fb7185;
  --radius:22px; --nav-h:68px;
}
```

**底部膠囊導覽列（`#nav`）的玻璃三層結構**

1. 底色 + 模糊：`background: rgba(14,20,32,.44)`、`backdrop-filter: blur(26px) saturate(190%)`（含 `-webkit-`）。
2. 內高光與外陰影（一次寫完，避免多層 `filter`）：
   ```css
   box-shadow: 0 18px 44px rgba(0,0,0,.5), 0 2px 8px rgba(0,0,0,.35),
               inset 0 1px 0 rgba(255,255,255,.28), inset 0 -1px 0 rgba(0,0,0,.35);
   ```
3. `#nav::before` 追蹤手指的鏡面高光（**只改徑向漸層中心，不改 blur**）：
   ```css
   background: radial-gradient(130px 90px at var(--gx,50%) var(--gy,0%),
               rgba(255,255,255,.22), transparent 72%),
               linear-gradient(180deg, rgba(255,255,255,.1), transparent 45%, rgba(0,0,0,.1));
   ```
   由 `pointerdown/pointermove` 設 `--gx/--gy`（百分比字串）。**必須用 rAF 節流**（規格 7.2），
   舊作直接寫入 `setProperty`，在低階機連續拖動時會掉幀。
4. `#nav::after` 折射邊緣（用 `mask-composite` 做出 1px 亮邊，比 `border` 更像玻璃）：
   ```css
   padding:1px; background:linear-gradient(145deg, rgba(255,255,255,.62), rgba(255,255,255,.02) 32%,
             rgba(255,255,255,.02) 68%, rgba(255,255,255,.3));
   -webkit-mask: linear-gradient(#000 0 0) content-box, linear-gradient(#000 0 0);
   -webkit-mask-composite: xor; mask-composite: exclude;
   ```
5. 選中指示器 `#pill`：獨立元素（不要用 `::after`，才能做滑動變形），
   `transition: left .42s cubic-bezier(.22,1,.36,1), transform .3s …`。

**降級與效能（三條硬規則）**

| 情境 | 處理 |
| --- | --- |
| 使用者關閉「液態玻璃」 | `body.glass-off` → `#nav`／`.card` 的 `backdrop-filter:none`、`#nav::before` 移除、`.orb` `display:none`、卡片改純色半透明 |
| WebView 不支援 `backdrop-filter` | `@supports not ((-webkit-backdrop-filter: blur(1px)) or (backdrop-filter: blur(1px)))` → 全部改純色 |
| `prefers-reduced-motion: reduce` | 光斑、`#pill`、`#track`、toast 的 `animation/transition` 全部 `none` |

**背景光斑**：`filter: blur(70px)` 是**靜態**的，只對 `transform` 做 20~26s 的 `alternate` 漂移；
`will-change: transform`。禁止對 `backdrop-filter` 或大面積 `filter` 做動畫（規格 7.2）。

### 14.7 內建更新檢查（D43）

- 入口：設定頁「檢查更新」按鈕（**唯一**會連網的地方）。
- API：`GET https://api.github.com/repos/hx358273-a11y/--ios-Pseudo-iOS-Tombstone-Mechanism/releases/latest`
- 比對：`tag_name`（`vX.Y.Z`）與 `itombstoned version` 的 `data.version`；只顯示「有新版本／已最新／無法檢查」三種結果。
- 失敗（離線、被牆、404、tag 格式不符）→ 顯示「無法檢查更新」，不得中斷頁面。
- 不在背景自動檢查；不帶任何裝置資訊；結果不寫入後端。

### 14.6 `webroot/about.json`（作者資訊，v3 §7.4）

```json
{
  "schema_version": 2,
  "author_name": "",
  "contact": "",
  "project_url": "",
  "description": "",
  "credits": []
}
```

| 欄位 | 型別 | 說明 |
| --- | --- | --- |
| `author_name` | string | 作者名稱；空字串 → UI 顯示「未設定」 |
| `contact` | string | 聯絡方式（Email／TG／GitHub）；空 → 「未設定」 |
| `project_url` | string | 專案連結；空 → 不顯示連結 |
| `description` | string | 模組簡介（1~3 句） |
| `credits` | string[] | 致謝清單（可空） |

規則（D35）：
- **程式碼與 i18n 字典檔不得出現任何作者姓名／聯絡資訊**；所有作者資料只能來自這個檔案。
- 讀取失敗／欄位缺失 → 顯示「未設定」，不得自行補值、不得報錯中斷頁面。
- 版本號取自 `ksu.moduleInfo`，取不到才退回 `itombstoned version` 的 `data.version`。
- 這個檔案是 `webroot` 的靜態資源，不經 CLI、不寫入 `config/`（使用者可自行編輯後重新整理）。

**橋接層實測補充（覆寫 14.1 的假設）**：舊作在真實 KsuWebUI 上可運作的呼叫是

```js
window[cb] = (errno, stdout, stderr) => { /* errno!==0 → 失敗；否則 JSON.parse(stdout) */ };
const ret = ksu.exec(cmd, '{}', cb);   // 第二個參數是 JSON「字串」，不是物件
if (typeof ret === 'string') { /* 舊版同步 API：直接當 stdout 解析 */ }
```

→ 契約 14.1 第 3 點調整為：**options 一律傳字串 `'{}'`**，並同時支援「同步回傳字串」的舊 API；
`page` 與 UI 不得依賴任何未在 `ksu` 上做過 `typeof` 檢查的方法。

## 15. 效能預算

| 項目 | 目標 | 手段 |
| --- | --- | --- |
| 主迴圈 CPU（螢幕亮） | < 0.5%（總） | 1s tick；cgroup 目錄掃描；adj 只讀一次；決策全在記憶體 |
| 主迴圈 CPU（螢幕滅） | < 0.1% | tick 放寬到 2s；poller 放寬到 200ms |
| T1 輪詢 | 凍結 ≤ 20 個 pid 時每 50ms 約 20 次 `pread`（< 100µs） | 常駐 fd + `pread`；集合空 → 1000ms |
| 子進程 | 常態 0 個；`dumpsys` 最多 1 次/2s 且僅在有候選時 | `l5` 專用執行緒 + 限速 + 3s timeout + 2MB 輸出上限 |
| 記憶體 | daemon RSS < 8 MB | 固定容量結構（進程表上限 2000、事件環 500、stats 500 App） |
| 二進位 | ≤ 1.5 MB（musl 靜態、strip、opt-level=z、lto） | 與穩定性衝突時以穩定性優先 |
| IPC 延遲 | `status` < 10ms | 全記憶體查詢 |
| 凍結延遲 | 單 App ≤ 400ms（200ms binder + 200ms verify） | 每 tick 最多 2 個 App |
| 喚醒延遲 | 目標 < 100ms（T1 50ms 週期 + 處置） | 解凍優先於凍結、不排隊 |
| 啟動時間 | < 1.5s 進入主迴圈（不含 20s 延遲與 probe 自檢） | 設定／狀態載入為 O(檔案大小) |

掃描成本估算：100 個第三方 App、300 個進程 → 每個進程 4 次 read（adj、stat、status、fd 檢查僅候選）≈ 900 次 syscall ≈ 1~2ms/tick。

---

## 16. 風險清單

| # | 風險 | 影響 | 機率 | 緩解 |
| --- | --- | --- | --- | --- |
| R1 | 誤凍結系統關鍵進程（system_server／SystemUI） | 整機卡死、重啟、開機迴圈 | 低 | L1 硬編碼核心清單 + `app_id<10000` + 共享 UID 保護 + 兩次評估 + probe 自檢 |
| R2 | daemon 與 guardian 同時被 SIGKILL | 孤兒凍結進程 | 低 | 啟動自檢解凍 + `boot_guard` + `unfreeze-all --force` + recovery 手冊 |
| R3 | SELinux 拒絕寫 `cgroup.freeze` | 只有 binder 被凍結 → 通知／廣播全部失敗 | 中 | probe 自檢先驗證；凍結流程中 cgroup 失敗**立即回滾 binder**；`selinux_denied` 橫幅 |
| R4 | binder freeze 成功但 cgroup 寫入失敗後未回滾 | 進程仍跑但 binder 全掛 | 中 | 流程 4/5/6/7 每步失敗都呼叫 `rollback_all()`；狀態機只有 `freeze_ok` 才進 `frozen` |
| R5 | 系統凍結器「接管」我方凍結進程 | 我方解凍破壞系統狀態，或反之 | 中 | L7 `adopted_by_system` 偵測（D12）；只解凍 state 內且 starttime 相符者 |
| R6 | PID 重用 | 解凍到錯誤進程（甚至 kill） | 中 | `(pid,starttime)` 校驗（D11）；不符即跳過並記 `state_mismatch` |
| R7 | `dumpsys` 卡住或輸出暴增 | 主迴圈延遲、記憶體暴衝 | 中 | 專用執行緒 + 3s timeout + SIGKILL + 2MB 上限 + 2s 限速 |
| R8 | OEM 改動 binder/cgroup 介面 | 引擎不可用或行為異常 | 中 | probe 三重校驗（常數變體、ioctl 回傳、round-trip）→ 失敗即 `none` + monitor_only |
| R9 | 凍結持有 wakelock 的 App | 無法休眠、反而更耗電 | 中 | L5 `wakelock_held`（`dumpsys power`）預設啟用；快照過期即 fail-closed |
| R10 | zygote fork 過程中凍結 | App 啟動失敗或 ANR | 低 | 要求全部進程 adj≥900 且寬限期；`E_BINDER_PENDING_TXN` 時退避 |
| R11 | 短時間內大量 App 符合條件 | 凍結風暴、CPU 尖峰 | 中 | 每 tick 最多 2 個；其餘排隊；退避 |
| R12 | `framework_assist` 寫入系統設定失敗或不可還原 | 系統行為改變、模擬器／ROM 差異 | 中 | 先備份原值；寫入前 `settings get` 確認可讀；失敗即退出該模式；UI 明示 |
| R13 | 共享 UID 誤傷（同 UID 其他 App） | 另一個 App 失去背景能力 | 中 | D9：整個 uid 全部套件都要通過才凍結 |
| R14 | 使用者改壞 JSON | 模組停擺或誤凍 | 中 | LKG + 安全模式 + `E_CONFIG_INVALID` 橫幅 |
| R15 | 多用戶／工作資料 profile | 只處理到 user 0，或 uid 計算錯誤 | 中 | `app_id = uid % 100000`；`--user <id>` 逐用戶列舉 |
| R16 | WebUI 注入（惡意包名／標籤） | XSS | 低 | 只用 `textContent`；包名以正則校驗 |
| R17 | KsuWebUI 逾時造成使用者重複點擊 | 重複執行（例如重複 toggle） | 中 | 所有寫入指令設計為**冪等**（`toggle` 實際回傳新狀態；前端以回傳值校正 UI）；按鈕防連點 |
| R18 | 日誌無限增長 | 佔用 `/data` | 低 | 512KB × 3 環形 |
| R19 | 統計把「凍結」說成「節省記憶體」 | 使用者誤解、錯誤決策 | 中 | I10 + 文案固定用「被凍結中的常駐記憶體」 |
| R20 | 模組被「停用」（只建 `disable`，不跑 uninstall.sh） | 進程永久凍結 | 中 | 每 tick 偵測 `disable`/`remove` → unfreeze_all + 退出 |

---

## 17. 我無法驗證的假設清單（請實機回報）

> 這是規格 0.2-2 要求的清單。以下每一條都會以「執行期探測 + 失敗降級」實作，但**正確性需要你的實機數據**。

| # | 假設 | 若不成立會怎樣 | 如何驗證 |
| --- | --- | --- | --- |
| A1 | cgroup v2 掛載於 `/sys/fs/cgroup`，且存在 `uid_<uid>/pid_<pid>/cgroup.freeze` | 引擎找不到路徑 → 不可用 | `itombstoned probe --json` 的 `cgroup.sample_pid_path` |
| A2 | root（KernelSU su domain）可寫 `cgroup.freeze` 且 SELinux 不攔 | 引擎不可用／部分失敗 | probe 自檢 `self_test.steps` |
| A3 | 你的內核 binder ioctl 常數為 `0x400c620e` / `0xc00c620f` | 需改用 legacy 變體 | `probe.binder.freeze_ioctl` 與 `errno_probe` |
| A4 | 系統凍結器（cached apps freezer）不會「接管」我方凍結進程 | 可能出現 `adopted_by_system` 頻繁 | `events tail` 中 `adopted_by_system` 次數 |
| A5 | AMS 在把 App 拉到前台時會先寫 `oom_score_adj < 900`（即使該進程被 cgroup 凍結） | T1 失效 → 喚醒延遲變大 | 實測點圖示的 `wake_latency_ms` |
| A6 | ~~KernelSU allowlist 為 version 4、entry 784B~~ **已由舊作驗證**（27448 = 8+35×784）；仍可能有其他 version | `root_list_unavailable`（fail-closed，不會誤凍） | `probe.root.allowlist_version` / `entries_parsed` |
| A7 | ~~KernelSU-Next／SukiSU Ultra 沿用同一格式~~ **舊作在 SukiSU Ultra 可用**；你的機器仍需確認 | 同上 | `probe.root` 各欄位 |
| A8 | ~~APatch `package_config` 格式~~ **已由舊作確認為 CSV `pkg,exclude,allow,uid`**；僅「欄位順序隨版本改變」的風險 | APatch 用戶會進 `root_list_unavailable` | 貼回該檔前 64 bytes 的 hex（若不介意） |
| A9 | `cmd package list packages -s -f -U --user <id>` 在你 ROM 的輸出格式 | 系統判定失敗 → 全部 fail-closed | `list-protected` 的數量是否合理 |
| A10 | `cmd role get-role-holders`／`cmd shortcut get-default-launcher` 可用 | 桌面／撥號保護退回硬編碼清單 | `probe` 的 `issues` |
| A11 | `dumpsys audio/media_session/power/activity services/window windows` 的輸出格式 | 對應 L5 子項永久不可用 → 該子項 fail-closed | UI 橫幅 `l5_unavailable` |
| A12 | cgroup v1 freezer 的實際路徑層級（若你用的是 v1 內核） | v1 引擎不可用 | `probe.cgroup.*` |
| A13 | OEM 凍結機制名稱（Millet／Greeze／Hans…） | 只是提示不準，不影響安全 | `probe.oem.hints` |
| A14 | KsuWebUI `ksu.exec(cmd, options, callback)` 的簽名與 callback 參數 | 前端無法呼叫 → 走模擬模式 | 你的 KsuWebUI 版本號與 API 文件 |
| A15 | 在 cgroup 凍結期間對 `oom_score_adj` 寫入不會被凍結擋住 | T1 失效 | 同上 A5 |
| A16 | `/data/system/packages.list` 每行前 3 欄為 `pkg uid debuggable`（後續欄位可忽略） | 套件索引錯 → fail-closed | `probe` 加一個 `pkg_parse_ok` 欄位（Phase B 會加） |
| A17 | `BINDER_FREEZE` 回 `EINVAL` 時，「`/proc/<pid>/fd` 無 binder」可判定為「無 binder 上下文」 | 可能過度保守（不凍結）或不安全（多凍） | Phase B 會把判定細節寫進 log，請回報 |
| A18 | `dumpsys power` 的 `Wake Locks` 區段足以判定 wakelock 持有者 | 該子項失效 → fail-closed | 同上 A11 |
| A19 | 你的 ROM 在 `settings global cached_apps_freezer` 使用 `enabled`/`disabled` 字面值 | framework_assist 寫入無效 | `probe.framework_freezer.settings_value` |
| A20 | KsuWebUI 以 root 執行 `ksu.exec`（因此 CLI 可用 root-only socket） | IPC 認證失敗（`E_IPC_AUTH`） | 首次開啟 WebUI 時的錯誤訊息 |

---

## 18. Phase A 自檢與下一步

### 18.1 規格 0.3 對 Phase A 的要求 → 本文件位置

| 規格要求 | 本文件 | 狀態 |
| --- | --- | --- |
| 目錄樹與每個檔案職責 | 第 3 章 | ✅ |
| Rust 模組劃分與公開函式簽名 | 第 4 章 | ✅ |
| `whitelist.json` / `settings.json` 完整 schema（型別、預設、範圍） | 6.1 / 6.2 / 6.4 | ✅ |
| 七層過濾器評估順序、資料來源、成本、快取策略 | 第 7 章 | ✅ |
| 凍結／解凍狀態機（所有狀態與轉換條件） | 第 8 章 | ✅ |
| CLI 與 IPC 協議、所有 JSON 回應欄位表與範例 | 第 10 章 | ✅ |
| 錯誤碼表 | 第 11 章 | ✅ |
| 內核／系統介面對照表（路徑、ioctl、可信度） | 第 13 章 | ✅ |
| 風險清單 | 第 16 章 | ✅ |
| 矛盾／不明確處的決策與理由 | 第 2 章（D1–D28） | ✅ |
| 無法驗證的假設清單 | 第 17 章 | ✅ |
| 全程繁體中文、識別字 snake_case | 全文 | ✅ |
| 不寫實作碼 | 無 `.rs` 內容，僅簽名與契約 | ✅ |

### 18.2 已知缺口（Phase B 之前不會關閉）

1. APatch allowlist 格式（A8）——目前只能 fail-closed。
2. OEM 凍結機制名稱與其 `settings`/`getprop` 線索（A13）——只做提示。
3. `dumpsys` 各子命令在你 ROM 的實際輸出格式（A11）——解析器必須「找不到即不可用」。
4. KsuWebUI 的實際 API 簽名（A14）——前端需 feature detection。
5. cgroup v1 路徑層級（A12）——probe 決定，不硬編碼。

### 18.3 下一步（等你回覆「繼續」）

Phase B 分批（已開始）：

- **第 1 批（已完成）**：`src/error.rs`、`src/util/mod.rs`、`src/util/fs.rs`、`src/main.rs`（暫時入口）、`Cargo.toml`（暫定，Phase D 定稿）。`cargo test` 23 項通過、`cargo clippy -D warnings` 與 `cargo fmt --check` 乾淨。
- **第 2 批（已完成）**：`src/model.rs`（1514 行）、`src/util/json.rs`（314 行）、`src/config.rs`（1646 行）。`cargo test` 56 項通過、clippy `-D warnings` 與 `fmt --check` 乾淨；release 267 KB。
- **第 3 批（已完成，批次偏大）**：`src/util/shell.rs`（474）、`src/pkg/{mod,uid_map,system_detect}.rs`（966）、`src/rootmgr/{mod,ksu,apatch,magisk,manager}.rs`（1924）。`cargo test` **116 項通過**、clippy／fmt 乾淨、release 267 KB。
  > 這批共 9 個檔案，超出「1~3 檔」的協議：因為 pkg 與 rootmgr 缺一不可（L1/L2 要同時用「誰是系統應用」與「誰被 root 授權」），拆開會讓過濾器無法編譯。下一批恢復 1~3 檔。
- **第 4 批（已完成）**：`src/state.rs`（430）、`src/filter/{mod,l1_system,l2_root}.rs`（948）。`cargo test` **150 項通過**、clippy／fmt 乾淨。
  > `FilterChain::is_complete()` 在 L3~L7 接完前一律回 `false`，daemon 必須據此拒絕 `active`（避免「還沒接完就開始凍結」）。
- **第 5 批（已完成，配合 SPEC v3）**：`src/filter/{l3_user,l4_foreground,l6_grace}.rs`（564 行）＋ `DecisionCtx` 補 `grace_started_ms`；`FilterChain` 已接上 L1~L4、L6（`is_complete()` 仍為 false，剩 L5／L7）。同批依 v3 更新 `ProcInfo.process_name`、`AppView.processes[]`／`process_count`、`FlatProcView`。`cargo test` **165 項通過**、clippy／fmt 乾淨。
- **第 6 批（已完成）**：`src/scan.rs`（cgroup v2 掃描＋`/proc` 後備、`process_name`、runtime 保護標記、`uid_` token 邊界）、`src/filter/{l5_active,l7_coexist}.rs`、`SmartExemption::allows()`。`FilterChain::is_complete()` 已回 `true`（L1~L7 全接上）。`cargo test` **187 項通過**、clippy／fmt 乾淨。
- **第 7 批（已完成）**：`src/freezer/{mod,binder,cgroup_v2}.rs`（1300+ 行）。Binder ioctl（`0x400c620e`／`0xc00c620f`＋legacy）、逐 pid `cgroup.freeze`、`cgroup.events` 驗證、**完整回滾**、`persist` 回呼。`cargo test` **214 項通過**、clippy／fmt 乾淨。
  > 回滾路徑全部有測試：`binder_pending_transaction_rolls_back`、`cgroup_write_failure_rolls_back_binder`、`verify_timeout_rolls_back_everything`、`persist_failure_rolls_back`、`unfreeze_verify_failure_keeps_state`。
- **第 8 批（已完成）**：`src/watch/{mod,oom_adj,binder_events,foreground}.rs`（750 行）。T1（adj 下降）、T2（binder sync/async，`EINVAL` 視為正常）、T3（top-app cpuset）；優先序 `T2 sync > T3 > T1 > T2 async`；進程消失即移除。`cargo test` **238 項通過**、clippy／fmt 乾淨。
- **第 9 批（已完成）**：`src/probe.rs`（`Facts`／`parse_mountinfo`／`parse_getprop`／`decide`／`ProbeReport`）、`src/log.rs`（環形日誌＋500 筆事件環）。自檢失敗會強制 `monitor_only`（與「能力不足」同等對待）。`cargo test` **255 項通過**、clippy／fmt 乾淨。
- **第 10 批（已完成）**：`src/daemon.rs`（900+ 行）：`FreezeOps` 抽象、`DaemonAction`、boot 救援（`unfreeze_all`）、tick FSM（喚醒優先 → 同步紀錄 → 七層 → 凍結佇列上限 2）、disable/remove 偵測、`can_activate()`（probe＋引擎＋鏈完整）。`cargo test` **266 項通過**、clippy／fmt 乾淨。
- **第 11 批（已完成）**：`src/ipc.rs`（framing、`SO_PEERCRED`、認證矩陣、`process_frame` 純函式）、`src/stats.rs`（總量／原因分桶／per_app／CPU 估計、真正 24h 滾動窗）。`cargo test` **285 項通過**、clippy／fmt 乾淨。
  > 統計的 24h 窗用「每個 App 保留最近 200 筆喚醒時間戳」實作，而非固定窗重置；邊界值（剛好 24h）保留，有測試鎖定。
- **第 12 批（已完成）**：`src/cli.rs`（800+ 行）：17 個指令列的解析與校驗、`to_request`、離線指令（`version`／`probe`／`unfreeze-all --force`）、退出碼映射、離線解凍報告。`cargo test` **297 項通過**、clippy／fmt 乾淨。
- **第 13 批（已完成）**：`src/guardian.rs`（管道 EOF 救援、`starttime` 驗證、SIGSTOP→SIGCONT、`fork` 前不得有執行緒）。`cargo test` **304 項通過**、clippy／fmt 乾淨。
  > 原定同批的 `main.rs` 延到第 14 批：`main.rs` 需要 `Daemon::handle`（15 個指令的 JSON 組裝）與設定檔路徑，先把這兩件事設計清楚再組裝，比先寫一個空殼誠實。
- **第 14 批（已完成）**：`src/handler.rs`（1103 行，15 個指令＋`dry_run`）、`src/main.rs`（579 行，argv 分派、boot 流程、單迴圈主程式、signal、flock、stats 落盤）。`cargo test` **314 項通過**、clippy／fmt 乾淨；release 922 KB（host glibc）。
- **第 15 批（已完成）**：`src/filter/l5_collector.rs`（`dumpsys` 取樣、限速、失敗自動停用）、`probe::deep_self_test`（fork 子進程 + binder round-trip）、`main.rs` 接上 L5（每 2s）與 `can_activate` 的 L5 門檻。`cargo test` **322 項通過**、clippy／fmt 乾淨。
  > **L5 只涵蓋 4 個來源**：`audio`（播放中）、`media_session`（播放中）、`telephony.registry`（通話中）、`power`（Wake Locks）。VPN／無障礙／懸浮窗／下載／bound service／相機麥克風**尚未實作**（§17 A11），對應的設定開關目前沒有資料來源。
  > `deep_self_test` 只做 binder round-trip（freeze→info→unfreeze）；cgroup 的 round-trip 由 probe 的「`cgroup.freeze` 存在且可寫」檢查代表，尚未在子進程上實測。
- **第 16 批（已完成，自癒補完）**：`src/watchdog.rs`（211 行，心跳看門狗→標記 safe_mode→SIGTERM／SIGKILL 交給 guardian）、`state::{BootGuard, SafeModeMarker, SafeModeReason}`、`Daemon::enter_safe_mode`（強制 monitor_only、`can_activate()`/`set_mode` 拒絕）、`main.rs` 的 LKG（設定／白名單壞檔沿用上次良好版本）。`cargo test` **328 項通過**、clippy／fmt 乾淨；release 988 KB。
  > 看門狗的觸發動作可注入，測試不會真的自殺；`is_stalled()` 是純函式。
- **Phase B 完成度**：主要路徑全部就位。仍未在實機驗證的項目見 §17（A1~A20），其中對功能影響最大的是「`dumpsys` 輸出格式」與「cgroup 路徑樣式」。
- **第 17 批（已完成，Phase C）**：`webroot/{index.html,style.css,about.json}`、`js/{i18n,core,update,app}.js`、`js/views/{process,whitelist,settings}.js`。三頁（進程／白名單／設定）＋液態玻璃＋三語＋**模擬模式**（無 `window.ksu` 時用內建假資料）＋內建更新檢查。
  > 驗證：全部 JS 通過 `node --check`；`index.html` 的 42 個 `data-i18n` key 在字典中全部存在；引用的資源檔全部存在。**尚未在實機 WebView 開啟過**（容器沒有瀏覽器），Phase E 需在手機上實際點過三頁。
  > `about.json` 已填：`author_name = "zako~"`、`project_url` 指向 repo；`contact` 留空 → UI 顯示「未設定」。
- **第 18 批（已完成，Phase D）**：`module/{module.prop,customize.sh,post-fs-data.sh,service.sh,uninstall.sh,config/protected_core.json,META-INF/...}`、`build.sh`、`.cargo/config.toml`、`.github/workflows/build.yml`、`Cargo.toml` 定稿（`authors=["zako~"]`、`repository`）。
  > **實測**：`./build.sh` 在容器內成功產出 `dist/itombstone_pro-v2.0.0.zip`（587 KB），musl 靜態二進位 1,005,248 bytes（< 1.5 MiB 上限）；zip 內 19 個項目，權限正確（`bin/itombstoned` 0755、`webroot/*.html` 0644、腳本 0755）。
  > 這一步抓到一個**真正的跨平台 bug**：`libc::ioctl` 的 request 參數在 glibc 是 `c_ulong`、在 musl 是 `c_int`；原本硬寫 `c_ulong` 會讓 musl 編譯失敗（也就是「只在本機能編、實機 musl 版編不過」）。已改成 `cmd as _` 讓平台自行推斷。
- **第 19 批（已完成，Phase E）**：`docs/REVIEW.md`（第十章 15 條逐項判定＋證據＋本輪修正清單＋未關閉項目）。本輪修掉 6 個缺陷（priming 掃描、指紋誤存、統計漏記/重複計、`unfreeze_all` 欄位、`status.safe_mode`、WebUI 分頁），另含 Phase D 發現的 musl `ioctl` 型別 bug。`cargo test` 328 通過、clippy 乾淨、7 個 JS 檔 `node --check` 通過。
  > 判定結果：**通過 8 條、部分 7 條、不通過 0 條**；部分項目的理由與待辦全部列在 `docs/REVIEW.md`（多數是「需實機驗證」或「L5 只涵蓋 4 個來源」）。
- **第 27 批（v2.0.7）**：cgroup2 掛載點探索（D56）、FolkPatch 管理器偵測（D57）、`updateJson`／`update.json`（D58）。`cargo test` **340 通過**。
- **第 26 批（v2.0.6）**：watchdog 誤判修正（D54）＋安全模式可清除／錯誤訊息修正（D55）。`cargo test` **338 通過**。
- **第 25 批（v2.0.5）**：修正白名單不持久（D52：可寫資料移出模組目錄＋啟動遷移＋寫入讀回驗證、日誌記錄）、開機套件索引未就緒（D53）。`cargo test` **337 通過**。
- **第 24 批（v2.0.4）**：`export_logs`（D50）＋ 可拖曳膠囊（D51）。`cargo test` **336 通過**、jsdom smoke **16/16**。依使用者要求**只交付原始碼**，不再預先打包模組。
- **第 23 批（v2.0.3）**：`list_candidates`（已安裝 App 候選，D48）、自訂確認框與橫幅入流（D49）、root 繼承開關重繪。`cargo test` **334 通過**、jsdom smoke **14/14**。
- **第 22 批（v2.0.2 前端 TDZ 修復）**：`settings.js` 的 `const ui = settings.ui` 遮蔽了模組層 `ui`，導致 `ui.settings = settings` 在宣告前執行 → `Cannot access 'ui' before initialization`（實機截圖），連帶「關於」的作者／版本停在 `—`。改名為 `uiCfg`；新增 `tests/webui_smoke.mjs`（jsdom，13 項檢查：boot、進程列表、系統 App 隱藏、三頁切換、白名單資料、作者／版本、檢查更新 curl 路徑）與 CI 的 `webui-smoke` job。`cargo test` 332、smoke 13/13。
- **第 21 批（v2.0.1 實機回報修復）**：cgroup base 探索（D46）、分頁塌陷（D47）、系統 App 預設隱藏、卡片溢出、`update.js` 改 curl-first、版本升 2.0.1。`cargo test` **332 通過**。
- **第 20 批（實機回報修復）**：修正 CLI 雙層 envelope（D45）、`FixedClock` → `SystemClock`、引擎能力判定與 issue 原因、WebUI 三頁容錯、`build.sh` 動態尋找 `rust-lld`。`cargo test` **329 通過**、clippy 乾淨。
- **待你實機驗證**：`docs/REVIEW.md` 的「未關閉」表；以及 §17 A1~A20。
- 之後：`state.rs` → `filter/*` → `freezer/*` → `watch/*` → `daemon.rs` → `ipc.rs` → `cli.rs` → `guardian.rs` → `log.rs` → `stats.rs` → `probe.rs` → `main.rs`（正式入口）

> 我在 Phase B 會嚴格依照本文件的簽名、欄位與錯誤碼實作；若實作時發現契約有錯（例如某個 ioctl 常數在你的內核不成立），我會先停下並在回覆中提出「契約修正建議」，而不是擅自改介面。
