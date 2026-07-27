# SP2 — Dashboard + Live Market Data — Design

**Status:** design, pending spec review
**Date:** 2026-07-27
**Scope class:** new frontend screen on the existing `services/web-ui` Dioxus app. New WASM WebSocket surface + a Timescale-read server function. No order-path/trading change.

## Goal

Second screen of the React→Dioxus rebuild (SP2): a **live-market-data Dashboard** on the existing `services/web-ui` Dioxus app — a live quotes table + connection-status indicator fed by the gateway WebSocket, and **candlestick charts** (historical 1m candles from TimescaleDB + a live-forming candle overlaid from the WS trade stream) rendered with `trading-charts-dioxus`. Reuses SP1's cookie-forwarding auth guard. React `web/` untouched (SP5 cutover).

## Program context

Roadmap (from `docs/superpowers/specs/2026-07-24-dioxus-ui-leaderboard-design.md`): SP1 = foundation + leaderboard (DONE). **SP2 (this spec) = Dashboard + live market data.** SP3 = order-path UI (ticket + blotter). SP4 = factory. SP5 = delete `web/`. The order ticket/positions/blotter that the React Dashboard also shows are **SP3**, out of scope here — SP2 is the read-only market-data view.

## Non-negotiable constraints (inherited)

- **web-ui is not an auth authority / zero trading logic.** Read-only market data only. No orders in SP2.
- **Money is never a float.** Prices/sizes are decimal strings on the wire and `rust_decimal::Decimal` in server code. The chart library consumes numeric candle values for rendering (a chart is a visual, not a ledger) — but the wire/transport and any displayed price text stay decimal-string; f64 appears only inside the chart's rendering math, never as a stored/persisted/re-emitted money value.
- **Additive / non-destructive.** New screen + route + a WS client + one server function + the chart dep. React `web/` and all existing web-ui screens unchanged. No proto/topic/schema/order-path change. `md_bars_1m` (Timescale) is read-only.
- **No secrets in code/logs/manifests.** The bars server function uses the existing marketdata PG env (`PG*`/`MARKETDATA_DB`), no new secret.
- **WASM stays green.** Every task keeps `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown` at exit 0.

## Architecture

### 1. Gateway WebSocket client (WASM)

The browser connects **directly** to the gateway's `/ws` (same as the React app — the gateway is a separate service with its own auth; the browser's same-origin session cookie rides the WS handshake automatically). A Dioxus/WASM client using `web-sys`/`gloo-net` WebSocket:
- On open: send `{"type":"subscribe","instruments":[...]}` (the gateway's existing protocol, mirrored from `web/src/ws/GatewayClient.ts`).
- On message: parse the gateway `ServerMsg` (`#[serde(tag="type")]`: `quote.update` / `snapshot` / `order.update` / `position.update` / `pong` / `error`) and push into Dioxus signals. **The gateway streams QUOTES, not individual trades** (`QuoteUpdate {instrument_id, bid_px, bid_sz, ask_px, ask_sz, mid, ts_ns}` — decimal strings + ts). SP2 consumes `quote.update` (and `snapshot`); `order.update`/`position.update` are for SP3.
- On close/error: reconnect with backoff + re-subscribe (mirror the React client's reconnect behavior).
- Expose a **connection status** (`connecting` / `open` / `reconnecting`) signal for the status indicator.
- The message-handling + reconnect *decision logic* is factored into pure, unit-testable functions (parse a `ServerMsg`, fold it into `MarketState`, compute the next reconnect delay) — the raw `web-sys` socket is the thin I/O shell, kept out of the testable core, mirroring the SP1 proxy split.

### 2. Bars server function (Timescale history)

A `#[server]` function `bars(instrument_id, span, from_ns, to_ns) -> Result<Vec<Bar>, ServerFnError>` (server-feature-only) reads historical 1m candles from TimescaleDB via the shared `marketdata-store` crate's `fetch_bars` — the SAME direct-Timescale read the MCP server uses (the documented market-data exception to "everything through core-api"; bars are non-sensitive read-only market data, and this keeps the money-path core-api lean rather than adding a Timescale connection to it). web-ui gains `marketdata-store` + the marketdata PG env as a **server-feature-only** dependency (the WASM client never compiles it). `Bar` is a decimal-string view (ts + OHLCV strings), mirroring the MCP `BarView`.

### 3. Candlestick chart (`trading-charts-dioxus`)

**Committed dependency** (user decision). Task 1 is a **spike**: prove `trading-charts-dioxus` (0.2.x) compiles to `wasm32-unknown-unknown` under Dioxus 0.7.9 and renders candles against real bar data. If it is broken/incompatible on Dioxus 0.7, **STOP and escalate** (do not silently fall back — the user chose to commit to it). The chart component:
- Loads historical candles via `use_server_future(bars(...))`.
- Overlays a **live-forming candle** built from the gateway WS **quote-mid** stream (the gateway has no trade message — mid = `mid` field if non-empty, else `(bid_px+ask_px)/2`). The current 1m bucket updates as quotes arrive: first mid sets open, high/low track, last mid sets close. These are mid-price candles (honestly labeled), consistent with the platform's `md.crypto_mid`/mid-based market data.
- Renders one chart per selected/default instrument.

### 4. Dashboard screen + routing

- New `screens/dashboard.rs`: layout = connection-status indicator + a live **quotes table** (Tailwind, updates from WS signals) + the **candlestick chart(s)**. Read-only (no order ticket — that's SP3).
- Routing (`app.rs`): add a `/dashboard` route behind the existing `RequireAuth` guard; add nav links so an authenticated user moves between Dashboard and Leaderboard (a small shared nav header). Decide the default authenticated landing (keep Leaderboard as `/`, add Dashboard at `/dashboard`, cross-link both).

## Data flow

```
gateway /ws ──(quote.update: bid/ask/mid)──► [WASM WS client] ──► MarketState signals ──► quotes table + live mid-candle overlay
TimescaleDB md_bars_1m ──(fetch_bars)──► [bars #[server] fn] ──► historical candles ──► trading-charts-dioxus
```

## Error handling

- WS: connection drops → status flips to `reconnecting`, backoff reconnect + re-subscribe; the UI shows the live status, never a hard crash. Malformed WS frames are dropped (logged in dev), never panic.
- Bars server fn: on a Timescale error, return a generic `ServerFnError` (no internal host leak — same posture as SP1's proxy); the chart shows an empty/"no data" state.
- No unwrap/panic on the render or network path.

## Testing

- **WS core (pure):** unit-test the `ServerMsg` parse, the `MarketState` fold (a quote updates the right instrument; a trade updates the live candle bucket), and the reconnect-backoff schedule. The socket I/O shell is not unit-tested (integration/manual).
- **Bars mapping:** the `Bar` decimal-string view mapping (reuse/mirror the MCP `bar_to_view` test).
- **Live-candle fold:** first quote-mid sets open; high/low track; last mid sets close; a mid in a new 1m bucket starts a new candle; effective-mid resolution (`mid` else `(bid+ask)/2`) is unit-tested including the empty-field cases. Pure + unit-tested.
- **WASM build green** each task; **chart spike** (Task 1) is the gating proof for `trading-charts-dioxus`.
- Live verify at the end (Task N): deploy web-ui to k3d, load the Dashboard against the live gateway + Timescale, confirm quotes tick and the chart renders (or an honest "no live data" state if the paper feed is quiet).

## Decisions

1. Dashboard = live quotes + connection status + candlestick charts. Order ticket/blotter/positions are SP3 (out of scope).
2. Browser connects directly to the gateway `/ws` (same as React); pure WS-fold/reconnect logic factored out for testing.
3. Chart data = Timescale historical candles (via a web-ui `#[server]` fn reading `marketdata-store`, MCP-consistent) + a live-forming **mid-price** candle overlaid from the WS `quote.update` stream (the gateway has no trade message; mid = `mid` else `(bid+ask)/2`).
4. `trading-charts-dioxus` is a committed dependency; Task 1 spike proves it on Dioxus 0.7 or STOPS + escalates (no silent fallback).
5. Reuse SP1 cookie-forwarding auth; add `/dashboard` behind the guard + cross-nav with Leaderboard. React `web/` untouched.
6. No order-path/proto/topic/schema change; `md_bars_1m` read-only.

## Risks / follow-ups

- `trading-charts-dioxus` is low-adoption (0.2.0) — the Task-1 spike is the go/no-go; committed per user, escalate on failure.
- WASM WebSocket (`web-sys`/`gloo-net`) is a new surface for this app — the WS client task proves reconnect + subscribe against the real gateway.
- The bars server fn adds a Timescale read to web-ui's server (marketdata PG env) — documented as the MCP-consistent market-data exception; keeps core-api lean.
