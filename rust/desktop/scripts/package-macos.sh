#!/usr/bin/env bash
set -euo pipefail

# Packages a self-contained macOS .app bundle containing:
# - Contents/MacOS/memobaton-desktop
# - Contents/Resources/memobaton-server
# - Contents/Resources/libsherpa-onnx-c-api.dylib
# - Contents/Resources/libonnxruntime.dylib
# - Contents/Resources/AppIcon.icns
# - Contents/Resources/tray-template.png
# - Contents/Resources/web-dist/ (official frontend/web/dist)
# - Contents/Resources/mobile-dist/ (official frontend/mobile/dist)
# - Contents/Info.plist (with NSMicrophoneUsageDescription & CFBundleIconFile)
#
# Performs code signing (ad-hoc "-" by default, configurable via --sign-identity),
# verifies with `codesign --verify --deep --strict`, and optionally creates
# `MemoBaton-macos-<arch>.zip` + `SHA256SUMS`.
#
# Usage:
#   ./package-macos.sh [--out <dir>] [--skip-build] [--dry-run] [--version <ver>]
#                      [--sign-identity <id>] [--zip] [--arch <arch>]
#                      [--server-bin <path>] [--desktop-bin <path>] [--web-dist <path>]
#                      [--mobile-dist <path>]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DESKTOP_WS="$(cd "$SCRIPT_DIR/.." && pwd)"
RUST_WS="$(cd "$DESKTOP_WS/.." && pwd)"
REPO_ROOT="$(cd "$RUST_WS/.." && pwd)"

SHERPA_VERSION="v1.12.7"
SHERPA_ARCHIVE_NAME="sherpa-onnx-${SHERPA_VERSION}-osx-universal2-shared-no-tts"
SHERPA_TARBALL_NAME="${SHERPA_ARCHIVE_NAME}.tar.bz2"
SHERPA_URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/${SHERPA_VERSION}/${SHERPA_TARBALL_NAME}"
SHERPA_CACHE_DIR="$DESKTOP_WS/target/vendor-sherpa-${SHERPA_VERSION}"
SHERPA_TARBALL="$SHERPA_CACHE_DIR/$SHERPA_TARBALL_NAME"
SHERPA_EXTRACT_DIR="$SHERPA_CACHE_DIR/$SHERPA_ARCHIVE_NAME"
SHERPA_LIB_DIR="$SHERPA_EXTRACT_DIR/lib"

OUT_DIR="$DESKTOP_WS/dist"
SKIP_BUILD=0
DRY_RUN=0
MAKE_ZIP=0
MOBILE_DIST="$REPO_ROOT/frontend/mobile/dist"
VERSION="1.0.0"
SIGN_IDENTITY="-"
ARCH="$(uname -m)"
SERVER_BIN_OVERRIDE=""
DESKTOP_BIN_OVERRIDE=""
WEB_DIST_OVERRIDE=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) OUT_DIR="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --version) VERSION="$2"; shift 2 ;;
    --sign-identity) SIGN_IDENTITY="$2"; shift 2 ;;
    --zip) MAKE_ZIP=1; shift ;;
    --arch) ARCH="$2"; shift 2 ;;
    --server-bin) SERVER_BIN_OVERRIDE="$2"; shift 2 ;;
    --desktop-bin) DESKTOP_BIN_OVERRIDE="$2"; shift 2 ;;
    --web-dist) WEB_DIST_OVERRIDE="$2"; shift 2 ;;
    --mobile-dist) MOBILE_DIST="$2"; shift 2 ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

APP_DIR="$OUT_DIR/MemoBaton.app"
WEB_DIST="${WEB_DIST_OVERRIDE:-$REPO_ROOT/frontend/web/dist}"
ASSETS_DIR="$DESKTOP_WS/assets"
PROFILE="release"

SERVER_BIN="${SERVER_BIN_OVERRIDE:-$RUST_WS/target/$PROFILE/memobaton-server}"
DESKTOP_BIN="${DESKTOP_BIN_OVERRIDE:-$DESKTOP_WS/target/$PROFILE/memobaton-desktop}"

if [[ "$SKIP_BUILD" -eq 1 ]]; then
  if [[ -z "$SERVER_BIN_OVERRIDE" && ! -f "$SERVER_BIN" && -f "$RUST_WS/target/debug/memobaton-server" ]]; then
    SERVER_BIN="$RUST_WS/target/debug/memobaton-server"
  fi
  if [[ -z "$DESKTOP_BIN_OVERRIDE" && ! -f "$DESKTOP_BIN" && -f "$DESKTOP_WS/target/debug/memobaton-desktop" ]]; then
    DESKTOP_BIN="$DESKTOP_WS/target/debug/memobaton-desktop"
  fi
fi

ZIP_NAME="MemoBaton-macos-${ARCH}.zip"
ZIP_PATH="$OUT_DIR/$ZIP_NAME"

echo "Bundle plan:"
echo "  app:           $APP_DIR"
echo "  desktop:       $DESKTOP_BIN"
echo "  server:        $SERVER_BIN"
echo "  web-dist:      $WEB_DIST"
echo "  mobile-dist:   $MOBILE_DIST"
echo "  assets:        $ASSETS_DIR"
echo "  sherpa-libs:   $SHERPA_CACHE_DIR"
echo "  version:       $VERSION"
echo "  arch:          $ARCH"
echo "  sign-identity: $SIGN_IDENTITY"
echo "  zip:           $MAKE_ZIP ($ZIP_PATH)"

check_dist() {
  local dir="$1" mount="$2" asset has_js=0
  [[ -s "$dir/index.html" ]] || { echo "missing $dir/index.html" >&2; exit 1; }
  while IFS= read -r asset; do
    case "$asset" in
      "$mount"*) asset="${asset#"$mount"}" ;;
      /*|*:*|*../*) echo "invalid asset for $mount: $asset" >&2; exit 1 ;;
    esac
    [[ -s "$dir/$asset" ]] || { echo "missing $dir/$asset" >&2; exit 1; }
    if [[ "$asset" == *.js ]]; then has_js=1; fi
  done < <(grep -Eo '(src|href)="[^"]+"' "$dir/index.html" | cut -d'"' -f2)
  [[ "$has_js" == 1 ]] || { echo "missing built JS in $dir/index.html" >&2; exit 1; }
}

check_dist "$WEB_DIST" /
check_dist "$MOBILE_DIST" /mobile/
[[ -f "$ASSETS_DIR/AppIcon.icns" ]] || { echo "missing icon: $ASSETS_DIR/AppIcon.icns" >&2; exit 1; }
[[ -f "$ASSETS_DIR/tray-template.png" ]] || { echo "missing tray icon: $ASSETS_DIR/tray-template.png" >&2; exit 1; }

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "[dry-run] validated web assets; no files written"
  if [[ -f "$SHERPA_LIB_DIR/libsherpa-onnx-c-api.dylib" && -f "$SHERPA_LIB_DIR/libonnxruntime.dylib" ]]; then
    echo "[dry-run] sherpa-onnx libs cached at $SHERPA_LIB_DIR"
  else
    echo "[dry-run] sherpa-onnx libs will be downloaded from $SHERPA_URL"
  fi
  exit 0
fi

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  if [[ -z "$SERVER_BIN_OVERRIDE" ]]; then
    echo "Building memobaton-server (release)..."
    (cd "$RUST_WS" && cargo build --release --locked --bin memobaton-server)
  fi
  if [[ -z "$DESKTOP_BIN_OVERRIDE" ]]; then
    echo "Building memobaton-desktop (release)..."
    (cd "$DESKTOP_WS" && cargo build --release --locked --bin memobaton-desktop)
  fi
fi

[[ -f "$SERVER_BIN" ]] || { echo "missing memobaton-server: $SERVER_BIN" >&2; exit 1; }
[[ -f "$DESKTOP_BIN" ]] || { echo "missing memobaton-desktop: $DESKTOP_BIN" >&2; exit 1; }
mkdir -p "$SHERPA_CACHE_DIR"
if [[ ! -f "$SHERPA_LIB_DIR/libsherpa-onnx-c-api.dylib" || ! -f "$SHERPA_LIB_DIR/libonnxruntime.dylib" ]]; then
  if [[ ! -f "$SHERPA_TARBALL" ]]; then
    echo "Downloading sherpa-onnx ${SHERPA_VERSION} universal2 shared libs..."
    curl -fsSL -o "${SHERPA_TARBALL}.tmp" "$SHERPA_URL"
    mv "${SHERPA_TARBALL}.tmp" "$SHERPA_TARBALL"
  fi
  echo "415500eb1646d0994a2a87d0af1565e8acd9dd93a41a7296741a15b22e534cd3  $SHERPA_TARBALL" | shasum -a 256 -c -
  echo "Extracting sherpa-onnx ${SHERPA_VERSION} to $SHERPA_CACHE_DIR..."
  tar -xjf "$SHERPA_TARBALL" -C "$SHERPA_CACHE_DIR"
fi
[[ -f "$SHERPA_LIB_DIR/libsherpa-onnx-c-api.dylib" ]] || { echo "missing libsherpa-onnx-c-api.dylib in $SHERPA_LIB_DIR" >&2; exit 1; }
[[ -f "$SHERPA_LIB_DIR/libonnxruntime.dylib" ]] || { echo "missing libonnxruntime.dylib in $SHERPA_LIB_DIR" >&2; exit 1; }

MACH_ARCH="${ARCH/x64/x86_64}"
for binary in "$SERVER_BIN" "$DESKTOP_BIN" "$SHERPA_LIB_DIR/libsherpa-onnx-c-api.dylib" "$SHERPA_LIB_DIR/libonnxruntime.dylib"; do
  lipo "$binary" -verify_arch "$MACH_ARCH" || { echo "missing $MACH_ARCH in $binary" >&2; exit 1; }
done

mkdir -p "$OUT_DIR"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources/web-dist"

cp "$DESKTOP_BIN" "$APP_DIR/Contents/MacOS/memobaton-desktop"
cp "$SERVER_BIN" "$APP_DIR/Contents/Resources/memobaton-server"
cp "$SCRIPT_DIR/install-macos.sh" "$APP_DIR/Contents/Resources/install-macos.sh"
cp "$ASSETS_DIR/AppIcon.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
cp "$ASSETS_DIR/tray-template.png" "$APP_DIR/Contents/Resources/tray-template.png"
chmod +x "$APP_DIR/Contents/MacOS/memobaton-desktop" "$APP_DIR/Contents/Resources/memobaton-server" "$APP_DIR/Contents/Resources/install-macos.sh"
cp "$REPO_ROOT/LICENSE" "$REPO_ROOT/NOTICE" "$REPO_ROOT/THIRD_PARTY.txt" "$APP_DIR/Contents/Resources/"
cp -R "$MOBILE_DIST" "$APP_DIR/Contents/Resources/mobile-dist"
cp -R "$WEB_DIST/"* "$APP_DIR/Contents/Resources/web-dist/"

SHERPA_DST="$APP_DIR/Contents/Resources/libsherpa-onnx-c-api.dylib"
ORT_DST="$APP_DIR/Contents/Resources/libonnxruntime.dylib"

echo "Bundling sherpa-onnx and ONNX Runtime dylibs..."
cp -L "$SHERPA_LIB_DIR/libsherpa-onnx-c-api.dylib" "$SHERPA_DST"
cp -L "$SHERPA_LIB_DIR/libonnxruntime.dylib" "$ORT_DST"
chmod u+w "$SHERPA_DST" "$ORT_DST"

# Ensure both dylibs resolve cleanly via @loader_path without DYLD_LIBRARY_PATH.
# sherpa-onnx v1.12.7 references @rpath/libonnxruntime.1.17.1.dylib; rewrite to
# @loader_path/libonnxruntime.dylib so we ship a single dereferenced ORT dylib.
install_name_tool -id "@loader_path/libonnxruntime.dylib" "$ORT_DST"
install_name_tool -id "@loader_path/libsherpa-onnx-c-api.dylib" "$SHERPA_DST"
ORT_DEP="$(otool -L "$SHERPA_DST" | awk '/libonnxruntime/ && !/libsherpa-onnx/ { print $1; exit }')"
[[ -n "$ORT_DEP" ]] || { echo "missing ONNX Runtime dependency in $SHERPA_DST" >&2; exit 1; }
if [[ "$ORT_DEP" != "@loader_path/libonnxruntime.dylib" ]]; then
  install_name_tool -change "$ORT_DEP" "@loader_path/libonnxruntime.dylib" "$SHERPA_DST"
fi
if ! otool -l "$SHERPA_DST" | grep "path @loader_path" >/dev/null; then
  install_name_tool -add_rpath "@loader_path" "$SHERPA_DST"
fi
if otool -L "$SHERPA_DST" | grep -q "libonnxruntime\.1\."; then
  echo "ERROR: libsherpa-onnx-c-api.dylib still references versioned libonnxruntime:" >&2
  otool -L "$SHERPA_DST" >&2
  exit 1
fi

cat > "$APP_DIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>MemoBaton</string>
  <key>CFBundleDisplayName</key>
  <string>MemoBaton</string>
  <key>CFBundleIdentifier</key>
  <string>org.memobaton.desktop</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleExecutable</key>
  <string>memobaton-desktop</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
  <key>CFBundleLocalizations</key>
  <array>
    <string>en</string>
    <string>zh_CN</string>
  </array>
  <key>NSMicrophoneUsageDescription</key>
  <string>MemoBaton captures microphone audio only when you explicitly enable local recording.</string>
</dict>
</plist>
PLIST

mkdir -p "$APP_DIR/Contents/Resources/en.lproj" "$APP_DIR/Contents/Resources/zh-Hans.lproj"
cat > "$APP_DIR/Contents/Resources/en.lproj/InfoPlist.strings" <<'STRINGS'
"CFBundleDisplayName" = "MemoBaton";
"CFBundleName" = "MemoBaton";
"NSMicrophoneUsageDescription" = "MemoBaton captures microphone audio only when you explicitly enable local recording.";
STRINGS
cat > "$APP_DIR/Contents/Resources/zh-Hans.lproj/InfoPlist.strings" <<'STRINGS'
"CFBundleDisplayName" = "续记";
"CFBundleName" = "续记";
"NSMicrophoneUsageDescription" = "仅在你主动开启本机录音时，续记才会使用麦克风采集音频。";
STRINGS

if command -v codesign >/dev/null 2>&1; then
  echo "Signing bundle with identity: $SIGN_IDENTITY"
  codesign --force --sign "$SIGN_IDENTITY" "$ORT_DST"
  codesign --force --sign "$SIGN_IDENTITY" "$SHERPA_DST"
  codesign --force --sign "$SIGN_IDENTITY" "$APP_DIR/Contents/Resources/memobaton-server"
  codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_DIR"
  codesign --verify --deep --strict "$APP_DIR"
  echo "codesign verification passed"
else
  echo "WARNING: codesign not found; skipping macOS code signing" >&2
fi

CHECKSUM_TARGETS=()
while IFS= read -r file; do CHECKSUM_TARGETS+=("$file"); done < <(
  cd "$OUT_DIR" && find MemoBaton.app -type f | LC_ALL=C sort
)

if [[ "$MAKE_ZIP" -eq 1 ]]; then
  rm -f "$ZIP_PATH"
  echo "Creating archive: $ZIP_PATH"
  if command -v ditto >/dev/null 2>&1; then
    ditto -c -k --sequesterRsrc --keepParent "$APP_DIR" "$ZIP_PATH"
  else
    (cd "$OUT_DIR" && zip -r -y "$ZIP_NAME" "MemoBaton.app" >/dev/null)
  fi
  CHECKSUM_TARGETS+=("$ZIP_NAME")
fi

(cd "$OUT_DIR" && shasum -a 256 "${CHECKSUM_TARGETS[@]}" > "SHA256SUMS")
cp "$OUT_DIR/SHA256SUMS" "$OUT_DIR/MemoBaton.app.sha256"

echo "Packaged: $APP_DIR"
if [[ "$MAKE_ZIP" -eq 1 ]]; then
  echo "Archive:  $ZIP_PATH"
fi
echo "Checksums: $OUT_DIR/SHA256SUMS"
