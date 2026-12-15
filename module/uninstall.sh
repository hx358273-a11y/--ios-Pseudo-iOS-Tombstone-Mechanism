#!/system/bin/sh
# uninstall.sh — 最後一道保險：無論如何都要把「我方凍結的」進程解開。
# 契約 五-8、I4：先嘗試正式解凍；失敗則依 frozen.state 記錄的 pid 逐一寫 0。
# 注意：**只解凍記錄在案的 pid**，系統/OEM 凍結的進程一律不碰（I3）。

MODDIR=${0%/*}
DATA=/data/adb/itombstone_pro
BIN="$MODDIR/bin/itombstoned"
STATE="$DATA/state/frozen.state"
# 舊版相容：state 在模組目錄裡
[ -f "$STATE" ] || STATE="$MODDIR/state/frozen.state"

# 1) 請 daemon 優雅結束（它會自己 unfreeze_all）
PIDFILE="$DATA/run/itombstoned.pid"
[ -f "$PIDFILE" ] || PIDFILE="$MODDIR/run/itombstoned.pid"
if [ -f "$PIDFILE" ]; then
  PID=$(cat "$PIDFILE" 2>/dev/null)
  case "$PID" in
    ''|*[!0-9]*) ;;
    *) kill -TERM "$PID" 2>/dev/null; sleep 1 ;;
  esac
fi

# 2) 正式解凍（binary 存在時）
if [ -x "$BIN" ]; then
  "$BIN" unfreeze-all --force >/dev/null 2>&1
fi

# 3) 後備：直接依 frozen.state 裡的 pid 寫 cgroup.freeze=0
#    （不解析套件名/uid；只要 pid 目錄存在就 thaw，仍只限我方記錄的 pid）
if [ -f "$STATE" ] && [ -d /sys/fs/cgroup ]; then
  PIDS=$(grep -o '"pid":[[:space:]]*[0-9]*' "$STATE" 2>/dev/null | grep -o '[0-9]*')
  for p in $PIDS; do
    for d in /sys/fs/cgroup/uid_*/pid_"$p"; do
      [ -f "$d/cgroup.freeze" ] && printf '0' > "$d/cgroup.freeze" 2>/dev/null
    done
  done
  unset PIDS
fi

# 4) 清理狀態與執行期檔案（保留 config/ 讓重新安裝沿用白名單）
rm -rf "$DATA/run" "$DATA/logs" 2>/dev/null
rm -f "$DATA/state/frozen.state" "$DATA/state/stats.json" "$DATA/state/boot_guard" "$DATA/state/safe_mode" 2>/dev/null
# 保留 "$DATA/config"（白名單／設定）以便重新安裝沿用；只清舊模組目錄的執行期檔案
rm -rf "$MODDIR/run" "$MODDIR/logs" "$MODDIR/state" 2>/dev/null

exit 0
