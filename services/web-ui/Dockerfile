# syntax=docker/dockerfile:1
#
# web-ui is a Dioxus 0.7.9 fullstack app: a WASM client bundle (Tailwind CSS
# built into it) served by a native "server" binary that also proxies
# core-api. Unlike the shared `Dockerfile` at the repo root (one image per
# service, selected by `ARG SERVICE`), web-ui needs its own build graph:
#   - a node stage for the Tailwind CLI (the `dx bundle` step below needs the
#     compiled `assets/tailwind.css` to already exist on disk to bundle it),
#   - a rust stage with the `dx` (dioxus-cli) tool and the wasm32 target to
#     produce the client bundle + native server binary in one `dx bundle`
#     call,
#   - a slim runtime stage — no librdkafka/cmake builder deps here, web-ui has
#     no bus dependency (it does still need `protobuf-compiler` in the
#     builder stage, though: see the note below).
#
# CRITICAL (see services/web-ui/README.md): the Tailwind CLI is a devDependency
# in package.json, not a global tool. `npm ci` MUST run before the Tailwind
# build — invoking `npx @tailwindcss/cli` without first installing
# node_modules silently drops theme classes (colors/spacing) instead of
# erroring, because Tailwind v4's `@source` content-detection quietly no-ops
# rather than failing when the CLI can't resolve its own config.

# ---- Stage 1: Tailwind CSS build (node) --------------------------------
FROM node:20-slim AS assets
WORKDIR /app
COPY services/web-ui/package.json services/web-ui/package-lock.json ./
RUN npm ci
COPY services/web-ui/input.css ./input.css
COPY services/web-ui/src ./src
RUN npm run build:css

# ---- Stage 2: dx bundle (rust + wasm32 + dx) ---------------------------
# NOTE: trixie (Debian 13), not bookworm like the plain-service Dockerfile.
# The prebuilt `dx` binary that cargo-binstall fetches for dioxus-cli 0.7.9
# was built against glibc 2.39+; bookworm ships glibc 2.36 and `dx` fails at
# startup with `GLIBC_2.39' not found` (confirmed while building this image).
# The runtime stage below must match (also trixie-based) since the compiled
# `server` binary links against the same builder glibc.
FROM rust:1-slim-trixie AS builder
# protobuf-compiler: `contracts` (a path dependency of web-ui, for its
# strategy-spec types) runs prost-build in its build.rs regardless of target
# or feature flags, and that needs `protoc` on the PATH at build time — even
# though web-ui itself has no bus/librdkafka dependency. Confirmed by a build
# failure without it: `Could not find protoc` from crates/contracts/build.rs.
#
# nodejs/npm: the chart dependency `trading-charts-core`'s `build.rs` (via
# the `npm_rs` crate) shells out to `npm install` + `npm run build-auto` to
# bundle its JS module (Lightweight Charts) into OUT_DIR — a cargo BUILD-TIME
# step, not a runtime one, and it runs for every target `dx bundle` compiles
# (native server + wasm32 client alike, since build scripts always run on the
# host). This is a SEPARATE npm need from the `assets` stage above (that one
# builds Tailwind CSS beforehand); without node/npm here too, `dx bundle`
# fails when trading-charts-core's build.rs can't find `npm` on PATH. Debian
# trixie's apt nodejs (20.19.2) + npm (9.2.0) are sufficient — no engines
# constraint in trading-charts-core's bindings/package.json.
RUN apt-get update && apt-get install -y --no-install-recommends \
        curl ca-certificates pkg-config protobuf-compiler nodejs npm \
    && rm -rf /var/lib/apt/lists/*

# dx (dioxus-cli), pinned to the workspace's `dioxus = "0.7.9"`. Installed via
# cargo-binstall (prebuilt binary) rather than `cargo install` from source —
# dioxus-cli is a large crate and compiling it from scratch on every image
# build is needlessly slow.
RUN curl -L --proto '=https' --tlsv1.2 -sSf \
        https://raw.githubusercontent.com/cargo-bins/cargo-binstall/main/install-from-binstall-release.sh \
    | bash
# cargo-binstall installs into $CARGO_HOME/bin (/usr/local/cargo/bin in the
# official rust image), which is already on PATH — no PATH edit needed.
RUN cargo binstall dioxus-cli@0.7.9 -y --force
RUN rustup target add wasm32-unknown-unknown

WORKDIR /app
# The whole workspace: web-ui depends on `common` and `contracts` by path, so
# `dx bundle` (which shells out to `cargo`) needs the full workspace manifest
# graph, not just services/web-ui/.
COPY . .
# Bring in the Tailwind output built in the `assets` stage before bundling —
# `dx bundle` embeds whatever is on disk at `services/web-ui/assets/` right
# now; it does not run the npm build itself.
COPY --from=assets /app/assets/tailwind.css services/web-ui/assets/tailwind.css

WORKDIR /app/services/web-ui
# `dx bundle --web --release` builds both halves of the fullstack app (the
# wasm32 client + the native axum server) in one invocation and lays out a
# `public/` assets dir next to a `server` binary under
# `/app/target/dx/web-ui/release/web/` — the WORKSPACE ROOT's `target/`
# (Cargo workspaces share one top-level target dir), NOT
# `services/web-ui/target/`, even though `dx bundle` is invoked from this
# crate's own directory. (Confirmed against the installed `dx --version` ==
# 0.7.9 for this image; a different dx point release may use a different
# bundle path.)
RUN dx bundle --web --release
RUN test -x /app/target/dx/web-ui/release/web/server \
    && test -d /app/target/dx/web-ui/release/web/public

# ---- Stage 3: slim runtime ----------------------------------------------
FROM debian:trixie-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -r -u 10001 app
WORKDIR /app
COPY --from=builder /app/target/dx/web-ui/release/web/ ./
RUN chown -R app:app /app
USER 10001

# The dx-bundled `server` binary reads `IP`/`PORT` (set by dx, not this
# platform's usual `BIND_ADDR` convention — see main.rs/README) and expects
# its `public/` assets dir to sit next to it, i.e. the working directory set
# above. `IP` must be 0.0.0.0 in a container, never 127.0.0.1.
ENV IP=0.0.0.0
ENV PORT=8080
EXPOSE 8080
ENTRYPOINT ["/app/server"]
