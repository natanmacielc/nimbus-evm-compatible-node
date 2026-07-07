# Multi-stage build: compile in a full Rust image, ship a slim runtime image.
#
# The build stage caches dependency compilation separately from the source so
# edits to `src/` don't re-fetch and rebuild the (large) dependency tree.

FROM rust:1-slim AS builder
WORKDIR /app

# Build dependencies first, against a stub main, to cache them as their own layer.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && \
    cargo build --release && \
    rm -rf src

# Now build the real sources.
COPY src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim AS runtime
WORKDIR /app

# Persist chain data on a volume so it survives container restarts.
ENV NIMBUS_DATA_DIR=/data
# Listen on all interfaces so the port is reachable from outside the container.
ENV NIMBUS_ADDR=0.0.0.0:8545
VOLUME /data
EXPOSE 8545

COPY --from=builder /app/target/release/nimbus /usr/local/bin/nimbus
ENTRYPOINT ["nimbus"]
