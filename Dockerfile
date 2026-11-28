# syntax=docker/dockerfile:1

# FreeRDP web client. Slow (tens of minutes); depends only on docker/build-wasm.sh
# so changes to the Rust code or the page keep this stage cached.
FROM emscripten/emsdk:6.0.12 AS wasm
RUN apt-get update && apt-get install -y --no-install-recommends ninja-build git curl ca-certificates patch \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY docker/0001-h264-webcodecs-rgb-frames.patch docker/test-h264-rgb.mjs /usr/local/share/rdp-gateway/
COPY docker/build-wasm.sh /usr/local/bin/build-wasm.sh
RUN build-wasm.sh /out

FROM scratch AS wasm-out
COPY --from=wasm /out /

FROM rust:1.100 AS rust
WORKDIR /app
# Build dependencies against a stub first so code edits reuse the cached dependency layer.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked && rm -rf src
COPY src src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=wasm /out /app/static/
COPY static/index.html static/app.js /app/static/
COPY --from=rust /app/target/release/rdp-gateway /app/rdp-gateway
EXPOSE 8080
ENTRYPOINT ["/app/rdp-gateway"]
