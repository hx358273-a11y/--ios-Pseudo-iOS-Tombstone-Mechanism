# iTombstone Pro (Rust Edition) ❄️

[English](README.md) | **繁體中文** | [简体中文](README_zh-CN.md)

[![License](https://shields.io)](LICENSE)
[![Language](https://shields.io)]()
[![Platform](https://shields.io)]()
[![Root](https://shields.io)]()

一款基於原生 Rust 守護引擎（`itombstoned`）與離線「液態玻璃 (Liquid Glass)」WebUI 的偽-iOS 內核級墓碑後台管理模組。透過 Linux `cgroup v2 freezer` 與 `BINDER_FREEZE` 雙引擎機制凍結閒置的第三方應用程式，在保留後台狀態、實現點開秒速恢復的同時，徹底消除背景 CPU 喚醒與耗電，並以最高等級防護確保系統服務絕對不被誤凍。

---

## ✨ 核心架構與特色

* **真·內核級雙引擎墓碑 (`cgroup` + `BINDER_FREEZE`)**：
  * 嚴格遵循 `BINDER_FREEZE` ioctl 搭配 `cgroup v2` / `cgroup v1` freezer 順序，徹底杜絕單純凍結進程導致的同步 Binder 交易阻塞或 `system_server` 卡死（ANR）。
  * 凍結後背景 CPU 佔用歸零，且無需殺掉進程，再次切換回 App 時免重新冷啟動、毫秒級無縫恢復畫面。
* **七重安全過濾器與系統應用零容忍原則**：
  * **系統應用硬性免疫**：嚴格過濾所有 `app_id < 10000` 系統進程、系統分區路徑（`/system`、`/vendor`、`/product`、`/odm`、`/apex`）、共用 UID（`sharedUserId`）套件、GMS/FCM 推播核心、輸入法、系統桌面、WebView 與各類 Root 管理器，**絕不凍結任何系統應用**。
  * **Root 管理器白名單自動繼承**：自動偵測並同步 KernelSU、KernelSU-Next、SukiSU Ultra、APatch 與 Magisk 已授權 Root 的應用納入預設白名單（解析異常時採 `fail-closed` 保守放行，防止誤凍 Root 工具）。
  * **智能活動行為豁免**：自動識別並延後凍結正在播放音訊、通話中、持有喚醒鎖（WakeLock）、顯示懸浮窗/畫中畫，或執行進行中前景服務/VPN 的應用程式。
* **毫秒級極速喚醒觸發器（`< 100ms`）**：
  * 透過常駐檔案描述符與 `timerfd` 低開銷監控凍結集合（集合為空時自動降為低功耗待機）。
  * 當偵測到目標 App 的 `oom_score_adj` 降至 `900` 以下、進入 `top-app` 群組，或收到非同步/同步 Binder 呼叫時，於毫秒內搶先解凍（支援收到通知時短暫喚醒數秒接收訊息後再自動凍結）。
* **多層防死鎖與崩潰自癒保險**：
  * **Guardian 守護子進程**：啟動時 fork 出極簡 `--guardian` 子進程並以匿名管道相連；無論主進程因任何原因（包含 `SIGKILL` 強殺）終止，Guardian 都會在瞬間自動解凍所有已凍結進程。
  * **開機守衛與完整還原**：具備 `frozen.state` 原子持久化、連續重啟保護（Boot Guard）、模組停用/移除即時偵測，以及獨立緊急解凍指令 `unfreeze-all --force`。
* **零依賴離線液態玻璃 WebUI**：
  * 純原生 HTML5 / CSS3 / Vanilla JS 打造，支援即時狀態儀表板、模擬模式預覽、白名單一鍵管理、事件時間軸與繁體中文 / 簡體中文 / English 三語切換。

---

## 📱 相容性矩陣

| Root 管理器 | 白名單同步來源 | WebUI 開啟方式 | 預設凍結引擎 |
| :--- | :--- | :--- | :--- |
| **KernelSU / KernelSU-Next** | `ksud` / `.allowlist` | 管理器內建 WebUI 按鈕 | `cgroup v2` + `Binder` |
| **SukiSU Ultra** | `ksud` / `.allowlist` | 管理器內建 WebUI 按鈕 | `cgroup v2` + `Binder` |
| **APatch** | `package_config` | 管理器內建 WebUI 按鈕 | `cgroup v2` + `Binder` |
| **Magisk** | `magisk --sqlite` | 搭配 KsuWebUI 獨立版或 CLI | `cgroup v2` + `Binder` |

* **支援架構**：`arm64-v8a`（`aarch64-unknown-linux-musl` 靜態連結執行檔）
* **支援系統**：Android 12 ~ 16（支援 HyperOS、ColorOS、類原生 AOSP 等系統）

---

## 🚀 安裝與使用步驟

1. 前往 [Releases](../../releases) 頁面下載最新版本的 `iTombstone_Pro_v2.0_Rust.zip`。
2. 開啟 **KernelSU**、**SukiSU Ultra**、**APatch** 或 **Magisk**，從本機刷入壓縮包後**重新啟動裝置**。
3. 開機後請等待約 **20 秒**，讓守護進程（`itombstoned`）完成內核能力探測與初始化。
4. **開啟控制台**：
   * 在 Root 管理器的模組列表中點擊 **WebUI** 按鈕（或使用 KsuWebUI 獨立版開啟）。
5. **先於「僅監控模擬模式」下確認白名單**：
   * 首次安裝後預設為 **`monitor_only`（僅監控模擬模式）**，不會實際凍結任何應用。請先檢視「若啟用將會凍結的應用清單」，將需要即時接收推播的通訊軟體（如 LINE、WhatsApp、微信、Telegram 等）加入自訂白名單後，再手動切換為 **`active`（積極墓碑模式）**。

---

## ⚠️ 已知限制（誠實聲明）

* **記憶體佔用特性**：墓碑機制是凍結進程的 CPU 調度（實現背景 `0%` CPU 耗電）並將狀態保留在記憶體中以達成秒開，不會像「強制停止」那樣釋放實體 RAM。
* **非 FCM 長連線推播**：依賴自建長連線而非 Google FCM 推播的通訊軟體，在凍結期間將無法即時收到新訊息，請務必將此類應用加入白名單。
* **內核介面需求**：真·內核墓碑引擎需要內核支援 `cgroup freezer` 與 `BINDER_FREEZE` ioctl（Android 12+ GKI 內核預設具備）。若裝置內核不支援，模組將安全降級為僅監控模式或框架輔助模式。

---

## 🛠️ CLI 與診斷指令

亦可透過 Root 終端機直接查詢硬體探測報告或執行緊急解凍（輸出皆為標準 JSON 格式）：

```bash
/data/adb/modules/itombstone_pro/bin/itombstoned status
/data/adb/modules/itombstone_pro/bin/itombstoned probe --json
/data/adb/modules/itombstone_pro/bin/itombstoned list-apps --filter frozen
/data/adb/modules/itombstone_pro/bin/itombstoned unfreeze-all --force
```

---

## 📄 免責聲明與開源授權

本專案僅供進階玩家與系統調度研究使用。凍結背景應用程式可能導致部分非白名單應用推播延遲，使用前請依個人需求配置白名單，開發者不對任何裝置異常負責。

本專案採用 **GNU General Public License v3.0 (GPL-3.0)** 授權條款開源，詳情請參閱 [LICENSE](LICENSE)。

---

## 更新紀錄（v2.0.5）

* **修正白名單無法保存**：可寫資料（`whitelist.json`／`settings.json`／`state/`／`run/`／`logs/`）改放到 `/data/adb/itombstone_pro/`，不再與模組目錄共存；重刷模組不會覆蓋設定。舊設定會在首次啟動自動遷移。
* **寫入後讀回驗證**：白名單儲存失敗會立即回報並寫入日誌（不再「看似成功、下次開機消失」）。
* **開機套件索引修正**：開機時 `cmd package list` 尚未就緒（日誌 `PkgCacheStale`），索引改為每 3 秒重試直到完整。
* **版本**：`v2.0.5`（versionCode 20005）。
