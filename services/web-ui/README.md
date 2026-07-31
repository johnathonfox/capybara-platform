# web-ui

A [Dioxus](https://dioxuslabs.com) 0.7.9 fullstack app that renders the
trading platform's confidence-leaderboard screen (strategy ranking) as
server-side-rendered HTML, hydrated in the browser via WASM.

**It holds no credentials and makes no trading decisions.** Every read
(`GET /auth/me`, `GET /leaderboard`, ...) and every write (`POST
/auth/login`, `POST /orders`) is a server-side proxy that forwards the
browser's core-api session cookie to core-api and relays core-api's
response — including its `Set-Cookie` — back. core-api stays the sole auth
and order-path authority (CLAUDE.md principle #1: no LLM, and no service
other than core-api → OMS → risk → Alpaca, makes an order-path or auth
decision) — this app never talks to Alpaca or the OMS directly. See
`src/server/proxy.rs` for the cookie-relay implementation. `POST
/auth/login` relays only the session cookie; `POST /orders` (via
`forward_post_json_csrf`) additionally relays the caller's CSRF token as an
`x-csrf-token` header, which core-api compares — in constant time — against
the token stored on the **session row itself**
(`services/core-api/src/auth/session.rs:148-156`), not against a cookie. This
is a synchronizer token, not a double-submit cookie: there is no
`csrf_token` cookie to compare it against, and relaying one would in fact be
harmful — see `src/server/proxy.rs`'s own doc, which notes the session-cookie
relay uses `HeaderMap::insert`, not `append` (`src/csrf.rs`,
`src/api.rs::csrf_header_value`).

**This is the sole frontend.** It coexisted with the legacy React app at
`web/` during SP1–SP4 (both deployed side by side). SP5 deleted `web/` —
its last state is preserved at commit `be6220a` — leaving this app as the
one the `Ingress` routes `/` to (`deploy/k8s/base/ingress.yaml`).

## Screens

- `/login` — cookie-forwarding login form (`src/screens/login.rs`).
- `/` (behind `RequireAuth`, `src/auth.rs`) — the confidence leaderboard
  (`src/screens/leaderboard.rs`): ranked strategies with backtest metrics
  plus real realized P&L. `realized_pnl` is FIFO lot-attributed (P&L accrues
  to whoever opened the position, so broker-generated bracket/OCO close legs
  are attributed to the opening strategy) and contributes to the composite
  score (`W_PNL=0.2`). Strategies with no backtest yet still render (unranked,
  muted styling), all metrics as `—`.
- `/dashboard` (behind `RequireAuth`) — the live-market-data Dashboard
  (`src/screens/dashboard.rs`): a connection-status indicator, a live quotes
  table, and a candlestick chart, described below. **Read-only** — there is
  no order-entry UI on this particular screen; the order ticket lives on
  `/trading` instead (see below — placing orders from this frontend is part
  of this build, not deferred). Every number that reaches the DOM is still
  the decimal string from the wire/DB (see "Money stays Decimal" below) —
  this screen only *displays* market data, it never computes a tradeable
  value from it.
- `/trading` (behind `RequireAuth`) — the order path
  (`src/screens/trading.rs`): an **order ticket**, an account-wide positions
  panel, and an orders blotter. The positions panel has per-row **Close** and
  **Cancel-open-orders** (SP3 Branch 4): arm-then-confirm inline on the row,
  a single panel-owned arm so only one row can be armed at a time and a
  re-sort cannot reattach it to a different position, and a confirm that
  refuses when the ledger quantity moved since arming. That refusal is
  enforced twice: `action::begin` checks the armed snapshot against the figure
  on screen, and — because live verification proved that figure came from a
  one-shot fetch and could never move, so the check could never fire
  (rung 8) — the confirm handler then re-reads `GET /positions/ledger` from
  the server before the close is sent and refuses on a moved or unreadable
  figure, placing nothing. The seed fetches are also re-run whenever a fill
  lands or an action settles, so the number on screen can actually move.
  **A staleness refusal never destroys the idempotency key**: making the
  on-screen figure move turned "the ledger moved after an ambiguous close"
  — which is exactly what a close that *did* reach the broker looks like —
  into the common case, and both refusal paths were erasing the key of a
  close that may still have been resting, so the next Close minted a fresh
  one. `Armed::key_may_be_live` now records that a send came back without an
  answer, is carried through every re-arm and replay, and is left untouched
  by a refusal (`ActionOutcome::Refused`, rendered as **Nothing sent (…)**,
  exists so `action::settle` can tell the two apart). The carry-over is
  sourced from the key (`ActionPhase::live_key`), not from the phase: reading
  it off `retryable()` — which matches only `Settled` — meant re-arming an
  *already-armed* row that carried a live key minted fresh, which is exactly
  what the panel's own "arm it again to act on the new figure" note walks the
  operator into. Residuals: a fill landing between that read and core-api
  acting is still not caught (closing that needs a server-side
  compare-and-close); the re-read is scoped to Close — cancel-open-orders
  carries no quantity intent; explicitly disarming an armed row still clears
  the key; the re-seed issues two fetches per fill transition, undebounced;
  the action phase is **not persisted**, so a reload or a second tab after an
  ambiguous close loses the key; and a replay answered `session_expired` /
  `forbidden` / `unavailable` clears a flag the original ambiguity set. The
  close request
  carries a `client_order_id` minted at arm time and reused on retry, closing
  spec finding B4-C1 (a same-key retry now dedups at core-api instead of
  risking a second live order). The retry is a real, reachable control: a
  settled row whose fate is unknown (a 502, an unreachable server) grows a
  **Retry (same key)** button that replays the stored snapshot, and re-arming
  that same row carries the key over rather than minting a fresh one, so the
  ordinary Close button beside it is safe too. A settled row whose fate is
  *known* — a rejection, a 409, a 401 — offers no retry, because replaying a
  key core-api already has would only echo the old answer back. **This path is
  unit-tested — the state machine, the cancel-response classifier, the
  ledger re-read, and the confirm-copy/staleness helpers — and was run live
  against Alpaca paper on 2026-07-30 twice: 7 of 8 rungs passed on the first
  run, the 8th (the staleness guard) failed and is what the re-read above
  fixes, and the re-run passed all five items — the refusal reaches the running
  app with zero HTTP requests on a force-enabled button, the refetch measured 6
  requests per 3 fills with no storm, a genuinely ambiguous close's key was
  preserved and replayed byte-identically for a `200 duplicate` with exactly
  one broker order, and `ledger_unverified` failed closed. The handler wiring
  is still review-verified only in the automated suite, and the SHORT
  double-cover the idempotency key exists for cannot be exercised on this
  account at all**; see
  `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md`'s Branch 4
  section and `docs/verification/2026-07-30-sp3-b4-live-paper.md`
  for exactly what is and is not verified. The admin panic screen is
  Branch 5, not yet built. The panels are seeded from `GET /orders`,
  `GET /positions`, and `GET /positions/ledger` and overlaid with live gateway
  `order.update` / `position.update` frames (`src/trading/`, pure and
  unit-tested).

  **The ticket can move money**, and is built for that:
  - **Review then confirm.** The reviewed order is snapshotted by value and
    every input freezes, so what is confirmed is exactly what was read. The
    confirm affordance is an inline panel (Dioxus 0.7.9 ships no focus trap);
    there is no `<form>` element on the screen and every button is
    `type="button"`, so Enter can never place an order.
  - **Client-minted idempotency key.** Every review mints a fresh
    `capy-<uuid>` `client_order_id` (`src/order/id.rs`); a retry after an
    ambiguous failure re-sends the **identical** key, which is what makes
    core-api's `ON CONFLICT` dedup return `200 {"duplicate": true}` instead of
    placing a second live order. A duplicate is a **success**. The key is never
    reused across an edit — core-api's duplicate branch echoes the prior order
    without comparing request bodies.
  - **The double-submit guard is a synchronous read-and-set of the phase**
    (`order::state::begin_submit`), run before any `spawn`. A `disabled:`
    attribute alone is not a guard: it only takes effect after a re-render.
  - **An in-flight order survives a reload, browser back/forward, or a
    remount of this component, within the same tab.** `order::persist` mirrors
    the reviewed order into `sessionStorage` the moment it starts submitting,
    and `screens::trading` seeds the phase from it on mount
    (`SubmitOutcome::Resumed`) instead of starting a fresh `Editing` draft, so
    a retry replays the SAME `client_order_id` and can hit core-api's
    duplicate branch instead of placing a second live order. Scoped to
    `sessionStorage`, not `localStorage`, so a genuinely new tab (which gets
    its own empty storage) still mints a fresh key on review — that gap is a
    deliberate trade-off, not an oversight; see `order::persist`'s module doc.
  - **"Start a new order" clears the draft after a successful placement.** A
    `Placed`/`Duplicate` settlement resets the form to blank rather than
    leaving the just-placed order populated — confirming it again would place
    a second, distinct live order under a fresh key with no dedup. A
    non-success settlement leaves the draft as-is, since nothing was placed.
  - **`time_in_force` is derived, displayed, and sent.** core-api silently
    coerces crypto to `gtc` on the way to Alpaca while storing the
    pre-mapping value in its audit row; the review panel names the coercion
    and the request carries the derived value, so the DB echo tells the truth.
  - **Validation is advisory and never stricter than the server.** It mirrors
    `well_formed` and `bracket_legs` only; marketability, quote freshness,
    size caps and shortability all need server-only state. A 422 renders
    **every** violation — the risk engine is not fail-fast — as text nodes,
    and never auto-dismisses.
  - Instruments come from the registry embedded in `crates/contracts` (all
    five), not from `dashboard.rs`'s three-instrument websocket subscribe
    const.

  The positions panel shows **three** quantities per instrument, because
  three exist and they can disagree: the **ledger** quantity (core-api's
  `GET /positions/ledger`, computed from `oms_orders` — this is the number a
  close would act on), **broker** truth (`GET /positions`, a live Alpaca
  read), and the **live** gateway net (its Redis running total, which has no
  TTL and is never reconciled). A ledger/broker disagreement highlights the
  row and says which number a close would use, rather than picking one
  silently. Every quantity is compared as `Decimal` and displayed as the
  verbatim decimal string.

  **Two disagreement flags, shown independently.** `broker_disagrees`
  (ledger vs. broker truth) and `live_disagrees` (ledger vs. the gateway's
  running net) are separate facts about separate sources and are rendered as
  two separate notes/highlight colors — one never substitutes for the other.

  **A failed broker fetch is not the same fact as "the broker reports
  nothing."** If `GET /positions` itself fails, the screen tracks that
  outcome separately from the merge result and suppresses the per-row
  ledger/broker disagreement flag rather than letting an empty seed read as
  "the broker disagrees with the whole book" — instead a single banner says
  the broker could not be reached.

### Live quotes + status (gateway WebSocket)

The quotes table and status indicator are driven by one gateway WebSocket
connection opened directly from the browser — **not** proxied through the
web-ui server, unlike the REST routes above. `src/ws/socket.rs::use_gateway`
opens `ws(s)://{same-origin host}/ws`, sends a `subscribe` frame for the
watched instruments, and folds `quote.update`/`snapshot` frames into a
`MarketState` signal (pure fold logic in `src/ws/protocol.rs`, unit-tested;
the socket shell itself is I/O and is exercised live, not unit-tested).
Reconnects with backoff on drop/error; malformed frames are dropped, never
panicked on. The status indicator reflects `Status` (`Connecting` /
`Open` / `Reconnecting`) from the same hook.

Because the client goes straight to `{host}/ws` same-origin, whatever the
browser's host resolves to must actually route `/ws` to the **gateway**
Service, not web-ui (web-ui's own server has no `/ws` route). See "WebSocket
routing" below for exactly how that's wired in this deployment.

### Candlestick chart (Timescale history + live candle)

The chart is `trading-charts-dioxus` rendering `spec_engine::Bar` history
fetched via the `bars` `#[server]` fn (`src/api.rs::bars`), which reads
`md_bars_1m` directly from TimescaleDB through the shared read-only
`marketdata-store` crate (**never writes** — the consolidator is the sole
writer of that hypertable) — same pattern `mcp-server`'s bars tool and
`agent-runner`'s factory bar-fetch already use. On top of that history, the
same WebSocket feed folds live quotes into an in-progress "live candle"
overlay (`src/ws/protocol.rs` live-candle fold, unit-tested) so the chart
updates between 1m bar closes without a second network round-trip. Money
stays `Decimal`/decimal-string end-to-end except the `f64` handed to the
chart library for pixel plotting — that's a rendering value only; every
piece of price *text* on the page always renders the original decimal
string verbatim, never a value round-tripped through the chart's `f64`.

The `bars` server fn needs its own Postgres env — see "Configuration" below.

## UI stack

- **Tailwind CSS v4** (CSS-first config, `input.css` → `assets/tailwind.css`)
  for styling. `@source` in `input.css` is explicit (points at `./src/**/*.rs`)
  because this is a Cargo crate, not a Node-convention project — Tailwind's
  automatic content-detection doesn't know to scan `.rs` files.
- **`dioxus-free-icons`** for icons — actively maintained against `dioxus
  ^0.7` (see `.superpowers/sdd/2026-07-26-dioxus-foundation-leaderboard/task-1-report.md`
  for the crate survey that picked it over `dioxus-heroicons`).
- **No component library** in this slice (SP1). `dioxus-primitives`'
  crates.io listing is a reserved `0.0.0` placeholder, not the real library;
  the real one (`github.com/DioxusLabs/dioxus-components`) isn't published
  to crates.io. Revisit if/when a real published version lands.

## Configuration

| Env var | Meaning | Default |
|---|---|---|
| `CORE_API_URL` | Base URL the server proxies to (`src/server/proxy.rs::core_api_base`). Never influenced by the browser — no SSRF lever through the proxy target. | `http://localhost:8080` |
| `IP` | Bind address, read by the dx-bundled `server` binary itself (`dioxus_cli_config::fullstack_address_or_localhost`) — **not** this platform's usual `BIND_ADDR` convention, because the custom-router path in `main.rs` calls `dioxus::prelude::serve`, whose listener bind is internal to dioxus-server and reads `IP`/`PORT`. Must be `0.0.0.0` in a container. | `127.0.0.1` |
| `PORT` | Port to bind, same mechanism as `IP`. | `8080` |
| `PGHOST` / `PGPORT` / `PGUSER` / `PGPASSWORD` | Timescale connection parts read by `marketdata_store::PgConfig::from_env()` for the `bars` server fn. Same env names `consolidator`/`agent-runner`/`mcp-server` already read for the same database — see `crates/marketdata-store/src/lib.rs`. | `localhost` / `5432` / `trading` / `trading` |
| `MARKETDATA_DB` | Database name for the `bars` query — **not** `PGDATABASE` (the app/auth DB). Deliberately separate so this DB's migrations never collide with core-api's. | `marketdata` |

## WebSocket routing

The Dashboard's quotes feed hits `ws(s)://{browser's host}/ws` same-origin
(`src/ws/socket.rs::gateway_ws_url`) — it does not know or care which
Service actually answers that path, so whatever sits in front of web-ui has
to route `/ws` to the **gateway** Service and everything else to **web-ui**.
web-ui and gateway are separate Deployments/Services
(`deploy/k8s/base/services.yaml`); nothing in web-ui's own server proxies
`/ws` (its proxy layer, `src/server/proxy.rs`, only forwards specific REST
routes to core-api).

`deploy/k8s/base/ingress.yaml` does the path-split: an `Ingress` named
`web-ui` with two rules, `/ws` (exact) → `gateway:8080`, `/` (prefix) →
`web-ui:8080`. `local`/`ci`/`devbox` all run on k3s, which ships **Traefik**
as its default ingress controller — confirmed live against the reusable k3d
cluster (`kubectl get ingressclass` lists `traefik`) — reachable through the
k3d loadbalancer's `8080:80@loadbalancer` mapping (`deploy/k3d/bootstrap.sh`),
so this Ingress needs no extra local setup. **`prod` is a known gap**: EKS
Auto Mode doesn't install an ingress controller for `ingressClassName:
traefik` to bind to, so on `prod` this `Ingress` currently applies cleanly
but sits inert (no address, routes nothing) until a follow-on task adds the
AWS Load Balancer Controller and a prod-appropriate `IngressClass`.

**Local manual verify**: go through the Ingress-routed host
(`http://localhost:8080/`, the k3d loadbalancer port), not the Tiltfile's
direct pod port-forward (`8081:8080` — that tunnels straight to the web-ui
pod and bypasses the Ingress entirely, so `/ws` from `localhost:8081` would
hit web-ui, which has no such route, instead of gateway). The `8081`
port-forward stays useful for auth/leaderboard REST checks; it is not a
complete substitute for `8080` when exercising the Dashboard's WebSocket.

## Health routes

`/healthz`, `/readyz`, and `/metrics` are served on the **same** listener as
the app — there is only one socket, matching every other service on this
platform. This needed a small additive change to `crates/common/src/server.rs`:
it now exposes `pub fn health_router(service: &'static str) -> anyhow::Result<Router>`,
which builds the health/readyz/metrics `Router` (installing the Prometheus
recorder + spawning the clock monitor) **without** binding a listener.
`run_service` (used by every other service) is reimplemented in terms of it,
behavior-preserving. `main.rs`'s server entry point does:

```rust
serve(|| async {
    let router = axum::Router::new()
        .serve_dioxus_application(ServeConfig::new(), App)
        .merge(common::health_router("web-ui")?);
    Ok(router)
});
```

This was necessary because `dioxus_server::serve` (the public custom-router
entry point) owns the bind+accept loop itself — there's no way to hand it an
already-bound listener — so the health routes have to be merged into the
*router*, not bolted on with a second `axum::serve` call.

## Building

Two separate cargo builds — the WASM client and the native server — bundled
together by `dx`:

```sh
# One-time: dx (dioxus-cli), pinned to the workspace's dioxus = "0.7.9"
cargo binstall dioxus-cli@0.7.9 -y
rustup target add wasm32-unknown-unknown

# Tailwind MUST be built before `dx bundle` — dx embeds whatever is on disk
# at assets/tailwind.css right now, it does not invoke npm itself. And `npm
# ci`/`npm install` MUST run before invoking the Tailwind CLI: running
# `npx @tailwindcss/cli` without node_modules installed silently drops theme
# classes (colors/spacing) instead of erroring.
cd services/web-ui
npm ci
npm run build:css      # tailwindcss -i ./input.css -o ./assets/tailwind.css --minify

# Bundles both halves (wasm32 client + native server) in one invocation.
# Confirmed output layout for dx 0.7.9: target/dx/web-ui/release/web/{server,public/}
dx bundle --web --release
```

Quick local sanity checks used while building this (both green):

```sh
cargo build -p web-ui                                                        # native/server target
cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown  # wasm/client target
```

To run the bundled server directly:

```sh
cd target/dx/web-ui/release/web
IP=0.0.0.0 PORT=8080 CORE_API_URL=http://localhost:8080 ./server
```

## Docker image

`Dockerfile` is a three-stage build distinct from the shared root
`Dockerfile` (which builds every other service via `ARG SERVICE` and needs
librdkafka/protobuf/cmake for the bus): a `node:20-slim` stage for the
Tailwind CLI, a `rust:1-slim-trixie` stage with `dx` + the wasm32 target that
runs `dx bundle --web --release`, and a slim `debian:trixie-slim` runtime
stage that just copies the bundle output and runs `server`.

**Trixie, not bookworm.** The plain-service Dockerfile builds on
`rust:1-slim-bookworm`. The prebuilt `dx` binary that `cargo binstall
dioxus-cli@0.7.9` fetches requires `glibc >= 2.39`; Debian bookworm ships
2.36, so `dx` fails immediately with `` GLIBC_2.39' not found ``. Debian
trixie ships glibc 2.41, which works — confirmed by building this image.
The runtime stage must match (also trixie-based), since the compiled
`server` binary itself links against the builder's glibc, not just `dx`.

```sh
docker build -f services/web-ui/Dockerfile -t capybara/web-ui:dev .
docker run --rm -p 8080:8080 -e CORE_API_URL=http://host.docker.internal:8080 capybara/web-ui:dev
curl localhost:8080/healthz
```

## Deploy

`deploy/k8s/base/services.yaml` has a `web-ui` Deployment + Service
alongside every other service (env: `CORE_API_URL=http://core-api:8080`,
`IP=0.0.0.0`, `PORT=8080`; `envFrom: trading-config` for the shared
`PGHOST`/`PGPORT`/`PGUSER`/`PGDATABASE`/`MARKETDATA_DB` non-secret config
plus the optional `trading-secrets` `secretRef`, and an explicit `PGPASSWORD`
remap from that same Secret's `POSTGRES_PASSWORD` key — mirrors
`consolidator`/`agent-runner`/`mcp-server`'s marketdata wiring exactly, no
new Secret). `deploy/k8s/base/ingress.yaml` adds the `/ws`→gateway,
`/`→web-ui path split (see "WebSocket routing" above).
`deploy/k8s/overlays/local/kustomization.yaml` retags its image to `:dev`.
The `Tiltfile` builds it with its own `docker_build` call (its Dockerfile
differs too much from the shared `SERVICE=`-arg image to fit that loop) and
port-forwards it at `8081:8080` (REST-only local access — see "WebSocket
routing" above for why the Dashboard's live feed needs the Ingress-routed
`8080` instead).
