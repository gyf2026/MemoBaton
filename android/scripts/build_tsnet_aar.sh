#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BRIDGE_DIR="$ROOT/android/tsnet-bridge"
OUT_AAR="$ROOT/android/app/libs/memophin-tsnet.aar"

export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-/opt/homebrew/share/android-commandlinetools/ndk/27.2.12479018}"
export PATH="$(go env GOPATH)/bin:$PATH"

mkdir -p "$(dirname "$OUT_AAR")"
# gomobile records its module replacement directory even with -trimpath.
stage=$(mktemp -d /tmp/memobaton-tsnet.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
cp "$BRIDGE_DIR"/*.go "$BRIDGE_DIR"/go.mod "$BRIDGE_DIR"/go.sum "$stage/"
cd "$stage"
export GOFLAGS="${GOFLAGS:-} -trimpath"
go mod verify

echo "Building $OUT_AAR (android/arm64, 16KB page aligned)..."
CGO_LDFLAGS="-Wl,-z,max-page-size=16384" \
gomobile bind -v -target=android/arm64 -androidapi 26 \
  -javapkg=org.memophin.tsnet \
  -ldflags="-s -w" \
  -o "$stage/memophin-tsnet.aar" .

python3 "$ROOT/android/scripts/check_package.py" memophin-tsnet.aar
install -m 644 memophin-tsnet.aar "$OUT_AAR"

ls -lh "$OUT_AAR"
