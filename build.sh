#!/usr/bin/env bash
# build.sh — 交叉編譯並打包成可刷入的 KernelSU / APatch / Magisk zip。
#
# 用法：
#   ./build.sh                          # 預設 aarch64-unknown-linux-musl（靜態，推薦）
#   ./build.sh --target aarch64-linux-android
#   ./build.sh --no-zip                 # 只編譯
#
# 失敗時會印出「怎麼修」，不吞錯誤。
set -euo pipefail

cd "$(dirname "$0")"

TARGET="aarch64-unknown-linux-musl"
DO_ZIP=1
while [ $# -gt 0 ]; do
  case "$1" in
    --target) TARGET="${2:?--target 需要值}"; shift 2 ;;
    --no-zip) DO_ZIP=0; shift ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "未知參數：$1" >&2; exit 2 ;;
  esac
done

# ---------- 版本（單一來源：module.prop） ----------
PROP="module/module.prop"
[ -f "$PROP" ] || { echo "找不到 $PROP" >&2; exit 1; }
VERSION=$(sed -n 's/^version=//p' "$PROP" | head -n1)
VERSION_CODE=$(sed -n 's/^versionCode=//p' "$PROP" | head -n1)
echo "==> iTombstone Pro $VERSION ($VERSION_CODE)，目標 $TARGET"

# ---------- 工具鏈檢查 ----------
command -v cargo >/dev/null 2>&1 || {
  echo "找不到 cargo。請先安裝 Rust：https://rustup.rs" >&2; exit 1; }

if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
  echo "==> 安裝 Rust target：$TARGET"
  rustup target add "$TARGET" || {
    echo "無法安裝 target。請手動執行：rustup target add $TARGET" >&2; exit 1; }
fi

# musl 需要可用的連結器：優先 rust-lld（rustup 自帶），其次交叉 gcc，最後提示 zigbuild。
# rust-lld 的位置隨工具鏈而異（不同 host／channel／安裝方式都可能不同），
# 因此不寫死單一路徑：先找常見位置，再往 sysroot 全域搜尋。
find_rust_lld() {
  if [ -n "${RUST_LLD:-}" ] && [ -x "$RUST_LLD" ]; then
    printf '%s' "$RUST_LLD"; return 0
  fi
  if command -v rust-lld >/dev/null 2>&1; then
    command -v rust-lld; return 0
  fi
  local sysroot candidate
  sysroot="$(rustc --print sysroot 2>/dev/null)"
  for candidate in \
    "$sysroot/lib/rustlib/$(rustc -vV | awk "/host:/ {print $2}")/bin/rust-lld" \
    "$sysroot/lib/rustlib/x86_64-unknown-linux-gnu/bin/rust-lld" \
    "$sysroot/lib/rustlib/$(uname -m)-unknown-linux-gnu/bin/rust-lld"; do
    if [ -x "$candidate" ]; then printf '%s' "$candidate"; return 0; fi
  done
  # 最後手段：在 sysroot 內搜尋（不同 channel 的目錄名不一樣）
  candidate="$(find "$sysroot/lib/rustlib" -type f -name rust-lld 2>/dev/null | head -n1)"
  if [ -n "$candidate" ] && [ -x "$candidate" ]; then printf '%s' "$candidate"; return 0; fi
  return 1
}

RUST_LLD="$(find_rust_lld || true)"
BUILD_ARGS=()
case "$TARGET" in
  *musl*)
    if [ -n "$RUST_LLD" ] && [ -x "$RUST_LLD" ]; then
      export RUSTFLAGS="${RUSTFLAGS:-} -C linker=$RUST_LLD"
      echo "==> 使用 rust-lld（$RUST_LLD）"
    elif command -v aarch64-linux-musl-gcc >/dev/null 2>&1; then
      export CC_aarch64_unknown_linux_musl=aarch64-linux-musl-gcc
      echo "==> 使用 aarch64-linux-musl-gcc"
    else
      cat >&2 <<'MSG'
找不到 musl 連結器。三個選擇（任一）：
  1) 安裝 musl 交叉工具鏈（Debian/Ubuntu：apt install musl-tools gcc-aarch64-linux-gnu）
  2) 安裝 cargo-zigbuild 並改用：cargo zigbuild --release --target aarch64-unknown-linux-musl
  3) 改用 Android NDK：./build.sh --target aarch64-linux-android（需設定 NDK_HOME）
MSG
      exit 1
    fi
    ;;
  aarch64-linux-android)
    : "${NDK_HOME:?請設定 NDK_HOME（例如 \$ANDROID_NDK_HOME）}"
    CLANG="$NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android31-clang"
    [ -x "$CLANG" ] || { echo "找不到 NDK clang：$CLANG" >&2; exit 1; }
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CLANG"
    ;;
esac

# ---------- 編譯 ----------
echo "==> cargo build --release --target $TARGET"
cargo build --release --target "$TARGET" "${BUILD_ARGS[@]+"${BUILD_ARGS[@]}"}"

SRC="target/$TARGET/release/itombstoned"
[ -f "$SRC" ] || { echo "編譯產物不存在：$SRC" >&2; exit 1; }
strip "$SRC" 2>/dev/null || true

SIZE=$(wc -c < "$SRC")
LIMIT=1572864   # 1.5 MiB
echo "==> 二進位大小：$SIZE bytes（上限 $LIMIT）"
if [ "$SIZE" -gt "$LIMIT" ]; then
  echo "警告：超過 1.5 MiB，規格要求『與穩定性衝突時以穩定性優先』，但仍請檢查是否多帶了依賴。" >&2
fi

[ "$DO_ZIP" -eq 0 ] && { echo "==> 完成（未打包）"; exit 0; }

# ---------- 打包 ----------
DIST="dist"
STAGE="$DIST/stage"
rm -rf "$STAGE"
mkdir -p "$STAGE/bin" "$STAGE/config" "$STAGE/state" "$STAGE/run" "$STAGE/logs"

cp module/module.prop "$STAGE/"
cp module/customize.sh module/post-fs-data.sh module/service.sh module/uninstall.sh "$STAGE/"
cp -r module/META-INF "$STAGE/"
cp module/config/protected_core.json "$STAGE/config/"
cp -r webroot "$STAGE/webroot"
cp "$SRC" "$STAGE/bin/itombstoned"

chmod 0755 "$STAGE/bin/itombstoned" "$STAGE/customize.sh" "$STAGE/post-fs-data.sh" \
           "$STAGE/service.sh" "$STAGE/uninstall.sh"
chmod 0750 "$STAGE/META-INF/com/google/android/update-binary"
# webroot：目錄可進入、檔案可讀（a+rX 不會給檔案執行權限）
chmod -R a+rX "$STAGE/webroot"
chmod 0644 "$STAGE/module.prop" "$STAGE/config/protected_core.json"

ZIP="$DIST/itombstone_pro-$VERSION.zip"
rm -f "$ZIP"
if command -v zip >/dev/null 2>&1; then
  ( cd "$STAGE" && zip -qr "../$(basename "$ZIP")" . )
elif command -v python3 >/dev/null 2>&1; then
  # 沒有 zip 時用 python3 產生（保留 Unix 權限：bin 必須是可執行檔）
  echo "==> 找不到 zip，改用 python3 打包"
  python3 - "$STAGE" "$ZIP" <<'ZIPPY'
import os, sys, zipfile
stage, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zf:
    for root, _dirs, files in os.walk(stage):
        for name in files:
            full = os.path.join(root, name)
            rel = os.path.relpath(full, stage)
            info = zipfile.ZipInfo(rel)
            st = os.stat(full)
            info.external_attr = (st.st_mode & 0xFFFF) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            with open(full, "rb") as fh:
                zf.writestr(info, fh.read())
ZIPPY
else
  echo "找不到 zip 或 python3，無法打包。請安裝 zip（apt install zip）。" >&2
  exit 1
fi
rm -rf "$STAGE"
echo "==> 產物：$ZIP ($(wc -c < "$ZIP") bytes)"
echo "==> 刷入前提醒：模組預設為『僅監控模擬模式』，請先用 WebUI 看過模擬結果。"
