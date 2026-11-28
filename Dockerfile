# syntax=docker/dockerfile:1

FROM rust:1.100 AS rust
WORKDIR /app
# Build dependencies against a stub first so code edits reuse the cached dependency layer.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked && rm -rf src
COPY src src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

FROM gcr.io/distroless/cc-debian13:nonroot
COPY static/ /app/static/
COPY --from=rust /app/target/release/rdp-gateway /app/rdp-gateway
EXPOSE 8080
ENTRYPOINT ["/app/rdp-gateway"]
