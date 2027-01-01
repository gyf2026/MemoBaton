#!/usr/bin/env bash
# Install MemoBaton Memo Core (memobaton-server) + desktop and mobile Web (web-dist/, mobile-dist/)
# into a clean isolated prefix on macOS or Linux.
#
# Does NOT touch the legacy Python deployment, data directory, or port 8765.
# Preserves existing <data-dir> contents on upgrade/reinstall (including legacy
# ~/.local/share/memophin-rust installations and memophin.sqlite3 databases).
# Runtime requires ZERO dev tools (no Rust, Node, or Python needed).
#
# Usage:
#   ./rust/scripts/install-rust.sh [--bundle DIR | --build] [--prefix DIR] [--data-dir DIR]
#                                  [--bin-dir DIR] [--port PORT] [--backup-before-upgrade]
#                                  [--init]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

NEW_DEFAULT_PREFIX="$HOME/.local/share/memobaton-rust"
LEGACY_DEFAULT_PREFIX="$HOME/.local/share/memophin-rust"
PREFIX=""
PREFIX_EXPLICIT=0
if [[ -n "${MEMOBATON_RUST_PREFIX:-}" ]]; then
  PREFIX="$MEMOBATON_RUST_PREFIX"
  PREFIX_EXPLICIT=1
elif [[ -n "${MEMOPHIN_RUST_PREFIX:-}" ]]; then
  PREFIX="$MEMOPHIN_RUST_PREFIX"
  PREFIX_EXPLICIT=1
fi
DATA_DIR=""
BIN_DIR=""
BUNDLE_DIR=""
DO_BUILD=0
DO_BACKUP=0
DO_INIT=0
PORT="8766"

usage() {
  cat <<'EOF'
MemoBaton Memo Core + Official Web Installer (macOS / Linux)

Options:
  --bundle DIR             Prebuilt bundle with memobaton-server, web-dist/, mobile-dist/ and Linux runtime
  --build                  Build server and both Web UIs, stage Linux inference libraries
  --prefix DIR             Install prefix (default: ~/.local/share/memobaton-rust,
                           or existing ~/.local/share/memophin-rust if present)
  --data-dir DIR           Data directory (default: <prefix>/data)
  --bin-dir DIR            Optional directory for symlink `memobaton-rust` (e.g. ~/.local/bin)
  --port PORT              Default port in generated launcher (default: 8766; never 8765)
  --backup-before-upgrade  Create verified SQLite backup if existing DB is found
  --init                   Run pair-local ONLY if database has no owner token yet;
                           writes owner credentials to a 0600 file under <data-dir>/.secrets/
  -h, --help               Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bundle)
      BUNDLE_DIR="${2:?missing value for --bundle}"
      shift 2
      ;;
    --build)
      DO_BUILD=1
      shift
      ;;
    --prefix)
      PREFIX="${2:?missing value for --prefix}"
      PREFIX_EXPLICIT=1
      shift 2
      ;;
    --data-dir)
      DATA_DIR="${2:?missing value for --data-dir}"
      shift 2
      ;;
    --bin-dir)
      BIN_DIR="${2:?missing value for --bin-dir}"
      shift 2
      ;;
    --port)
      PORT="${2:?missing value for --port}"
      shift 2
      ;;
    --backup-before-upgrade)
      DO_BACKUP=1
      shift
      ;;
    --init)
      DO_INIT=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ "$PREFIX_EXPLICIT" -eq 0 ]]; then
  if [[ -d "$LEGACY_DEFAULT_PREFIX" && ! -d "$NEW_DEFAULT_PREFIX" ]]; then
    PREFIX="$LEGACY_DEFAULT_PREFIX"
    echo "==> Existing legacy install detected at $LEGACY_DEFAULT_PREFIX; reusing it to preserve data."
  else
    PREFIX="$NEW_DEFAULT_PREFIX"
  fi
fi

if [[ ! "$PORT" =~ ^[1-9][0-9]{0,4}$ ]] || (( PORT > 65535 )) || (( PORT == 8765 )); then
  echo "Refusing invalid or legacy-reserved port: $PORT (use an unused port != 8765)" >&2
  exit 2
fi

if [[ -z "$DATA_DIR" ]]; then
  DATA_DIR="$PREFIX/data"
fi

SRC_BIN=""
SRC_WEB=""

if [[ -n "$BUNDLE_DIR" ]]; then
  SRC_BIN="$BUNDLE_DIR/memobaton-server"
  SRC_WEB="$BUNDLE_DIR/web-dist"
elif [[ "$DO_BUILD" -eq 1 ]]; then
  command -v cargo >/dev/null 2>&1 || { echo "cargo is required for --build" >&2; exit 1; }
  command -v npm >/dev/null 2>&1 || { echo "npm is required for --build" >&2; exit 1; }
  echo "==> Building memobaton-server (release, locked)..."
  (cd "$REPO_ROOT/rust" && cargo build --release --locked --bin memobaton-server)
  echo "==> Building official desktop and mobile Web..."
  for ui in web mobile; do
    (cd "$REPO_ROOT/frontend/$ui" && { [[ -x node_modules/.bin/vite ]] || npm ci --no-audit --no-fund; } && npm run build)
  done
  SRC_BIN="$REPO_ROOT/rust/target/release/memobaton-server"
  SRC_WEB="$REPO_ROOT/frontend/web/dist"
elif [[ -x "$SCRIPT_DIR/memobaton-server" && -d "$SCRIPT_DIR/web-dist" ]]; then
  SRC_BIN="$SCRIPT_DIR/memobaton-server"
  SRC_WEB="$SCRIPT_DIR/web-dist"
elif [[ -x "$REPO_ROOT/rust/target/release/memobaton-server" && -d "$REPO_ROOT/frontend/web/dist" ]]; then
  SRC_BIN="$REPO_ROOT/rust/target/release/memobaton-server"
  SRC_WEB="$REPO_ROOT/frontend/web/dist"
else
  echo "Could not locate memobaton-server and web-dist/. Pass --bundle <DIR> or --build." >&2
  exit 1
fi

SRC_DIR="$(dirname "$SRC_BIN")"
if [[ "$SRC_WEB" == "$REPO_ROOT/frontend/web/dist" ]]; then
  SRC_MOBILE="$REPO_ROOT/frontend/mobile/dist"
  if [[ "$(uname -s)" == Linux ]]; then
    bash "$SCRIPT_DIR/stage-linux-runtime.sh" "$SRC_DIR"
  fi
else
  SRC_MOBILE="$SRC_DIR/mobile-dist"
fi

if [[ ! -x "$SRC_BIN" ]]; then
  echo "Server binary not found or not executable: $SRC_BIN" >&2
  exit 1
fi
if [[ ! -f "$SRC_WEB/index.html" ]]; then
  echo "Official web bundle index.html not found: $SRC_WEB/index.html" >&2
  exit 1
fi

if [[ ! -s "$SRC_MOBILE/index.html" ]]; then
  echo "Mobile Web index.html missing: $SRC_MOBILE/index.html" >&2
  exit 1
fi

mkdir -p "$PREFIX/bin"
mkdir -p "$DATA_DIR"
chmod 700 "$DATA_DIR"

DEST_BIN="$PREFIX/bin/memobaton-server"
LEGACY_DEST_BIN="$PREFIX/bin/memophin-server"
DEST_WEB="$PREFIX/web-dist"
DEST_MOBILE="$PREFIX/mobile-dist"
BACKUP_DIR="$DATA_DIR/backups"
IS_UPGRADE=0
EXISTING_DB=""

if [[ -f "$DATA_DIR/memobaton.sqlite3" ]]; then
  EXISTING_DB="$DATA_DIR/memobaton.sqlite3"
elif [[ -f "$DATA_DIR/memophin.sqlite3" ]]; then
  EXISTING_DB="$DATA_DIR/memophin.sqlite3"
fi

if [[ -n "$EXISTING_DB" ]]; then
  IS_UPGRADE=1
  echo "==> Existing database detected at $EXISTING_DB (preserving data)."
  if [[ "$DO_BACKUP" -eq 1 && -x "$DEST_BIN" ]]; then
    echo "==> Creating pre-upgrade backup in $BACKUP_DIR..."
    "$DEST_BIN" --data-dir "$DATA_DIR" backup --out "$BACKUP_DIR" >/dev/null
    echo "    Pre-upgrade backup created."
  elif [[ "$DO_BACKUP" -eq 1 && -x "$LEGACY_DEST_BIN" ]]; then
    echo "==> Creating pre-upgrade backup with existing legacy binary in $BACKUP_DIR..."
    "$LEGACY_DEST_BIN" --data-dir "$DATA_DIR" backup --out "$BACKUP_DIR" >/dev/null
    echo "    Pre-upgrade backup created."
  elif [[ "$DO_BACKUP" -eq 1 ]]; then
    echo "==> Creating pre-upgrade backup with candidate binary in $BACKUP_DIR..."
    "$SRC_BIN" --data-dir "$DATA_DIR" backup --out "$BACKUP_DIR" >/dev/null
    echo "    Pre-upgrade backup created."
  fi
fi

# Atomic binary install
TMP_BIN="$PREFIX/bin/.memobaton-server.tmp.$$"
BOOTSTRAP_TMP=""
cleanup_tmp() {
  rm -rf "$TMP_BIN" "$PREFIX/.web-dist.tmp.$$" "$PREFIX/.mobile-dist.tmp.$$" "$PREFIX/.runtime.tmp.$$"
  if [[ -n "$BOOTSTRAP_TMP" ]]; then
    rm -f "$BOOTSTRAP_TMP"
  fi
}
trap cleanup_tmp EXIT

# Stage both assets before replacing any files. The server discovers its
# dynamic libraries beside the binary without changing the host loader path.
cp "$SRC_BIN" "$TMP_BIN"
chmod 755 "$TMP_BIN"
for ui in web-dist mobile-dist; do
  src="$SRC_WEB"
  if [[ "$ui" == mobile-dist ]]; then src="$SRC_MOBILE"; fi
  mkdir "$PREFIX/.$ui.tmp.$$"
  cp -R "$src/." "$PREFIX/.$ui.tmp.$$/"
  chmod -R a+rX "$PREFIX/.$ui.tmp.$$"
done

if [[ "$(uname -s)" == Linux ]]; then
  if [[ -s "$SRC_DIR/libsherpa-onnx-c-api.so" && -s "$SRC_DIR/libonnxruntime.so" ]]; then
    stage="$PREFIX/.runtime.tmp.$$"
    mkdir "$stage"
    install -m 644 "$SRC_DIR/libsherpa-onnx-c-api.so" "$SRC_DIR/libonnxruntime.so" "$stage/"
    if [[ -d "$SRC_DIR/licenses" ]]; then
      mkdir -p "$PREFIX/licenses"
      cp -R "$SRC_DIR/licenses/." "$PREFIX/licenses/"
    fi
    mv -f "$stage/"*.so "$PREFIX/bin/"
  else
    echo "Warning: Linux bundle lacks local inference libraries. Basic memory remains available." >&2
  fi
fi

for ui in web-dist mobile-dist; do
  prev="$PREFIX/.$ui.prev"
  dest="$PREFIX/$ui"
  rm -rf "$prev"
  if [[ -d "$dest" ]]; then mv "$dest" "$prev"; fi
  if ! mv "$PREFIX/.$ui.tmp.$$" "$dest"; then
    if [[ -d "$prev" ]]; then mv "$prev" "$dest"; fi
    echo "Failed to swap $ui; previous bundle restored." >&2
    exit 1
  fi
  rm -rf "$prev"
done
mv -f "$TMP_BIN" "$DEST_BIN"

for doc in LICENSE NOTICE THIRD_PARTY.txt; do
  src="$SRC_DIR/$doc"
  if [[ "$SRC_WEB" == "$REPO_ROOT/frontend/web/dist" ]]; then src="$REPO_ROOT/$doc"; fi
  if [[ -f "$src" && ! "$src" -ef "$PREFIX/$doc" ]]; then
    install -m 644 "$src" "$PREFIX/$doc"
  fi
done

# Write runtime launcher wrapper (requires zero dev tools at runtime)
LAUNCHER="$PREFIX/bin/memobaton-rust"
cat > "$LAUNCHER" <<EOF
#!/usr/bin/env bash
set -euo pipefail
export MEMOBATON_DATA_DIR="\${MEMOBATON_DATA_DIR:-\${MEMOPHIN_DATA_DIR:-$DATA_DIR}}"
export MEMOBATON_WEB_DIR="\${MEMOBATON_WEB_DIR:-\${MEMOPHIN_WEB_DIR:-$DEST_WEB}}"
export MEMOBATON_MOBILE_DIR="\${MEMOBATON_MOBILE_DIR:-$DEST_MOBILE}"
export MEMOBATON_SERVER_HOST="\${MEMOBATON_SERVER_HOST:-\${MEMOPHIN_SERVER_HOST:-127.0.0.1}}"
export MEMOBATON_SERVER_PORT="\${MEMOBATON_SERVER_PORT:-\${MEMOPHIN_SERVER_PORT:-$PORT}}"
export MEMOBATON_REQUIRE_TOKEN="\${MEMOBATON_REQUIRE_TOKEN:-\${MEMOPHIN_REQUIRE_TOKEN:-true}}"
exec "$DEST_BIN" "\$@"
EOF
chmod 755 "$LAUNCHER"

if [[ -n "$BIN_DIR" ]]; then
  mkdir -p "$BIN_DIR"
  ln -sf "$LAUNCHER" "$BIN_DIR/memobaton-rust"
fi

BOOTSTRAP_FILE=""
if [[ "$DO_INIT" -eq 1 && "$IS_UPGRADE" -eq 0 ]]; then
  echo "==> Initializing isolated instance identity (pair-local)..."
  SECRETS_DIR="$DATA_DIR/.secrets"
  mkdir -p "$SECRETS_DIR"
  chmod 700 "$SECRETS_DIR"
  BOOTSTRAP_FILE="$SECRETS_DIR/bootstrap-owner-token.json"
  BOOTSTRAP_TMP="$SECRETS_DIR/.bootstrap-owner-token.json.tmp.$$"
  # Create with restrictive permissions before writing; never print raw tokens to stdout/logs.
  (
    umask 077
    "$DEST_BIN" --data-dir "$DATA_DIR" pair-local --json > "$BOOTSTRAP_TMP"
  )
  chmod 600 "$BOOTSTRAP_TMP"
  mv -f "$BOOTSTRAP_TMP" "$BOOTSTRAP_FILE"
  BOOTSTRAP_TMP=""
  echo "    Initialized database & owner identity at $DATA_DIR."
  echo "    Bootstrap owner credentials saved (mode 0600) to:"
  echo "      $BOOTSTRAP_FILE"
  echo "    Read this file privately to sign in or configure clients; delete it once stored safely."
fi

cat <<EOF

MemoBaton Memo Core + Official Web installed successfully!
  Binary:   $DEST_BIN
  Web UI:   $DEST_WEB
  Mobile:   $DEST_MOBILE
  Data dir: $DATA_DIR (preserved on upgrades)
  Launcher: $LAUNCHER
EOF

if [[ -n "$BOOTSTRAP_FILE" ]]; then
  cat <<EOF
  Bootstrap credentials: $BOOTSTRAP_FILE (mode 0600; do not share or commit)
EOF
fi

cat <<EOF

Next steps (isolated, never touches legacy port 8765):
  1. First-time bootstrap (if --init was not passed; prints one-time tokens):
       $LAUNCHER pair-local --json
  2. Start server with bundled offline Web UI:
       $LAUNCHER
     Open: http://127.0.0.1:$PORT/ or http://127.0.0.1:$PORT/mobile/
  3. Create a verified backup before upgrades:
       $LAUNCHER backup --out "$BACKUP_DIR"
  4. Verify database health:
       $LAUNCHER doctor --json
EOF
