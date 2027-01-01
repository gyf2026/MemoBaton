#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
ANDROID_DIR="$ROOT/android"
RUST_DIR="$ROOT/rust"
MOBILE_DIR="$ROOT/frontend/mobile"
WEB_DIR="$ROOT/frontend/web"
OUT_SO="$ANDROID_DIR/app/src/main/jniLibs/arm64-v8a/libmemobaton_rust_server.so"
LEGACY_SO="$ANDROID_DIR/app/src/main/jniLibs/arm64-v8a/libmemophin_rust_server.so"
PREFERRED_NDK_VERSION="27.2.12479018"
ANDROID_API="${MEMOBATON_ANDROID_API:-${MEMOPHIN_ANDROID_API:-26}}"

FLAVOR="rustOnly"
BUILD_TYPE="debug"
SKIP_FRONTEND=0
SKIP_RUST=0

usage() {
  cat <<'EOF'
Usage: android/scripts/build_android_apk.sh [options]

Options:
  --flavor <rustOnly>   Build flavor to assemble (default: rustOnly)
  --build-type <debug|isolated|release>     Gradle build type (default: debug)
  --skip-frontend                  Reuse existing frontend/mobile/dist and frontend/web/dist
  --skip-rust                      Reuse existing staged libmemobaton_rust_server.so
  -h, --help                       Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --flavor)
      FLAVOR="${2:-}"
      shift 2
      ;;
    --build-type)
      BUILD_TYPE="${2:-}"
      shift 2
      ;;
    --skip-frontend)
      SKIP_FRONTEND=1
      shift
      ;;
    --skip-rust)
      SKIP_RUST=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: Unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$FLAVOR" in
  rustOnly) ;;
  *)
    echo "ERROR: Invalid --flavor '$FLAVOR' (expected rustOnly)" >&2
    exit 2
    ;;
esac

case "$BUILD_TYPE" in
  debug)
    GRADLE_TASK="assembleDebug"
    APK_SUBDIR="app/build/outputs/apk/debug"
    ;;
  isolated)
    GRADLE_TASK="assembleIsolated"
    APK_SUBDIR="app/build/outputs/apk/isolated"
    ;;
  release)
    GRADLE_TASK="assembleRelease"
    APK_SUBDIR="app/build/outputs/apk/release"
    ;;
  *)
    echo "ERROR: Invalid --build-type '$BUILD_TYPE' (expected debug, isolated or release)" >&2
    exit 2
    ;;
esac

find_ndk() {
  local candidates=()
  [[ -n "${ANDROID_NDK_HOME:-}" ]] && candidates+=("$ANDROID_NDK_HOME")
  [[ -n "${ANDROID_NDK_ROOT:-}" ]] && candidates+=("$ANDROID_NDK_ROOT")
  [[ -n "${ANDROID_HOME:-}" ]] && candidates+=("$ANDROID_HOME/ndk/$PREFERRED_NDK_VERSION")
  [[ -n "${ANDROID_SDK_ROOT:-}" ]] && candidates+=("$ANDROID_SDK_ROOT/ndk/$PREFERRED_NDK_VERSION")
  candidates+=(
    "/opt/homebrew/share/android-commandlinetools/ndk/$PREFERRED_NDK_VERSION"
    "/usr/local/share/android-commandlinetools/ndk/$PREFERRED_NDK_VERSION"
    "$HOME/Library/Android/sdk/ndk/$PREFERRED_NDK_VERSION"
    "$HOME/Android/Sdk/ndk/$PREFERRED_NDK_VERSION"
  )

  for dir in "${candidates[@]}"; do
    if [[ -d "$dir/toolchains/llvm/prebuilt" ]]; then
      echo "$dir"
      return 0
    fi
  done

  # Fallback: pick highest sorted NDK version under known SDK roots.
  local sdk_roots=()
  [[ -n "${ANDROID_HOME:-}" ]] && sdk_roots+=("$ANDROID_HOME/ndk")
  [[ -n "${ANDROID_SDK_ROOT:-}" ]] && sdk_roots+=("$ANDROID_SDK_ROOT/ndk")
  sdk_roots+=(
    "/opt/homebrew/share/android-commandlinetools/ndk"
    "/usr/local/share/android-commandlinetools/ndk"
    "$HOME/Library/Android/sdk/ndk"
    "$HOME/Android/Sdk/ndk"
  )
  for ndk_parent in "${sdk_roots[@]}"; do
    if [[ -d "$ndk_parent" ]]; then
      local latest
      latest="$(find "$ndk_parent" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -n 1 || true)"
      if [[ -n "$latest" && -d "$latest/toolchains/llvm/prebuilt" ]]; then
        echo "$latest"
        return 0
      fi
    fi
  done
  return 1
}

find_ndk_host_bin() {
  local ndk_dir="$1"
  local prebuilt="$ndk_dir/toolchains/llvm/prebuilt"
  for host in darwin-arm64 darwin-x86_64 linux-x86_64; do
    if [[ -d "$prebuilt/$host/bin" ]]; then
      echo "$prebuilt/$host/bin"
      return 0
    fi
  done
  local first
  first="$(find "$prebuilt" -mindepth 1 -maxdepth 1 -type d | head -n 1 || true)"
  if [[ -n "$first" && -d "$first/bin" ]]; then
    echo "$first/bin"
    return 0
  fi
  return 1
}

verify_elf_so() {
  local so_path="$1"
  local readelf_bin="$2"
  echo "Verifying ELF binary: $so_path"
  if [[ ! -s "$so_path" ]]; then
    echo "ERROR: Native binary missing or empty: $so_path" >&2
    exit 1
  fi

  local header
  header="$("$readelf_bin" -h "$so_path")"
  if ! grep -q "ELF64" <<<"$header"; then
    echo "ERROR: Expected ELF64 binary at $so_path" >&2
    exit 1
  fi
  if ! grep -q "AArch64" <<<"$header"; then
    echo "ERROR: Expected AArch64 binary at $so_path" >&2
    exit 1
  fi

  local dyn
  dyn="$("$readelf_bin" -d "$so_path" | grep '(NEEDED)' || true)"
  echo "$dyn"
  if grep -qE 'libc\.so\.6|libgcc_s\.so|libstdc\+\+\.so\.6' <<<"$dyn"; then
    echo "ERROR: Host glibc/libgcc dependency detected in Android binary!" >&2
    exit 1
  fi
}

verify_apk_contents() {
  local apk_path="$1"
  local flavor_name="$2"
  echo "Verifying APK ($flavor_name): $apk_path"
  if [[ ! -f "$apk_path" ]]; then
    echo "ERROR: Expected APK not found: $apk_path" >&2
    exit 1
  fi

  local listing
  listing="$(unzip -Z1 "$apk_path")"

  if ! grep -qx 'assets/mobile/index.html' <<<"$listing"; then
    echo "ERROR: APK missing assets/mobile/index.html" >&2
    exit 1
  fi
  if ! grep -qx 'assets/web/index.html' <<<"$listing"; then
    echo "ERROR: APK missing assets/web/index.html" >&2
    exit 1
  fi
  if ! grep -qx 'lib/arm64-v8a/libmemobaton_rust_server.so' <<<"$listing"; then
    echo "ERROR: APK missing lib/arm64-v8a/libmemobaton_rust_server.so" >&2
    exit 1
  fi

  if [[ "$flavor_name" == "rustOnly" ]]; then
    local forbidden
    forbidden="$(grep -iE '(chaquopy|libpython)' <<<"$listing" || true)"
    if [[ -n "$forbidden" ]]; then
      echo "ERROR: pureRust APK unexpectedly contains Python/Chaquopy entries:" >&2
      echo "$forbidden" >&2
      exit 1
    fi
    echo "PASS: rustOnly APK contains ZERO chaquopy/libpython entries."
  fi

  local size_bytes sha
  size_bytes="$(wc -c < "$apk_path" | tr -d ' ')"
  if command -v shasum >/dev/null 2>&1; then
    sha="$(shasum -a 256 "$apk_path" | awk '{print $1}')"
  elif command -v sha256sum >/dev/null 2>&1; then
    sha="$(sha256sum "$apk_path" | awk '{print $1}')"
  else
    sha="unavailable"
  fi
  echo "APK ready: $apk_path (${size_bytes} bytes, sha256=${sha})"
}

# Step 1: Build mobile and web frontend assets.
if [[ "$SKIP_FRONTEND" -eq 0 ]]; then
  echo "==> Building frontend/mobile..."
  if [[ ! -d "$MOBILE_DIR/node_modules" ]]; then
    (cd "$MOBILE_DIR" && npm ci)
  fi
  (cd "$MOBILE_DIR" && npm run build)

  echo "==> Building frontend/web..."
  if [[ ! -d "$WEB_DIR/node_modules" ]]; then
    (cd "$WEB_DIR" && npm ci)
  fi
  (cd "$WEB_DIR" && npm run build)
fi
if [[ ! -f "$MOBILE_DIR/dist/index.html" ]]; then
  echo "ERROR: Missing $MOBILE_DIR/dist/index.html (build frontend/mobile first)" >&2
  exit 1
fi
if [[ ! -f "$WEB_DIR/dist/index.html" ]]; then
  echo "ERROR: Missing $WEB_DIR/dist/index.html (build frontend/web first)" >&2
  exit 1
fi

# Step 2: Cross-compile Memo Core and stage into jniLibs.
NDK_DIR="$(find_ndk || true)"
if [[ -z "$NDK_DIR" ]]; then
  echo "ERROR: Could not locate Android NDK (tried ANDROID_NDK_HOME, ANDROID_HOME, /opt/homebrew/share/android-commandlinetools/ndk/$PREFERRED_NDK_VERSION)." >&2
  exit 1
fi
NDK_BIN="$(find_ndk_host_bin "$NDK_DIR" || true)"
if [[ -z "$NDK_BIN" ]]; then
  echo "ERROR: Could not locate LLVM prebuilt bin dir under $NDK_DIR" >&2
  exit 1
fi
READELF_BIN="$NDK_BIN/llvm-readelf"
if [[ ! -x "$READELF_BIN" ]]; then
  echo "ERROR: llvm-readelf not found at $READELF_BIN" >&2
  exit 1
fi
echo "==> Using NDK: $NDK_DIR"

if [[ "$SKIP_RUST" -eq 0 ]]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "ERROR: cargo not found on PATH" >&2
    exit 1
  fi
  if ! rustup target list --installed | grep -qx 'aarch64-linux-android'; then
    echo "ERROR: Rust target aarch64-linux-android is not installed (run: rustup target add aarch64-linux-android)" >&2
    exit 1
  fi
  CC_BIN="$NDK_BIN/aarch64-linux-android${ANDROID_API}-clang"
  CXX_BIN="$NDK_BIN/aarch64-linux-android${ANDROID_API}-clang++"
  AR_BIN="$NDK_BIN/llvm-ar"
  if [[ ! -x "$CC_BIN" ]]; then
    echo "ERROR: NDK clang wrapper not found at $CC_BIN" >&2
    exit 1
  fi

  echo "==> Cross-compiling memobaton-server (aarch64-linux-android, release)..."
  (
    cd "$RUST_DIR"
    export CC_aarch64_linux_android="$CC_BIN"
    export CXX_aarch64_linux_android="$CXX_BIN"
    export AR_aarch64_linux_android="$AR_BIN"
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_BIN"
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="${CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS:-} -C link-arg=-Wl,-z,max-page-size=16384"
    # Keep source and Cargo registry paths out of panic locations.
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="$CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS --remap-path-prefix=$HOME=/build"
    cargo build --locked --release --target aarch64-linux-android -p memobaton-server
  )

  TARGET_ROOT="${CARGO_TARGET_DIR:-$RUST_DIR/target}"
  BUILT_BIN="$TARGET_ROOT/aarch64-linux-android/release/memobaton-server"
  if [[ ! -f "$BUILT_BIN" ]]; then
    echo "ERROR: Expected built binary not found: $BUILT_BIN" >&2
    exit 1
  fi
  mkdir -p "$(dirname "$OUT_SO")"
  rm -f "$LEGACY_SO"
  cp "$BUILT_BIN" "$OUT_SO"
  chmod 755 "$OUT_SO"
fi

verify_elf_so "$OUT_SO" "$READELF_BIN"

# Step 3: Build requested APK flavor(s).
build_one_flavor() {
  local flavor_name="$1"
  local -a gradle_args=()
  gradle_args+=(":app:${GRADLE_TASK}")

  echo "==> Running Gradle ($flavor_name): ./gradlew ${gradle_args[*]}"
  (cd "$ANDROID_DIR" && ./gradlew "${gradle_args[@]}")

  local built_apk="$ANDROID_DIR/$APK_SUBDIR/memobaton-${flavor_name}-${BUILD_TYPE}.apk"
  if [[ ! -f "$built_apk" && "$BUILD_TYPE" == "release" ]]; then
    for candidate in \
      "$ANDROID_DIR/$APK_SUBDIR/memobaton-${flavor_name}-release-unsigned.apk" \
      "$ANDROID_DIR/$APK_SUBDIR/app-release.apk" \
      "$ANDROID_DIR/$APK_SUBDIR/app-release-unsigned.apk"; do
      if [[ -f "$candidate" ]]; then
        built_apk="$candidate"
        break
      fi
    done
  elif [[ ! -f "$built_apk" && "$BUILD_TYPE" == "debug" ]]; then
    local default_debug="$ANDROID_DIR/$APK_SUBDIR/app-debug.apk"
    if [[ -f "$default_debug" ]]; then
      built_apk="$default_debug"
    fi
  fi

  verify_apk_contents "$built_apk" "$flavor_name"

  local named_apk="$ANDROID_DIR/app/build/outputs/memobaton-${flavor_name}-${BUILD_TYPE}.apk"
  mkdir -p "$(dirname "$named_apk")"
  cp "$built_apk" "$named_apk"
  echo "Copied artifact: $named_apk"
}

build_one_flavor "$FLAVOR"
