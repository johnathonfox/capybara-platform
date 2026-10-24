# syntax=docker/dockerfile:1
# One image per service, selected by ARG SERVICE. arm64 is the primary target
# (Apple Silicon dev, Graviton prod); amd64 is built alongside in CI.
FROM rust:1-slim-bookworm AS builder
ARG SERVICE
# Batch tools shipped in this image at /usr/local/bin/<tool>. Empty for every
# service but the consolidator, whose image carries `gap-stats` and `backfill`
# for the `gap-stats` CronJob (F-21) and `universe-facts` for its own (#226)
# (deploy/k8s/base/jobs.yaml); ci.yml's `images` matrix passes it. Mirrors
# TOOLS in deploy/build/Dockerfile.services.
ARG TOOLS=""
# Further binaries of SERVICE's own package (its src/bin/), shipped beside it
# at /usr/local/bin/<binary>. Empty for every service but agent-runner, whose
# image carries `idea_replay` (the F-44 dry run), and idea-scout, whose image
# carries `idea_scan_dryrun` (the F-44 D scan dry run); ci.yml's `images`
# matrix passes it. Mirrors SERVICE_BINS in deploy/build/Dockerfile.services.
ARG BINS=""
RUN apt-get update && apt-get install -y --no-install-recommends \
        protobuf-compiler cmake build-essential pkg-config \
        libcurl4-openssl-dev libssl-dev libsasl2-dev zlib1g-dev libzstd-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY . .
RUN set -eu; args="-p ${SERVICE}"; for t in $TOOLS; do args="$args -p $t"; done; \
    cargo build --release $args; \
    cp "target/release/${SERVICE}" /service; \
    mkdir -p /tools; for t in $TOOLS $BINS; do cp "target/release/$t" "/tools/$t"; done

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -r -u 10001 app
COPY --from=builder /service /usr/local/bin/service
COPY --from=builder /tools/ /usr/local/bin/
USER 10001
ENV BIND_ADDR=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/service"]
