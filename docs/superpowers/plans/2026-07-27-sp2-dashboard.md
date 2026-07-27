# SP2 — Dashboard + Live Market Data — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a live-market-data Dashboard to `services/web-ui` (Dioxus 0.7.9): a gateway-WebSocket-fed live quotes table + connection status, and candlestick charts (Timescale history + a live mid-price candle) rendered with `trading-charts-dioxus`. Read-only; reuses SP1 auth. React `web/` untouched.

**Architecture:** A WASM WebSocket client connects browser→gateway `/ws`, subscribes, and folds `quote.update` messages into Dioxus signals (pure parse/fold/reconnect logic factored out for tests; the `web-sys` socket is a thin shell). A `#[server]` fn reads historical 1m candles from Timescale via `marketdata-store`. The chart overlays a live-forming mid-price candle (gateway has no trade stream) on the history. Design: `docs/superpowers/specs/2026-07-27-sp2-dashboard-design.md`.

**Tech Stack:** Rust, Dioxus 0.7.9 (web/server), trading-charts-dioxus, web-sys/gloo-net (WASM WS), marketdata-store, rust_decimal, Tailwind.

## Global Constraints

- **web-ui = read-only market data, zero trading logic, not an auth authority.** No orders in SP2. Reuses SP1's `RequireAuth` cookie-forwarding guard.
- **Money is never a float on the wire / in storage.** Prices are decimal strings from the gateway + Timescale; `rust_decimal::Decimal` in server code. f64 appears ONLY inside chart rendering math and the live-candle O/H/L/C tracking used for the visual — never a persisted/re-emitted money value, never displayed as an authoritative price string (displayed prices render the decimal string verbatim).
- **Additive / non-destructive.** New screen + route + WS client + one `#[server]` fn + the chart dep. React `web/` + existing web-ui screens unchanged. No proto/topic/schema/order-path change; `md_bars_1m` read-only. `marketdata-store` + marketdata PG env are **server-feature-only** deps of web-ui (WASM client never compiles them).
- **WASM stays green.** Every task ends with `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown` EXIT 0.
- **Verify with `cargo test --workspace` and CHECK THE EXIT CODE** (a "test result" grep masks compile failures; `cargo check` skips `#[cfg(test)]`). `cargo fmt --all --check` + `cargo clippy --workspace --all-targets -- -D warnings` clean each commit.
- **Stage only changed files** (NEVER `git add -A`). Conventional commits, attribution disabled. Branch `sp2-dashboard` (current).

## Ground truth (verified — use these)

- Gateway `ServerMsg` is `#[serde(tag="type")]` with variants: `"snapshot"`, `"quote.update"` → `QuoteUpdate { instrument_id: String, bid_px: String, bid_sz: String, ask_px: String, ask_sz: String, mid: String, ts_ns: i64 }` (all money = decimal STRINGS), `"order.update"`, `"position.update"`, `"pong"`, `"error"`. `ClientMsg` = `{"type":"subscribe","instruments":[...]}` / `{"type":"ping"}`. SP2 consumes `quote.update` + `snapshot` only.
- The browser WS URL is same-origin: `ws(s)://{host}/ws` (protocol from page). Mirror `web/src/ws/GatewayClient.ts`.
- `marketdata_store::fetch_bars(&PgPool, instrument_id, span, from_ns, to_ns) -> Result<Vec<spec_engine::Bar>, _>`; `spec_engine::Bar { open, high, low, close, volume: Decimal, ts_ns: i64 }`. `marketdata_store::{PgConfig::from_env, connect}` (the MCP server uses these). PG env: `PG*` + `MARKETDATA_DB`.
- Dioxus 0.7.9 facts (from SP1): bare `#[server]`; `use_server_future`; `#[cfg(feature="server")]` for server-only modules; server-only crates go under the `server` feature in Cargo.toml.

---

### Task 1: `trading-charts-dioxus` spike + adopt (go/no-go) — GATING

Prove the committed chart dependency works on Dioxus 0.7.9 + WASM, then render a static candlestick chart from hardcoded candles. If it can't work, STOP and escalate (user committed to it; no silent fallback).

**Files:**
- Modify: `services/web-ui/Cargo.toml` (add `trading-charts-dioxus`), root `Cargo.toml` if a workspace entry is wanted
- Create: `services/web-ui/src/components/chart.rs` (a `CandleChart` component + a `Candle` view struct)
- Modify: `services/web-ui/src/components/mod.rs` (`pub mod chart;`), `services/web-ui/src/app.rs` (temporarily mount the demo chart to prove render, remove in Task 5)

**Interfaces:**
- Produces: `components::chart::{Candle, CandleChart}` — `Candle { ts_ns: i64, open: f64, high: f64, low: f64, close: f64 }` (chart-render values; the SOURCE prices are decimal strings, converted to f64 only at the chart boundary), and a `CandleChart` component taking `Vec<Candle>`.

- [ ] **Step 1 — SPIKE (record in the report's "Chart Findings"):** Add `trading-charts-dioxus` (confirm exact crate name + current 0.2.x version + the Dioxus-version it targets on crates.io; the SP1 spike noted 0.2.0 targets dioxus ^0.7). Determine its API: what component(s) it exposes, what data shape it takes (a list of OHLC points — field names/types), and any required feature flags or peer setup. Write a MINIMAL `CandleChart` that renders 3-5 hardcoded candles. **Build BOTH targets:** `cargo build -p web-ui` (server) and `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`. If it does NOT compile to WASM under Dioxus 0.7.9, or its API is unusable, **STOP → report BLOCKED** with the exact error + what you tried (do NOT hand-roll a fallback — the user committed to this lib and wants to know if it's viable).

- [ ] **Step 2 — Adopt.** With the API confirmed, implement `services/web-ui/src/components/chart.rs`:
  - `pub struct Candle { pub ts_ns: i64, pub open: f64, pub high: f64, pub low: f64, pub close: f64 }`.
  - A pure `pub fn candle_from_strings(ts_ns: i64, open: &str, high: &str, low: &str, close: &str) -> Option<Candle>` that parses decimal strings → f64 for the chart (returns None on unparseable — never panics). Unit-test it (valid parse; a bad string → None).
  - `#[component] pub fn CandleChart(candles: Vec<Candle>) -> Element` wrapping the `trading-charts-dioxus` chart with the confirmed API. Empty candles → a "no data" placeholder (Tailwind).

- [ ] **Step 3 — Prove render.** Temporarily mount `CandleChart` with hardcoded candles in `App` (or a scratch route) so both builds exercise it. (Task 5 replaces this with the real dashboard mount.)

- [ ] **Step 4 — Verify + commit.** `cargo test -p web-ui` (the `candle_from_strings` test passes); both builds EXIT 0; `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(web-ui): trading-charts-dioxus candlestick chart component`.

---

### Task 2: Bars `#[server]` fn (Timescale history)

A server-only function reading historical 1m candles from Timescale via `marketdata-store`, returning decimal-string bars.

**Files:**
- Modify: `services/web-ui/Cargo.toml` (add `marketdata-store` under the `server` feature; add `rust_decimal` if not present)
- Modify: `services/web-ui/src/api.rs` (add `BarView` + the `bars` `#[server]` fn), `services/web-ui/src/server/mod.rs` if a helper is wanted

**Interfaces:**
- Consumes: `marketdata_store::{PgConfig, connect, fetch_bars}`.
- Produces: `api::BarView { ts_ns: i64, open: String, high: String, low: String, close: String, volume: String }`; `#[server] async fn bars(instrument_id: String, span: String, from_ns: i64, to_ns: i64) -> Result<Vec<BarView>, ServerFnError>`.

- [ ] **Step 1 — `BarView` + mapping test** in `api.rs` (mirror MCP's `bar_to_view`):

```rust
#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct BarView {
    pub ts_ns: i64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub volume: String,
}

#[cfg(feature = "server")]
fn bar_to_view(b: &spec_engine::Bar) -> BarView {
    BarView {
        ts_ns: b.ts_ns,
        open: b.open.to_string(),
        high: b.high.to_string(),
        low: b.low.to_string(),
        close: b.close.to_string(),
        volume: b.volume.to_string(),
    }
}
```

  Add a `#[cfg(all(test, feature = "server"))]` test that `bar_to_view` renders OHLCV as the decimal strings (e.g. high `110.5` → "110.5"). (`spec-engine` is available server-side via `marketdata-store`'s dep; add it to web-ui `server` feature if needed.)

- [ ] **Step 2 — the `#[server]` fn** in `api.rs`:

```rust
#[server]
pub async fn bars(instrument_id: String, span: String, from_ns: i64, to_ns: i64) -> Result<Vec<BarView>, ServerFnError> {
    // server-only body: connect (a per-call connect is acceptable at dev scale),
    // fetch_bars, map to BarView. On DB error, log a safe summary server-side +
    // return a generic ServerFnError ("could not load bars") — no internal host
    // leak (SP1 posture).
}
```

  Write the real body: `marketdata_store::connect(&marketdata_store::PgConfig::from_env())` then `fetch_bars(...)`, map with `bar_to_view`, generic error on failure. Cap the returned Vec reasonably (a 1m chart doesn't need unbounded history). `marketdata-store` + `spec-engine` are server-feature-only (WASM client never compiles them — confirm the WASM build stays green).

- [ ] **Step 3 — Verify + commit.** `cargo test -p web-ui` (mapping test); both builds EXIT 0 (esp. WASM — marketdata-store must NOT leak into the client); `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(web-ui): bars server function (Timescale history)`.

---

### Task 3: Gateway WebSocket client — pure core + socket shell

The WASM WS client: pure `ServerMsg` parse + `MarketState` fold + reconnect-backoff (unit-tested), and the `web-sys`/`gloo-net` socket shell that drives them into Dioxus signals with a connection-status signal.

**Files:**
- Create: `services/web-ui/src/ws/mod.rs` (module), `services/web-ui/src/ws/protocol.rs` (pure: `ServerMsg`, `QuoteUpdate`, `MarketState`, `fold`, `subscribe_json`, `backoff_delay_ms`, `effective_mid`), `services/web-ui/src/ws/socket.rs` (the `web-sys` shell + status signal)
- Modify: crate module decls (`mod ws;` in `lib.rs`/`main.rs` as the crate structure requires)
- Modify: `services/web-ui/Cargo.toml` (add `web-sys`/`gloo-net`/`futures`/`wasm-bindgen-futures` under the `web` feature as the build requires; confirm exact crates for a Dioxus 0.7 WASM WS)

**Interfaces:**
- Produces: `ws::protocol::{ServerMsg, QuoteUpdate, MarketState, Status, fold, subscribe_json, backoff_delay_ms, effective_mid}`; `ws::socket::use_gateway(instruments) -> (Signal<MarketState>, Signal<Status>)` (a Dioxus hook driving a live socket).

- [ ] **Step 1 — pure protocol + tests** in `services/web-ui/src/ws/protocol.rs`:

```rust
//! Pure, WASM-safe gateway WS protocol: parse the ServerMsg wire, fold quotes
//! into MarketState, build the subscribe frame, compute reconnect backoff.
//! No web-sys / no I/O here — that lives in socket.rs and stays untested-by-unit.

use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct QuoteUpdate {
    pub instrument_id: String,
    #[serde(default)] pub bid_px: String,
    #[serde(default)] pub bid_sz: String,
    #[serde(default)] pub ask_px: String,
    #[serde(default)] pub ask_sz: String,
    #[serde(default)] pub mid: String,
    pub ts_ns: i64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type")]
pub enum ServerMsg {
    #[serde(rename = "snapshot")] Snapshot { #[serde(default)] quotes: Vec<QuoteUpdate> },
    #[serde(rename = "quote.update")] Quote(QuoteUpdate),
    #[serde(rename = "order.update")] Order(serde_json::Value),      // SP3
    #[serde(rename = "position.update")] Position(serde_json::Value),// SP3
    #[serde(rename = "pong")] Pong,
    #[serde(rename = "error")] Error { #[serde(default)] message: String },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarketState {
    pub quotes: BTreeMap<String, QuoteUpdate>, // by instrument_id
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status { Connecting, Open, Reconnecting }

/// Effective mid for a quote: `mid` if non-empty and parseable, else the
/// bid/ask midpoint. Returns None if neither is available.
pub fn effective_mid(q: &QuoteUpdate) -> Option<rust_decimal::Decimal> {
    use std::str::FromStr;
    let m = q.mid.trim();
    if !m.is_empty() {
        if let Ok(d) = rust_decimal::Decimal::from_str(m) { return Some(d); }
    }
    let bid = rust_decimal::Decimal::from_str(q.bid_px.trim()).ok()?;
    let ask = rust_decimal::Decimal::from_str(q.ask_px.trim()).ok()?;
    Some((bid + ask) / rust_decimal::Decimal::from(2))
}

/// Fold one message into state (quotes only; SP3 handles orders/positions).
pub fn fold(mut state: MarketState, msg: ServerMsg) -> MarketState {
    match msg {
        ServerMsg::Quote(q) => { state.quotes.insert(q.instrument_id.clone(), q); }
        ServerMsg::Snapshot { quotes } => {
            for q in quotes { state.quotes.insert(q.instrument_id.clone(), q); }
        }
        _ => {}
    }
    state
}

pub fn subscribe_json(instruments: &[String]) -> String {
    serde_json::json!({ "type": "subscribe", "instruments": instruments }).to_string()
}

/// Reconnect backoff: 250ms doubling, capped at 5s. attempt starts at 0.
pub fn backoff_delay_ms(attempt: u32) -> u64 {
    let shifted = 250u64.saturating_mul(1u64 << attempt.min(5));
    shifted.min(5000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quote_update() {
        let m: ServerMsg = serde_json::from_str(
            r#"{"type":"quote.update","instrument_id":"AAPL.US","bid_px":"100.25","bid_sz":"1","ask_px":"100.27","ask_sz":"1","mid":"","ts_ns":1}"#
        ).unwrap();
        assert!(matches!(m, ServerMsg::Quote(ref q) if q.instrument_id == "AAPL.US"));
    }

    #[test]
    fn fold_updates_the_right_instrument() {
        let s = fold(MarketState::default(), ServerMsg::Quote(QuoteUpdate{
            instrument_id: "BTC-USD.X".into(), bid_px: "1".into(), ask_px: "3".into(),
            mid: "".into(), bid_sz: "".into(), ask_sz: "".into(), ts_ns: 1 }));
        assert_eq!(s.quotes.len(), 1);
        assert!(s.quotes.contains_key("BTC-USD.X"));
    }

    #[test]
    fn effective_mid_prefers_mid_then_bidask() {
        let q = |mid: &str, bid: &str, ask: &str| QuoteUpdate {
            instrument_id: "X".into(), bid_px: bid.into(), ask_px: ask.into(),
            mid: mid.into(), bid_sz: "".into(), ask_sz: "".into(), ts_ns: 0 };
        assert_eq!(effective_mid(&q("5", "1", "3")).unwrap().to_string(), "5");
        assert_eq!(effective_mid(&q("", "1", "3")).unwrap().to_string(), "2");
        assert!(effective_mid(&q("", "", "")).is_none());
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_delay_ms(0), 250);
        assert_eq!(backoff_delay_ms(1), 500);
        assert_eq!(backoff_delay_ms(10), 5000); // capped
    }

    #[test]
    fn subscribe_json_round_trips() {
        let v: serde_json::Value = serde_json::from_str(&subscribe_json(&["AAPL.US".into()])).unwrap();
        assert_eq!(v["type"], "subscribe");
        assert_eq!(v["instruments"][0], "AAPL.US");
    }
}
```

- [ ] **Step 2 — Run pure tests → PASS.** `cargo test -p web-ui protocol`. Register `mod ws;` + `pub mod protocol;`.

- [ ] **Step 3 — socket shell** in `services/web-ui/src/ws/socket.rs` (`#[cfg(feature = "web")]` so the server build doesn't need web-sys): a Dioxus hook `use_gateway(instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>)` that builds the same-origin `ws(s)://{host}/ws` URL (via `web_sys::window().location()`), opens a `gloo_net::websocket::futures::WebSocket` (or `web-sys` WebSocket), on-open sends `subscribe_json`, on-message `fold`s into the `MarketState` signal, tracks `Status`, and on-close reconnects using `backoff_delay_ms` + re-subscribes. Confirm the exact WASM WS crate/API in this task (gloo-net futures WebSocket is the common Dioxus-0.7 choice) and record it. Keep the socket code minimal — all decisions live in the pure layer. Do NOT unit-test the socket (I/O shell); it's exercised in the Task 6 live verify.

- [ ] **Step 4 — Verify + commit.** `cargo test -p web-ui` (pure ws tests pass); both builds EXIT 0 (the server build must not require web-sys — gate `socket.rs` to `web`); `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(web-ui): gateway WebSocket client (pure protocol + socket shell)`.

---

### Task 4: Live mid-candle fold + chart wiring

Build the live-forming 1m candle from the quote-mid stream (pure, tested) and wire the chart to show Timescale history + the live candle.

**Files:**
- Create: `services/web-ui/src/ws/candle.rs` (pure live-candle fold)
- Modify: `services/web-ui/src/components/chart.rs` (accept history + an optional live candle), `services/web-ui/src/ws/mod.rs`

**Interfaces:**
- Consumes: `ws::protocol::{QuoteUpdate, effective_mid}`, `components::chart::Candle`.
- Produces: `ws::candle::{LiveCandle, fold_quote_into_candle}` — folds a quote-mid into the current 1m bucket.

- [ ] **Step 1 — pure live-candle fold + tests** in `services/web-ui/src/ws/candle.rs`:

```rust
//! Build the live-forming 1m candle from quote mids. Pure + deterministic.
use rust_decimal::Decimal;
use crate::ws::protocol::{QuoteUpdate, effective_mid};

const NS_PER_MIN: i64 = 60_000_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct LiveCandle {
    pub bucket_start_ns: i64,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
}

fn bucket(ts_ns: i64) -> i64 { ts_ns - ts_ns.rem_euclid(NS_PER_MIN) }

/// Fold a quote into the live candle. A quote in a NEW 1m bucket starts a fresh
/// candle; within the same bucket it updates high/low/close. Ignores quotes with
/// no resolvable mid. Returns the (possibly new) candle.
pub fn fold_quote_into_candle(cur: Option<LiveCandle>, q: &QuoteUpdate) -> Option<LiveCandle> {
    let mid = effective_mid(q)?;
    let b = bucket(q.ts_ns);
    match cur {
        Some(c) if c.bucket_start_ns == b => Some(LiveCandle {
            high: c.high.max(mid), low: c.low.min(mid), close: mid, ..c
        }),
        _ => Some(LiveCandle { bucket_start_ns: b, open: mid, high: mid, low: mid, close: mid }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn q(mid: &str, ts: i64) -> QuoteUpdate {
        QuoteUpdate { instrument_id: "X".into(), bid_px: "".into(), ask_px: "".into(),
            mid: mid.into(), bid_sz: "".into(), ask_sz: "".into(), ts_ns: ts }
    }
    fn d(s: &str) -> Decimal { s.parse().unwrap() }

    #[test]
    fn first_quote_sets_open() {
        let c = fold_quote_into_candle(None, &q("100", 5)).unwrap();
        assert_eq!(c.open, d("100")); assert_eq!(c.close, d("100"));
    }

    #[test]
    fn same_bucket_tracks_high_low_close() {
        let c = fold_quote_into_candle(None, &q("100", 1_000));
        let c = fold_quote_into_candle(c, &q("110", 2_000));
        let c = fold_quote_into_candle(c, &q("90", 3_000)).unwrap();
        assert_eq!(c.open, d("100")); assert_eq!(c.high, d("110"));
        assert_eq!(c.low, d("90")); assert_eq!(c.close, d("90"));
    }

    #[test]
    fn new_bucket_starts_fresh_candle() {
        let c = fold_quote_into_candle(None, &q("100", 1));
        let c = fold_quote_into_candle(c, &q("200", NS_PER_MIN + 1)).unwrap();
        assert_eq!(c.open, d("200")); assert_eq!(c.high, d("200"));
    }
}
```

- [ ] **Step 2 — Run → tests PASS.** `cargo test -p web-ui candle`.

- [ ] **Step 3 — chart accepts history + live candle.** Extend `CandleChart` (or add a wrapper) to take the historical `Vec<Candle>` plus an optional live `Candle` (converted from `LiveCandle` via a `Decimal→f64` boundary — reuse `candle_from_strings` by `to_string()` or a direct `to_f64`) and append/replace the last bucket. Keep the string/Decimal→f64 conversion at the chart boundary only (money stays Decimal/string up to here). If the live candle shares the newest bucket with a historical bar, the live one supersedes it.

- [ ] **Step 4 — Verify + commit.** `cargo test -p web-ui` (candle tests pass); both builds EXIT 0; `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(web-ui): live mid-price candle fold + chart overlay`.

---

### Task 5: Dashboard screen + routing/nav

Assemble the Dashboard: connection status + live quotes table + candlestick chart, wired to the WS hook + the bars server-future. Add routing + cross-nav with the Leaderboard.

**Files:**
- Create: `services/web-ui/src/screens/dashboard.rs`
- Modify: `services/web-ui/src/screens/mod.rs`, `services/web-ui/src/app.rs` (route `/dashboard` behind `RequireAuth`; a small shared nav header linking Dashboard ↔ Leaderboard), `services/web-ui/src/components/mod.rs` (a `NavHeader` component if shared)

**Interfaces:**
- Consumes: `ws::socket::use_gateway`, `ws::candle::fold_quote_into_candle`, `api::bars`, `components::chart::CandleChart`, `ws::protocol::{MarketState, Status, effective_mid}`.

- [ ] **Step 1 — a pure display helper + test** in `dashboard.rs`: `status_label(Status) -> (&'static str, &'static str)` returning (text, tailwind-class) for `Open`→("live", green classes), `Connecting`→("connecting…", …), `Reconnecting`→("reconnecting…", …). Unit-test the mapping (each variant → distinct text).

- [ ] **Step 2 — the Dashboard component.** Default instruments (a small hardcoded SP2 set, e.g. `["BTC-USD.X","AAPL.US","SPY.US"]` — note it; SP-later can make it configurable). `let (market, status) = use_gateway(instruments)`. A live-candle signal folded from `market`'s quote for the charted instrument. `use_server_future(move || api::bars(instrument, "1m".into(), from_ns, to_ns))` for history — compute the window (last N hours) from the browser clock via `js_sys::Date::now()` (gated to `web`; on the server-render pass use a fixed fallback window so SSR doesn't need the JS clock). Render: `NavHeader` + status indicator (`status_label`) + a Tailwind quotes table (from `market.quotes`, prices rendered as the decimal strings verbatim) + `CandleChart` (history + live candle). Loading/error/empty states for the chart.

- [ ] **Step 3 — routing + nav.** In `app.rs`: add `#[route("/dashboard")] Dashboard {}` behind `RequireAuth`; add a `NavHeader` (Dashboard | Leaderboard) shown on both authed screens. Keep `/` = Leaderboard, `/dashboard` = Dashboard, cross-link both. Remove the Task-1 temporary demo chart mount.

- [ ] **Step 4 — Verify + commit.** `cargo test -p web-ui` (status_label + all prior tests pass); both builds EXIT 0; `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(web-ui): live-market-data Dashboard screen + nav`.

---

### Task 6: Deploy config + local verify

Wire the marketdata PG env + WS routing for web-ui and verify the Dashboard live on k3d.

**Files:**
- Modify: `deploy/k8s/base/services.yaml` (web-ui gets the marketdata `PG*`/`MARKETDATA_DB` env — mirror how consolidator/agent-runner get it; NO new secret beyond the existing `POSTGRES_PASSWORD` secretRef the others use), `services/web-ui/README.md` (Dashboard + WS + bars), and (if needed) the ingress/gateway routing so the browser's same-origin `/ws` reaches the gateway.

**Interfaces:** none (ops).

- [ ] **Step 1 — marketdata env.** Give the web-ui Deployment the `PG*` + `MARKETDATA_DB` env the bars server fn needs (mirror the consolidator/agent-runner marketdata wiring; `PGPASSWORD` via the existing `trading-secrets` secretRef — no new secret). Confirm `kubectl kustomize deploy/k8s/overlays/local` stays valid on all 4 overlays.

- [ ] **Step 2 — WS routing.** The browser hits same-origin `/ws`. Determine how that reaches the gateway in the local k3d setup: if web-ui and the gateway are separate Services, the ingress/loadbalancer must route `/ws` → gateway (and everything else → web-ui), OR the Dashboard must target the gateway's own host. Inspect the existing local ingress/LB (`deploy/k3d/bootstrap.sh` maps `8080:80@loadbalancer`; check how the platform exposes services). Wire the minimal routing so `/ws` reaches the gateway; document it. (If nothing currently routes `/ws` locally, note it and make the smallest correct addition — an ingress rule or a documented port-forward for the manual verify.)

- [ ] **Step 3 — README.** Document the Dashboard (live quotes + status + candlestick chart), the direct-to-gateway WS, the bars-from-Timescale server fn + its marketdata env, and that it's read-only (order UI is SP3).

- [ ] **Step 4 — Local verify.** `cargo test --workspace` EXIT 0. Bring web-ui up on k3d (`tilt up`/`tilt ci`; the cluster is reusable). Port-forward web-ui; log in; load `/dashboard`; confirm: the status indicator, the quotes table (ticking if the paper feed is live, else an honest empty state), and the candlestick chart rendering Timescale history (+ a live candle if quotes flow). Document exactly what you observed (and any WS-routing gaps). If a full live run isn't possible, `docker build` web-ui to prove the image + say so.

- [ ] **Step 5 — Commit.** Commit: `chore(web-ui): Dashboard deploy config (marketdata env, WS routing) + README`.

---

## Notes for the executor

- Sequential; **Task 1 is the go/no-go spike** for `trading-charts-dioxus` — if it can't work on Dioxus 0.7/WASM, STOP + escalate (the user committed to the lib; no silent fallback). Its Chart Findings feed Tasks 4–5.
- The pure layers (ws protocol/fold/backoff/effective_mid, live-candle fold, bar mapping, candle-from-strings, status_label) are the tested core; the `web-sys` socket + the chart-lib glue are thin shells verified by build + the Task-6 live run.
- Money stays Decimal/decimal-string everywhere except the f64 handed to the chart for rendering (a visual, not a ledger) — displayed price TEXT always renders the decimal string verbatim.
- No order-path/proto/topic/schema change; `md_bars_1m` read-only; React `web/` untouched.
- Whole-branch review at the end (most capable model), then `superpowers:finishing-a-development-branch`.
- After each task: append `Task N: complete (...)` to `.superpowers/sdd/progress.md`.
