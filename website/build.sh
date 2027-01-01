#!/usr/bin/env bash
# Export a self-contained site suitable for a GitHub Pages project subpath.
set -eu
dest=${1:?Usage: bash website/build.sh PATH_TO_EMPTY_DIRECTORY}
if [ -d "$dest" ] && [ -n "$(ls -A "$dest")" ]; then
  echo "Refusing to mix the site with existing files: $dest" >&2
  exit 1
fi
src=$(cd "$(dirname "$0")" && pwd)
assets="$src/../docs/assets"
mkdir -p "$dest/assets/demo"
cp "$src"/{styles.css,site.js,baton.svg} "$dest/"
cp "$assets/memobaton-icon.png" "$dest/assets/"
cp "$assets"/demo/{desktop,mobile}{,.zh-CN}.png "$assets"/demo/handoff{,.zh-CN}.gif "$dest/assets/demo/"
sed 's|../docs/assets/|./assets/|g' "$src/index.html" > "$dest/index.html"
touch "$dest/.nojekyll"
