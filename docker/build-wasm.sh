#!/bin/bash
# Builds the FreeRDP SDL3 client for the browser and copies it to $1 (default /out).
# Output (3.33.1, emsdk 6.0.12): sdl-freerdp.js, sdl-freerdp.wasm (no separate worker file).
# Runs inside emscripten/emsdk:6.0.12 (see Dockerfile, stage "wasm").
set -euo pipefail

FREERDP_VERSION=3.33.1
FREERDP_SHA256=4431bbf04d370545cfe2924b9d9f116b95c90c64ff156b2550bbaf82d34e7124
OUT=${1:-/out}

cd /src
curl -fsSLo freerdp.tar.gz \
  "https://github.com/FreeRDP/FreeRDP/releases/download/${FREERDP_VERSION}/freerdp-${FREERDP_VERSION}.tar.gz"
echo "${FREERDP_SHA256}  freerdp.tar.gz" | sha256sum -c -
tar xzf freerdp.tar.gz
cd "freerdp-${FREERDP_VERSION}"

scripts/emscripten.sh --with-simd

mkdir -p "$OUT"
find build-emscripten/build/freerdp -name 'sdl-freerdp*' -type f \
  \( -name '*.js' -o -name '*.wasm' -o -name '*.data' \) -exec cp -v {} "$OUT/" \;
test -f "$OUT/sdl-freerdp.js"
test -f "$OUT/sdl-freerdp.wasm"
