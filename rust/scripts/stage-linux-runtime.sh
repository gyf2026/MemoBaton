#!/usr/bin/env bash
# Stage the CPU runtime next to memobaton-server. No model weights or service data.
# The same pinned inputs are used by the source installer, release and Docker.
set -euo pipefail
dest="${1:?usage: stage-linux-runtime.sh DEST [ARCH]}"
arch="${2:-$(uname -m)}"
case "$arch" in
  amd64|x86_64|x64)
    variant=x64-shared-no-tts
    sha=c7b06c1c2de3c0783f9112f5e2c084c6d36081db1178864396d792a5c33320c9 ;;
  arm64|aarch64)
    variant=aarch64-shared-cpu
    sha=350b580c9a05fdf9ecbc3c0ffa35a38dcabd4d5d438de460701d6de1fb24539b ;;
  *) echo "No verified Linux runtime for $arch" >&2; exit 1 ;;
esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fetch() {
  local url="$1" digest="$2" file="$3"
  curl -fsSL --proto '=https' --retry 3 --connect-timeout 20 --max-time 300 -o "$work/$file" "$url"
  (cd "$work" && echo "$digest  $file" | sha256sum --check -)
}
name="sherpa-onnx-v1.12.7-linux-$variant"
fetch "https://github.com/k2-fsa/sherpa-onnx/releases/download/v1.12.7/$name.tar.bz2" "$sha" runtime.tar.bz2
tar -xjf "$work/runtime.tar.bz2" -C "$work" "$name/lib/libsherpa-onnx-c-api.so" "$name/lib/libonnxruntime.so"
base=https://raw.githubusercontent.com
fetch "$base/k2-fsa/sherpa-onnx/v1.12.7/LICENSE" cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30 sherpa-onnx-LICENSE
fetch "$base/microsoft/onnxruntime/v1.17.1/LICENSE" 2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c onnxruntime-LICENSE
fetch "$base/microsoft/onnxruntime/v1.17.1/ThirdPartyNotices.txt" 4f9e2bb7b4b407d710a68168615bbc6f70e3d7cc8ba9410fb6c65d92fa71accf onnxruntime-ThirdPartyNotices.txt
mkdir -p "$dest/licenses"
install -m 644 "$work/$name/lib/"*.so "$dest/"
install -m 644 "$work/"*-LICENSE "$work/onnxruntime-ThirdPartyNotices.txt" "$dest/licenses/"
