#!/system/bin/sh
# service.sh — 等開機完成後啟動 daemon（延遲 20s，避開開機尖峰）。
# 單例由 daemon 自己的 flock 保證；這裡只負責「拉起」。

MODDIR=${0%/*}
export PATH=/system/bin:/system/xbin:/data/adb/ksu/bin:/data/adb/ap/bin:/data/adb/magisk:$PATH

# 已被停用（模組 disable 檔）→ 不啟動
[ -f "$MODDIR/disable" ] && exit 0
[ -f "$MODDIR/remove" ] && exit 0

# 等 boot_completed（最多 300s）
n=0
while [ "$(getprop sys.boot_completed)" != "1" ] && [ "$n" -lt 60 ]; do
  sleep 5
  n=$((n + 1))
done
[ "$(getprop sys.boot_completed)" = "1" ] || exit 0

# 開機後延遲 20 秒（等系統服務與 cgroup 佈局穩定）
sleep 20

DATA=/data/adb/itombstone_pro
mkdir -p "$DATA/run" "$DATA/state" "$DATA/logs" "$DATA/config" 2>/dev/null
chmod 0700 "$DATA/run" "$DATA/state" "$DATA/logs" 2>/dev/null
chmod 0755 "$DATA/config" 2>/dev/null

# 日誌過大先清空（避免佔用 /data）
LOG="$DATA/logs/itombstoned.log"
if [ -f "$LOG" ]; then
  SIZE=$(wc -c < "$LOG" 2>/dev/null)
  case "$SIZE" in
    ''|*[!0-9]*) SIZE=0 ;;
  esac
  [ "$SIZE" -gt 262144 ] && : > "$LOG"
fi

BIN="$MODDIR/bin/itombstoned"
[ -x "$BIN" ] || exit 0

# setsid + nohup：脫離 init 的子殼；daemon 會自己再 fork guardian
setsid nohup "$BIN" --daemon >> "$LOG" 2>&1 &
exit 0
