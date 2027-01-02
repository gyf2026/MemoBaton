#!/bin/bash
# Install the current user's desktop app without touching hub data.
set -euo pipefail
fail() { echo "MemoBaton: $*" >&2; exit 1; }
usage() { echo 'Usage: bash install-macos.sh [--archive ZIP --sha256 HEX] [--applications DIRECTORY] [--wait-pid PID] [--relaunch]'; }
archive='' digest='' apps='' wait_pid='' relaunch=0
while (( $# )); do
  case "$1" in
    --archive) archive="${2:?missing ZIP}"; shift 2 ;;
    --sha256) digest="${2:?missing SHA-256}"; shift 2 ;;
    --applications) apps="${2:?missing directory}"; shift 2 ;;
    --wait-pid) wait_pid="${2:?missing PID}"; shift 2 ;;
    --relaunch) relaunch=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done
[[ $(uname -s) == Darwin ]] || fail 'Requires macOS.'
arch=$(uname -m)
if [[ $(sysctl -n hw.optional.arm64 2>/dev/null || true) == 1 ]]; then arch=arm64; fi
case "$arch" in arm64) asset=arm64 ;; x86_64) asset=x64 ;; *) fail "Unsupported CPU: $arch";; esac
if [[ -z "$apps" ]]; then
  apps=/Applications
  if [[ -e "$HOME/Applications/MemoBaton.app" || ! -w "$apps" ]]; then apps="$HOME/Applications"; fi
fi
mkdir -p "$apps"
apps=$(cd "$apps" && pwd -P)
target="$apps/MemoBaton.app"
work=$(mktemp -d "$apps/.memobaton-install.XXXXXXXX")
cleanup() {
  if [[ -e "$work/previous.app" ]]; then
    if [[ ! -e "$target" ]]; then mv "$work/previous.app" "$target" || return; fi
    if [[ -e "$work/previous.app" ]]; then echo "Previous copy: $work/previous.app" >&2; return; fi
  fi
  rm -rf "$work"
}
trap cleanup EXIT
base=https://github.com/gyf2026/MemoBaton/releases/latest/download
download() { curl --proto '=https' --proto-redir '=https' -fsSL --retry 2 "$base/$1" -o "$2"; }
if [[ -z "$archive" ]]; then
  [[ -z "$digest" ]] || fail 'Use --sha256 with --archive.'
  download SHA256SUMS.txt "$work/sums" || fail 'Cannot read the latest public release. Use a local ZIP and SHA-256 instead.'
  entry=$(awk -v arch="$asset" '$2 ~ ("^MemoBaton-macos-[A-Za-z0-9._+-]+-" arch "[.]zip$") {print $1, $2}' "$work/sums")
  [[ -n "$entry" && "$entry" != *$'\n'* ]] || fail 'Expected one matching macOS package.'
  read -r digest name <<<"$entry"
  archive="$work/download.zip"
  download "$name" "$archive"
fi
[[ -f "$archive" && "$digest" =~ ^[[:xdigit:]]{64}$ ]] || fail 'Supply the ZIP and its expected SHA-256.'
actual=$(shasum -a 256 <"$archive" | awk '{print $1}')
[[ "$actual" == "$(echo "$digest" | tr A-F a-f)" ]] || fail 'ZIP checksum mismatch.'
ditto -x -k "$archive" "$work/unpacked"
app="$work/unpacked/MemoBaton.app"
check_id() {
  [[ ! -L "$1" && $(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$1/Contents/Info.plist") == org.memobaton.desktop ]]
}
check_id "$app" || fail 'Invalid application bundle.'
codesign --verify --deep --strict "$app"
for file in MacOS/memobaton-desktop Resources/memobaton-server; do
  [[ -x "$app/Contents/$file" ]] || fail "Missing executable: $file"
  /usr/bin/file -b "$app/Contents/$file" | grep -q "$arch" || fail "Wrong CPU architecture: $file"
done
for file in AppIcon.icns web-dist/index.html mobile-dist/index.html libsherpa-onnx-c-api.dylib libonnxruntime.dylib; do
  [[ -s "$app/Contents/Resources/$file" ]] || fail "Missing resource: $file"
done
if [[ -n "$wait_pid" ]]; then
  for _ in $(seq 1 60); do
    kill -0 "$wait_pid" 2>/dev/null || break
    sleep 0.5
  done
fi
if [[ -e "$target" || -L "$target" ]]; then
  check_id "$target" || fail "Refusing to replace an unrelated item at $target"
  if /usr/sbin/lsof -t "$target/Contents/MacOS/memobaton-desktop" "$target/Contents/Resources/memobaton-server" >/dev/null 2>&1; then
    fail 'Quit MemoBaton before updating.'
  fi
  mv "$target" "$work/previous.app"
fi
mv "$app" "$target"
if [[ "$relaunch" -eq 1 ]]; then
  if ! open "$target"; then
    if [[ -d "$work/previous.app" ]]; then
      rm -rf "$target"
      mv "$work/previous.app" "$target"
    fi
    fail 'Updated app failed to launch; restored previous version.'
  fi
  sleep 2
  if ! pgrep -f "$target/Contents/MacOS/memobaton-desktop" >/dev/null 2>&1; then
    if [[ -d "$work/previous.app" ]]; then
      rm -rf "$target"
      mv "$work/previous.app" "$target"
    fi
    fail 'Updated app exited during startup; restored previous version.'
  fi
fi
if [[ -d "$work/previous.app" ]]; then rm -rf "$work/previous.app"; fi
echo "Installed: $target"
echo "To launch: open \"$target\""
