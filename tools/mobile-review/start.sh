#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
rev=$(git rev-parse --verify --end-of-options "${1:-HEAD}^{commit}")
for app in web mobile; do
  if [[ ! -d frontend/$app/node_modules ]]; then
    (cd frontend/$app && npm ci --offline)
  fi
done
mkdir -p build
tmp=$(mktemp -d "$root/build/review.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
git archive "$rev" frontend rust | tar -x -C "$tmp"
for app in web mobile; do
  ln -s "$root/frontend/$app/node_modules" "$tmp/frontend/$app/node_modules"
done
(cd "$tmp/frontend/mobile" && npm run build)
export CARGO_TARGET_DIR="$root/build/review-cargo"
(cd "$tmp/rust" && cargo build --offline --locked -p memobaton-server)
node tools/mobile-review/server.mjs "$tmp/frontend/mobile/dist" "$rev" "$CARGO_TARGET_DIR/debug/memobaton-server"
