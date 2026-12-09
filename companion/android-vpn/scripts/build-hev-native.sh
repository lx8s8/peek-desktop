#!/usr/bin/env bash
set -euo pipefail

# 使用 Android NDK 从官方开源仓库编译 hev-socks5-tunnel 原生库（arm64-v8a / armeabi-v7a / x86_64），
# 并通过 PKGNAME / CLSNAME 精确绑定至 dev.peek.companion.vpn.TProxyBridge。

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
JNI_OUT="$ROOT_DIR/app/src/main/jniLibs"
WORK_DIR="${RUNNER_TEMP:-/tmp}/peek-hev-build"
HEV_REPO="https://github.com/heiher/hev-socks5-tunnel.git"
HEV_TAG="${HEV_TAG:-2.14.4}"

# 自动定位本机或 CI 的 Android NDK（优先选择 27/28/29 稳定 LTS，同时完全兼容 30+）
NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [ -z "$NDK_DIR" ] && [ -n "${ANDROID_HOME:-}" ] && [ -d "$ANDROID_HOME/ndk" ]; then
  NDK_DIR="$(ls -d "$ANDROID_HOME/ndk"/2[789].* "$ANDROID_HOME/ndk"/* 2>/dev/null | head -n 1 || true)"
fi
if [ -z "$NDK_DIR" ] && [ -d "$HOME/Library/Android/sdk/ndk" ]; then
  NDK_DIR="$(ls -d "$HOME/Library/Android/sdk/ndk"/* 2>/dev/null | sort -V | tail -n 1 || true)"
fi
if [ -z "$NDK_DIR" ] || [ ! -x "$NDK_DIR/ndk-build" ]; then
  echo "未找到可用的 Android NDK (ndk-build)，请设置 ANDROID_NDK_HOME" >&2
  exit 1
fi

echo "使用 NDK: $NDK_DIR"
rm -rf "$WORK_DIR"
mkdir -p "$WORK_DIR"

if ! git clone --depth 1 --branch "$HEV_TAG" --recursive "$HEV_REPO" "$WORK_DIR/jni"; then
  echo "拉取指定标签 $HEV_TAG 失败，回退至默认主干分支"
  rm -rf "$WORK_DIR/jni"
  git clone --depth 1 --recursive "$HEV_REPO" "$WORK_DIR/jni"
fi

# 修复 Android NDK r30+ / Clang 20+ 下 Bionic 预先定义 `#define errno (*__errno())`
# 导致 lwIP 中 `#include LWIP_ERRNO_INCLUDE` 展开为 `<(*__errno()).h>` 的编译错误。
LWIP_ERRNO_H="$WORK_DIR/jni/third-part/lwip/src/include/lwip/errno.h"
if [ -f "$LWIP_ERRNO_H" ]; then
  python3 - "$LWIP_ERRNO_H" <<'PY'
import sys
path = sys.argv[1]
with open(path, "r", encoding="utf-8") as f:
    src = f.read()
patched = src.replace("#include LWIP_ERRNO_INCLUDE", "#include <errno.h>")
if patched != src:
    with open(path, "w", encoding="utf-8") as f:
        f.write(patched)
    print("已修补 lwip/errno.h 以兼容 Android NDK r30+ Clang 预处理规则")
PY
fi

cat > "$WORK_DIR/jni/Application.mk" <<'EOF'
APP_ABI := arm64-v8a armeabi-v7a x86_64
APP_PLATFORM := android-24
APP_OPTIM := release
APP_CFLAGS := -DPKGNAME=dev/peek/companion/vpn -DCLSNAME=TProxyBridge
EOF

JOBS="$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)"
rm -rf "$JNI_OUT"
mkdir -p "$JNI_OUT"

"$NDK_DIR/ndk-build" \
  NDK_PROJECT_PATH="$WORK_DIR" \
  APP_BUILD_SCRIPT="$WORK_DIR/jni/Android.mk" \
  NDK_APPLICATION_MK="$WORK_DIR/jni/Application.mk" \
  NDK_LIBS_OUT="$JNI_OUT" \
  APP_MODULES=hev-socks5-tunnel \
  -j"$JOBS"

for abi in arm64-v8a armeabi-v7a x86_64; do
  if [ ! -f "$JNI_OUT/$abi/libhev-socks5-tunnel.so" ]; then
    echo "缺少原生库产物: $JNI_OUT/$abi/libhev-socks5-tunnel.so" >&2
    exit 1
  fi
  ls -lh "$JNI_OUT/$abi/libhev-socks5-tunnel.so"
done

rm -rf "$WORK_DIR"
