# syntax=docker/dockerfile:1
# One image per service, selected by ARG SERVICE. arm64 is the primary target
# (Apple Silicon dev, Graviton prod); amd64 is built alongside in CI.
FROM rust:1-slim-bookworm AS builder
ARG SERVICE
RUN apt-get update && apt-get install -y --no-install-recommends \
        protobuf-compiler cmake build-essential pkg-config \
        libcurl4-openssl-dev libssl-dev libsasl2-dev zlib1g-dev libzstd-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY . .
RUN cargo build --release -p "${SERVICE}" && cp "target/release/${SERVICE}" /service

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -r -u 10001 app
COPY --from=builder /service /usr/local/bin/service
USER 10001
ENV BIND_ADDR=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/service"]
