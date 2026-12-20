#!/bin/sh
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
out=${1:-$root/web/dist}
target=wasm32-unknown-emscripten

command -v emcc >/dev/null || { echo "emcc is not on PATH. Install Emscripten first." >&2; exit 1; }
sysroot=$(em-config CACHE)/sysroot
export BINDGEN_EXTRA_CLANG_ARGS_wasm32_unknown_emscripten="--sysroot=$sysroot -isystem $sysroot/include"
export EMCC_CFLAGS="-O3 -sUSE_GLFW=3 -sGL_ENABLE_GET_PROC_ADDRESS=1 -sALLOW_MEMORY_GROWTH=1 -sSTACK_SIZE=1048576"

cd "$root"
input=$(cargo metadata --locked --format-version=1 --filter-platform "$target" | python3 -c \
  'import json, sys; print(next(p["manifest_path"] for p in json.load(sys.stdin)["packages"] if p["name"] == "gizlet-device-input"))')
input_js=$(dirname "$input")/web/src/emscripten.js
cargo rustc --release --target "$target" --locked -- \
  -C link-arg=--js-library \
  -C "link-arg=$input_js" \
  -C link-arg=--js-library \
  -C "link-arg=$root/web/store.js"
mkdir -p "$out"
cp "target/$target/release/gizlet-launcher-web.js" "$out/"
cp "target/$target/release/gizlet_launcher_web.wasm" "$out/"
cp web/index.html "$out/"
echo "Built $out"
