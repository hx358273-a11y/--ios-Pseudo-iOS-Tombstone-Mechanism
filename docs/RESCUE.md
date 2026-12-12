# 首次實機驗證與救援手冊（規格 §十一）

> 所有指令都在 `adb shell`（root 或 `su -c`）執行。`MOD=/data/adb/modules/itombstone_pro`。

## 1. 安裝與首次啟動

```sh
# 刷入 zip 後重啟
adb shell su -c 'ls -l /data/adb/modules/itombstone_pro/bin/itombstoned'
adb shell su -c 'cat /data/adb/modules/itombstone_pro/config/settings.json'
# 應該看到 "mode":"monitor_only"（契約 I5）
```

第一次啟動後**先讓它跑 24 小時僅監控**，確認「若啟用會凍結哪些 App」符合預期。

## 2. 能力探測（把輸出貼回來校正假設）

```sh
adb shell su -c "$MOD/bin/itombstoned probe --json" > probe.json
adb shell su -c "$MOD/bin/itombstoned probe --deep --json" > probe-deep.json   # 會 fork 一個子進程測 binder
```

重點看：`cgroup.version/root`、`cgroup.sample_pid_path`、`binder.freeze_ioctl`、`binder.errno_probe`、`root.allowlist_version`、`root.entries_parsed`、`self_test.steps`。

## 3. 切到積極模式（灰度）

```sh
adb shell su -c "$MOD/bin/itombstoned set-config grayscale_enabled true"
adb shell su -c "$MOD/bin/itombstoned set-mode active"
adb shell su -c "$MOD/bin/itombstoned list-apps --filter all"
```

先只對 1~2 個測試 App 開啟（`grayscale.packages`）。

## 4. 驗證凍結真的發生（且可還原）

```sh
# cgroup 狀態：frozen 1 = 已凍結
adb shell su -c 'cat /sys/fs/cgroup/uid_<uid>/pid_<pid>/cgroup.events'

# 進程狀態：T（stopped）不該出現；cgroup 凍結的進程仍是 R/S
adb shell su -c 'ps -o pid,stat,name -p <pid>'

# 我方記錄
adb shell su -c 'cat $MOD/state/frozen.state'

# 統計與事件
adb shell su -c "$MOD/bin/itombstoned status"
adb shell su -c "$MOD/bin/itombstoned events tail --lines 20"
```

點 App 圖示，確認 `wake_latency_ms`（事件裡）在你可接受的範圍（目標 < 100ms）。

## 5. 壓力測試清單

1. 快速在多個 App 間切換。
2. 來電／通話中（L5 `call_active` 應阻止凍結）。
3. 音樂播放中切換（`audio_active`）。
4. 螢幕關閉後收推播（不應被凍結而收不到）。
5. `kill -9` daemon → 確認 guardian 依 `frozen.state` 全數解凍。
6. 重開機 → 確認沒有殘留凍結（boot_id 不符會清狀態）。

## 6. 救援（依序嘗試）

```sh
# 1) 正式解凍（不需要 daemon）
adb shell su -c "$MOD/bin/itombstoned unfreeze-all --force"

# 2) 停用模組（下次開機不啟動；daemon 也會在下一輪偵測到）
adb shell su -c 'touch /data/adb/modules/itombstone_pro/disable'

# 3) 直接清安全模式標記
adb shell su -c 'rm -f $MOD/state/safe_mode'

# 4) 最後手段：對 frozen.state 裡的 pid 逐一寫 0
adb shell su -c 'for p in $(grep -o "\"pid\":[0-9]*" $MOD/state/frozen.state | grep -o "[0-9]*"); do for d in /sys/fs/cgroup/uid_*/pid_$p; do echo 0 > $d/cgroup.freeze 2>/dev/null; done; done'

# 5) 完全移除模組
adb shell su -c 'touch /data/adb/modules/itombstone_pro/remove'   # 重開機
# 或在 recovery / KernelSU 安全模式下刪除模組目錄
```

> 第 4 步只會碰 `frozen.state` 記錄的 pid；**不會**解凍系統或其他模組凍結的進程（契約 I3）。
