# syntax=docker/dockerfile:1
FROM rust:1.92-slim-bookworm AS build
WORKDIR /build
COPY server/Cargo.toml server/Cargo.lock server/schema.sql ./
COPY server/knowledge/ knowledge/
COPY server/src/ src/
RUN --mount=type=cache,id=waillet-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=waillet-target,target=/build/target,sharing=locked \
    touch src/lib.rs src/main.rs src/bin/telegram.rs && cargo build --locked --release --bin cwallet-backend --bin telegram && \
    mkdir /out && cp target/release/cwallet-backend target/release/telegram /out/

FROM debian:bookworm-slim
WORKDIR /app
COPY --from=build /out/ /usr/local/bin/
COPY server/knowledge/COFFER-LICENSE ./
USER 10001:10001
CMD ["cwallet-backend"]
