# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
FROM rust:1.92-slim-bookworm@sha256:f1f73538ebe623fd3673a35aff3df358ae1084c64c55646516e5b17b321b6c9b AS build
WORKDIR /build
COPY server/Cargo.toml server/Cargo.lock server/schema.sql ./
COPY server/knowledge/ knowledge/
COPY server/src/ src/
COPY server/examples/smoke.rs examples/
RUN --mount=type=cache,id=waillet-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=waillet-target,target=/build/target,sharing=locked \
    touch src/lib.rs src/main.rs src/bin/telegram.rs examples/smoke.rs && \
    cargo build --locked --release --bin cwallet-backend --bin telegram --example smoke && \
    mkdir /out && cp target/release/cwallet-backend target/release/telegram /out/ && \
    cp target/release/examples/smoke /out/waillet-smoke

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
WORKDIR /app
COPY --from=build /out/ /usr/local/bin/
COPY server/knowledge/COFFER-LICENSE ./
USER 10001:10001
CMD ["cwallet-backend"]
