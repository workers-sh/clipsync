#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
OUT_DIR="${OUT_DIR:-$ROOT/dist}"

PROP_VERSION="$(grep -E '^version=' "$ROOT/ksu-module/module.prop" | head -n1 | cut -d= -f2-)"
VERSION="${VERSION:-${PROP_VERSION:-v0.0.0}}"

CARGO_VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/desktop/Cargo.toml" | head -n1)"
if [ "v$CARGO_VERSION" != "$PROP_VERSION" ]; then
  echo "ERROR: version mismatch: desktop v$CARGO_VERSION, module $PROP_VERSION" >&2
  exit 1
fi

BUILD_MODULE=1
BUILD_DESKTOP=1
for arg in "$@"; do
  case "$arg" in
    --module-only) BUILD_DESKTOP=0 ;;
    --desktop-only) BUILD_MODULE=0 ;;
    -h|--help)
      echo "Usage: $0 [--module-only | --desktop-only]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

WORK_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT

mkdir -p "$OUT_DIR"

resolve_android_sdk() {
  local sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
  if [ -z "${ANDROID_BUILD_TOOLS:-}" ]; then
    if [ -n "$sdk" ] && [ -d "$sdk/build-tools" ]; then
      ANDROID_BUILD_TOOLS="$(ls -1d "$sdk/build-tools"/* 2>/dev/null | sort -V | tail -n1)"
    elif [ -n "$sdk" ] && [ -d "$sdk/bt" ]; then
      ANDROID_BUILD_TOOLS="$(ls -1d "$sdk/bt"/* 2>/dev/null | sort -V | tail -n1)"
    fi
  fi

  if [ -z "${ANDROID_JAR:-}" ]; then
    if [ -n "$sdk" ] && [ -d "$sdk/platforms" ]; then
      local plat
      plat="$(ls -1d "$sdk/platforms"/android-* 2>/dev/null | sort -V | tail -n1)"
      [ -n "$plat" ] && ANDROID_JAR="$plat/android.jar"
    elif [ -n "$sdk" ] && [ -d "$sdk/pl" ]; then
      local plat
      plat="$(ls -1d "$sdk/pl"/android-* 2>/dev/null | sort -V | tail -n1)"
      [ -n "$plat" ] && ANDROID_JAR="$plat/android.jar"
    fi
  fi

  if [ -z "${ANDROID_BUILD_TOOLS:-}" ] || [ ! -x "$ANDROID_BUILD_TOOLS/d8" ]; then
    echo "ERROR: Android build-tools (d8) not found. Set ANDROID_HOME or ANDROID_BUILD_TOOLS." >&2
    exit 1
  fi
  if [ -z "${ANDROID_JAR:-}" ] || [ ! -f "$ANDROID_JAR" ]; then
    echo "ERROR: android.jar not found. Set ANDROID_HOME or ANDROID_JAR." >&2
    exit 1
  fi
}

if [ "$BUILD_MODULE" -eq 1 ]; then
  resolve_android_sdk

  echo "==> [Module 1/3] Compiling ClipSyncAndroid.java -> clipsync.dex..."
  DEX_WORK="$WORK_DIR/dex"
  mkdir -p "$DEX_WORK/classes" "$DEX_WORK/out"
  javac --release 11 -classpath "$ANDROID_JAR" -d "$DEX_WORK/classes" \
    "$ROOT/stubs/android/content/IOnPrimaryClipChangedListener.java" \
    "$ROOT/ClipProto.java" "$ROOT/ClipPeer.java" "$ROOT/ClipSyncAndroid.java"
  "$ANDROID_BUILD_TOOLS/d8" --min-api 29 --lib "$ANDROID_JAR" \
    --output "$DEX_WORK/out" \
    $(find "$DEX_WORK/classes" -name '*.class')
  mv "$DEX_WORK/out/classes.dex" "$OUT_DIR/clipsync.dex"
  ls -lh "$OUT_DIR/clipsync.dex"

  if [ -z "${VERSION_CODE:-}" ] && [[ "$VERSION" =~ ^v?([0-9]+)\.([0-9]+)\.([0-9]+) ]]; then
    VERSION_CODE=$((10#${BASH_REMATCH[1]} * 10000 + 10#${BASH_REMATCH[2]} * 100 + 10#${BASH_REMATCH[3]}))
  fi

  echo "==> [Module 2/3] Building the quick panel app..."
  (
    cd "$ROOT/android-app"
    ./gradlew --no-daemon --quiet assembleRelease \
      -Pclipsync.version="${VERSION#v}" -Pclipsync.versionCode="${VERSION_CODE:-1}"
  )
  cp -f "$ROOT/android-app/build/outputs/apk/release/ClipSync-release.apk" "$OUT_DIR/ClipSync.apk"
  ls -lh "$OUT_DIR/ClipSync.apk"

  echo "==> [Module 3/3] Packaging ClipSync-KSU-${VERSION}.zip..."
  STAGE="$WORK_DIR/stage"
  mkdir -p "$STAGE"
  cp -a "$ROOT/ksu-module/." "$STAGE/"
  rm -f "$STAGE/token.txt"
  cp -f "$OUT_DIR/clipsync.dex" "$OUT_DIR/ClipSync.apk" "$STAGE/"

  if [ -n "${VERSION:-}" ]; then
    sed "s/^version=.*/version=${VERSION}/" "$STAGE/module.prop" > "$STAGE/module.prop.tmp"
    mv "$STAGE/module.prop.tmp" "$STAGE/module.prop"
    if [ -n "${VERSION_CODE:-}" ]; then
      sed "s/^versionCode=.*/versionCode=${VERSION_CODE}/" "$STAGE/module.prop" > "$STAGE/module.prop.tmp"
      mv "$STAGE/module.prop.tmp" "$STAGE/module.prop"
    fi
  fi

  OUT_ZIP="$OUT_DIR/ClipSync-KSU-${VERSION}.zip"
  rm -f "$OUT_ZIP"
  (cd "$STAGE" && zip -r9 -o -X "$OUT_ZIP" . >/dev/null)
  ls -lh "$OUT_ZIP"
  echo "==> Done module: $OUT_ZIP"
fi

if [ "$BUILD_DESKTOP" -eq 1 ]; then
  echo "==> [Desktop] Building clipsync-desktop (Rust release)..."
  (
    cd "$ROOT/desktop"
    cargo build --release --locked
  )
  if [ -f "$ROOT/desktop/target/release/clipsync-desktop.exe" ]; then
    "$ROOT/package-windows.sh" "$OUT_DIR/ClipSync"
    echo "==> Done desktop: $OUT_DIR/ClipSync"
  else
    cp -f "$ROOT/desktop/target/release/clipsync-desktop" "$OUT_DIR/clipsync-desktop"
    ls -lh "$OUT_DIR/clipsync-desktop"
    echo "==> Done desktop: $OUT_DIR/clipsync-desktop"
  fi
fi
