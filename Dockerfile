FROM rust:1-slim AS builder
WORKDIR /app

COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && \
    cargo build --release && \
    rm -rf src

COPY src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim AS runtime
WORKDIR /app

ENV NIMBUS_DATA_DIR=/data
ENV NIMBUS_ADDR=0.0.0.0:8545
VOLUME /data
EXPOSE 8545

COPY --from=builder /app/target/release/nimbus /usr/local/bin/nimbus
ENTRYPOINT ["nimbus"]
