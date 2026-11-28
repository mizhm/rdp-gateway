# syntax=docker/dockerfile:1

# FreeRDP web client. Slow (tens of minutes); depends only on docker/build-wasm.sh
# so changes to the Rust code or the page keep this stage cached.
FROM emscripten/emsdk:6.0.12 AS wasm
RUN apt-get update && apt-get install -y --no-install-recommends ninja-build git curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY docker/build-wasm.sh /usr/local/bin/build-wasm.sh
RUN build-wasm.sh /out

FROM scratch AS wasm-out
COPY --from=wasm /out /
