#!/system/bin/sh
# customize.sh — 安裝期檢查（KernelSU / APatch / Magisk 共用）
# 只做「能不能裝」的判斷與權限設定；不啟動任何東西、不修改系統設定。

SKIPUNZIP=0

ui_print "- iTombstone Pro v2 安裝檢查"

# 1) 架構：只支援 arm64（內核 binder ioctl 與 cgroup 佈局皆以此為準）
ARCH=$(getprop ro.product.cpu.abi)
case "$ARCH" in
  arm64-v8a) ;;
  *)
    ui_print "! 不支援的架構：$ARCH"
    ui_print "! 本模組只提供 aarch64 二進位。"
    abort "! 安裝中止"
    ;;
esac

# 2) Android 版本：API >= 31（Android 12）才有穩定的 cgroup v2 freezer
SDK=$(getprop ro.build.version.sdk)
if [ -z "$SDK" ] || [ "$SDK" -lt 31 ]; then
  ui_print "! 需要 Android 12（API 31）以上，目前 API=$SDK"
  abort "! 安裝中止"
fi
ui_print "- Android API $SDK"

# 3) Root 管理器偵測（僅顯示；不支援的組合直接中止）
if [ -d /data/adb/ksu ]; then
  MGMT="KernelSU 系"
elif [ -d /data/adb/ap ] || [ -d /data/adb/fp ]; then
  MGMT="APatch / FolkPatch"
elif [ -d /data/adb/magisk ] || [ -f /data/adb/magisk.db ]; then
  MGMT="Magisk"
else
  ui_print "! 找不到支援的 root 管理器（KernelSU / APatch / Magisk）"
  abort "! 安裝中止"
fi
ui_print "- Root 管理器：$MGMT"

# 4) SELinux 模式（只記錄）
if [ -f /sys/fs/selinux/enforce ]; then
  ENFORCE=$(cat /sys/fs/selinux/enforce 2>/dev/null)
  ui_print "- SELinux enforce=$ENFORCE"
fi

# 5) 目錄與權限
rm -rf "$MODPATH/run"
mkdir -p "$MODPATH/run" "$MODPATH/state" "$MODPATH/logs"
chmod 0700 "$MODPATH/run" "$MODPATH/state" "$MODPATH/logs"
[ -d "$MODPATH/config" ] && chmod 0755 "$MODPATH/config"
[ -f "$MODPATH/config/protected_core.json" ] && chmod 0644 "$MODPATH/config/protected_core.json"

if [ -f "$MODPATH/bin/itombstoned" ]; then
  chmod 0755 "$MODPATH/bin/itombstoned"
else
  ui_print "! bin/itombstoned 不存在（zip 內容不完整）"
  abort "! 安裝中止"
fi

# 6.5) 可寫資料目錄（白名單／設定不放在模組目錄，避免更新時被覆蓋）
DATA=/data/adb/itombstone_pro
mkdir -p "$DATA/config" "$DATA/state" "$DATA/run" "$DATA/logs" 2>/dev/null
chmod 0755 "$DATA/config" 2>/dev/null
chmod 0700 "$DATA/state" "$DATA/run" "$DATA/logs" 2>/dev/null
# 若是舊版安裝（設定在模組目錄），複製到新位置（不覆蓋已存在的新檔）
for f in whitelist.json settings.json; do
  if [ -f "$MODPATH/config/$f" ] && [ ! -f "$DATA/config/$f" ]; then
    cp "$MODPATH/config/$f" "$DATA/config/$f" 2>/dev/null
  fi
done
[ -f "$DATA/config/settings.json" ] && chmod 0600 "$DATA/config/settings.json" 2>/dev/null

# 6) 第一次安裝：在可寫資料目錄寫入預設設定（monitor_only，契約 I5）
if [ ! -f "$DATA/config/settings.json" ]; then
  cat > "$DATA/config/settings.json" <<'JSON'
{"schema_version":2,"mode":"monitor_only","grace_seconds":10}
JSON
  chmod 0600 "$DATA/config/settings.json"
  ui_print "- 已建立預設 settings.json（僅監控模式）"
fi

# 7) WebUI 需要可讀
[ -d "$MODPATH/webroot" ] && chmod -R 0755 "$MODPATH/webroot"

ui_print "- 安裝完成：預設『僅監控模擬模式』，請先看過模擬結果再切積極模式"
