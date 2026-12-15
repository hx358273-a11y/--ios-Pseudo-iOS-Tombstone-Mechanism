#!/system/bin/sh
# post-fs-data.sh — 極輕量（有執行時限）：只維護 boot_guard 計數。
# 契約 五-6：連續 3 次「開機後未穩定」→ 下次開機進入安全模式。
# 這裡**不解析 JSON、不啟動 daemon、不 sleep**。

MODDIR=${0%/*}
# 可寫資料與模組目錄分離：模組更新不會覆蓋 boot_guard／白名單
DATA=/data/adb/itombstone_pro
# 舊版相容：若新位置還沒建立、而模組目錄有舊的 state，就沿用舊位置
if [ -d "$MODDIR/state" ] && [ ! -d "$DATA/state" ]; then
  STATE="$MODDIR/state"
else
  STATE="$DATA/state"
fi
GUARD="$STATE/boot_guard"
MAX_STRIKES=3

mkdir -p "$STATE" 2>/dev/null
chmod 0700 "$STATE" 2>/dev/null

COUNT=0
LAST=0
if [ -f "$GUARD" ]; then
  # 格式：count|last_ts_ms|version
  COUNT=$(cut -d'|' -f1 "$GUARD" 2>/dev/null)
  LAST=$(cut -d'|' -f2 "$GUARD" 2>/dev/null)
  case "$COUNT" in
    ''|*[!0-9]*) COUNT=0 ;;
  esac
fi
COUNT=$((COUNT + 1))

NOW=$(date +%s 2>/dev/null)
[ -z "$NOW" ] && NOW=0
NOW=$((NOW * 1000))

printf '%s|%s|%s\n' "$COUNT" "$NOW" "2.0.6" > "$GUARD" 2>/dev/null
chmod 0600 "$GUARD" 2>/dev/null

# 連續未穩定達門檻 → 留下安全模式標記（daemon 啟動時會讀）
if [ "$COUNT" -ge "$MAX_STRIKES" ]; then
  printf 'boot_guard' > "$STATE/safe_mode" 2>/dev/null
  chmod 0600 "$STATE/safe_mode" 2>/dev/null
fi

exit 0
