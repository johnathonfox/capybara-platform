# SP3 Branch 2 — Typed WS Protocol and Read-Only Panels Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the gateway's order and position frames correct and typed end-to-end — one shared wire type under `contracts/`, no more silently-dropped frames, no more silently-zeroed positions — and land the first two read-only order-path panels on top of them.

**Architecture:** Eight tasks in a strict order: the shared wire type lands first, then the two gateway correctness fixes (I7, then I1+I2), then a one-time real WebSocket capture that freezes the corrected wire as a golden fixture, then the web-ui protocol layer that consumes it, then the one additive core-api read endpoint the positions panel needs, then the pure merge logic, then the screen. Gateway correctness lands **before** any UI consumes it, deliberately: a panel built on frames that are still being dropped or mis-filtered would be debugged twice.

**Tech Stack:** Rust (axum, tokio, redis, rust_decimal, serde, prost, sqlx, tokio-tungstenite), Dioxus 0.7.9 fullstack (SSR + WASM), Tailwind v4.

**Spec:** `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md` — Branch 2 section, plus findings I1, I2, I3, I7.

**Research:** `.superpowers/sdd/b2-research.md` — verbatim source excerpts and file:line citations, verified against HEAD `b149352`.

## Settled decisions — do not re-open

These four were decided before this plan was written. They are recorded here so no task re-litigates them.

1. **The shared WS wire type goes in `crates/contracts`** (CLAUDE.md principle #3: contracts are the source of truth). This is the **first hand-written shared wire struct** in that crate — only `proto`, `registry`, and `spec` modules exist today, so there is no sibling pattern to copy beyond module-per-concern. It **MUST compile for `wasm32-unknown-unknown` without the `validation` feature**, because `services/web-ui/Cargo.toml` depends on contracts with `default-features = false`. web-ui already carries that dependency but does not use it anywhere (`grep -rn "contracts::" services/web-ui/src/` returns nothing today); Task 5 is its first real use.

2. **The golden fixture is a ONE-TIME REAL CAPTURE, never hand-written.** `docs/legacy/LESSONS.md`: golden fixtures are captured real wire frames — the old system's fabricated fixtures stayed green while real frames failed. No captured gateway WS frame exists anywhere in the repo, and the gateway has no capture tee. Task 4 therefore stands up a local gateway, connects a real WebSocket client, captures actual frames, and writes a `PROVENANCE.md` beside them following `tools/replay/tests/fixtures/PROVENANCE.md`. **Do not build a general capture-tee mechanism inside the gateway** — that is a separate slice. If a real order or position frame cannot be produced locally, capture whatever IS genuinely obtainable (even a snapshot with empty `orders`/`positions` is a real envelope worth validating against), record explicitly what could not be captured, and **never** hand-write a frame and label it golden.

3. **The I7 fix is coordinated, not the single change the spec describes.** The spec says to mirror core-api's numeric enum fallback in `gateway/src/events.rs`. That alone does **not** fix `services/gateway/src/positions.rs::signed_filled`, which string-matches `"buy"`/`"sell"`: a numeric fallback string like `"99"` still falls through to the `_ => Decimal::ZERO` arm, so an unknown side keeps contributing nothing to the net position, silently. Task 2 therefore changes `signed_filled` to take a **typed** side that cannot represent an unknown value, moves the fallible wire→side parse to an explicit, unit-tested boundary, and makes an unrecognized side a logged-and-metered skip rather than a zero. A reviewer comparing this task to the spec should expect the difference and should not "simplify" it back.

4. **Ordering: gateway correctness lands BEFORE any UI consumes it.** Tasks 2 and 3 precede Tasks 5–8.

## Global Constraints

- **Money is never a float.** Prices and sizes are decimal strings on the wire and `rust_decimal::Decimal` in code. The only sanctioned `f64` in web-ui remains `services/web-ui/src/components/chart.rs`; the panels in this branch do not use it. Every number these panels render is the decimal string from the wire, verbatim.
- **Additive only.** No proto change, no topic rename, no SQL migration, no mutation of a published schema or an existing golden fixture. New: one Rust module under `crates/contracts`, one Redis index key, one core-api GET route, one web-ui route. Nothing existing changes shape on the wire except `side`/`status` gaining a non-empty value where they previously emitted `""`.
- **Read-only branch.** Nothing in Branch 2 may place, modify, cancel, or close an order. No `POST`, `PUT`, `PATCH`, or `DELETE` is added to any surface.
- **Both build targets green every task:**
  - `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
  - `cargo test -p web-ui --no-default-features --features server`
- **Lint gate every task:** `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`. **Check the BARE exit code.** Never pipe either to `tail`, `head`, or `echo` — the pipe's exit status masks the command's, and a fmt-dirty commit has reached `main` in this repo exactly that way.
- **SSR safety.** Any browser-only capability is isolated behind a paired `#[cfg(feature = "web")]` / `#[cfg(not(feature = "web"))]` pair of free functions with the *same signature*, both called **unconditionally** from the component body, so hook-call order is identical within whichever build compiled. `services/web-ui/src/screens/dashboard.rs:56-88` is the existing example; follow it exactly rather than inventing a second seam.
- **Re-render isolation.** Quotes tick continuously and Dioxus signals subscribe at whole-signal granularity. Every consumer of orders/positions sits behind a `use_memo` whose output type derives `PartialEq`. `ReadSignal<T>` goes down to children; `EventHandler<T>` comes up. Never hand a writable `Signal` to a child.
- **Position filtering compares as `Decimal`, never as a string.** The legacy React code used `net_qty !== "0"`, which renders `"0.00"` as an open position.
- **No secrets in code, logs, manifests, or fixtures.** A captured fixture is inspected for account numbers, API keys, and secrets before it is committed.
- Conventional commits. Stage explicit paths only — **never** `git add -A` or `git add .` (tracked `.env.example` holds real secrets).

---

### Task 1: `contracts::ws` — the shared order/position wire type

Today the same two entities are hand-maintained as three different shapes: `services/gateway/src/events.rs` (`OrderUpdate`/`PositionUpdate`, `Serialize`-only for positions), `services/web-ui/src/ws/protocol.rs` (`serde_json::Value` placeholders marked `// SP3`), and `services/core-api/src/submit/orders.rs` (`OrderView`, a wider row with a *different string vocabulary*). CLAUDE.md principle #3 puts the wire truth under `contracts/`.

This is the first hand-written shared wire struct in `crates/contracts` — the crate has only `proto`, `registry`, and `spec` modules. Treat it as a new module, not an extension of one.

Two vocabularies exist and both must survive. The gateway emits lowercase dotted-event strings (`"buy"`, `"partially_filled"`); core-api emits the proto `as_str_name()` constants (`"BUY"`, `"PARTIALLY_FILLED"`, and `"STATUS_UNSPECIFIED"` for the zero value). The blotter in Task 7 merges rows from both, so this module owns the canonicalization — one place, unit-tested, rather than an ad-hoc `to_lowercase()` in a render function.

`QuoteUpdate` is deliberately **not** moved here. web-ui's copy carries `#[serde(default)]` on every money field and the gateway's does not; unifying them is a behavior change to the shipped quote path with no Branch 2 benefit. That divergence is recorded in the module doc so the next person does not think it was missed.

**Files:**
- Create: `crates/contracts/src/ws.rs`
- Modify: `crates/contracts/src/lib.rs` (declare `pub mod ws;` and document it)
- Test: `crates/contracts/src/ws.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `crate::proto::orders::{Side as ProtoSide, Status as ProtoStatus}` (prost-generated, each has `try_from(i32)` and `as_str_name()`).
- Produces, all consumed by later tasks:
  - `contracts::ws::OrderUpdate { order_id: String, instrument_id: String, side: String, status: String, qty: String, filled_qty: String, avg_fill_px: String, ts_ns: i64 }`
  - `contracts::ws::PositionUpdate { instrument_id: String, net_qty: String }`
  - `contracts::ws::OrderSide` (enum `Buy`/`Sell`) with `OrderSide::from_wire(&str) -> Option<OrderSide>` and `OrderSide::as_wire(self) -> &'static str`
  - `contracts::ws::side_wire(i32) -> String`, `contracts::ws::status_wire(i32) -> String`
  - `contracts::ws::canonical_side(&str) -> String`, `contracts::ws::canonical_status(&str) -> String`
  - `contracts::ws::{SIDE_BUY, SIDE_SELL}` (`&'static str`)

- [ ] **Step 1: Write the failing tests**

Create `crates/contracts/src/ws.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_sides_and_statuses_render_the_gateway_wire_spelling() {
        assert_eq!(side_wire(1), "buy");
        assert_eq!(side_wire(2), "sell");
        assert_eq!(status_wire(1), "new");
        assert_eq!(status_wire(2), "accepted");
        assert_eq!(status_wire(3), "partially_filled");
        assert_eq!(status_wire(4), "filled");
        assert_eq!(status_wire(5), "canceled");
        assert_eq!(status_wire(6), "rejected");
        assert_eq!(status_wire(7), "expired");
    }

    #[test]
    fn an_unknown_enum_int_falls_back_to_the_number_never_the_empty_string() {
        // Finding I7. The gateway used to emit "" here, indistinguishable on
        // the client from a genuinely absent field. core-api already falls
        // back to the number (submit/orders.rs::side_name); this matches it.
        assert_eq!(side_wire(99), "99");
        assert_eq!(side_wire(-1), "-1");
        assert_eq!(status_wire(99), "99");
        assert!(!side_wire(99).is_empty());
        assert!(!status_wire(99).is_empty());
    }

    #[test]
    fn the_proto_zero_value_renders_as_unspecified_not_as_empty() {
        assert_eq!(side_wire(0), "unspecified");
        assert_eq!(status_wire(0), "unspecified");
    }

    #[test]
    fn both_vocabularies_canonicalize_to_the_gateway_spelling() {
        // core-api's spelling (proto as_str_name).
        assert_eq!(canonical_side("BUY"), "buy");
        assert_eq!(canonical_side("SIDE_UNSPECIFIED"), "unspecified");
        assert_eq!(canonical_status("FILLED"), "filled");
        assert_eq!(canonical_status("PARTIALLY_FILLED"), "partially_filled");
        assert_eq!(canonical_status("STATUS_UNSPECIFIED"), "unspecified");
        // The gateway's spelling is already canonical and survives unchanged.
        assert_eq!(canonical_side("buy"), "buy");
        assert_eq!(canonical_status("partially_filled"), "partially_filled");
    }

    #[test]
    fn canonicalization_never_blanks_a_value_it_does_not_recognize() {
        assert_eq!(canonical_side("99"), "99");
        assert_eq!(canonical_status("99"), "99");
        assert_eq!(canonical_status("something_new"), "something_new");
        assert_eq!(canonical_side(""), "");
    }

    #[test]
    fn a_side_parses_from_either_vocabulary() {
        assert_eq!(OrderSide::from_wire("buy"), Some(OrderSide::Buy));
        assert_eq!(OrderSide::from_wire("sell"), Some(OrderSide::Sell));
        assert_eq!(OrderSide::from_wire("BUY"), Some(OrderSide::Buy));
        assert_eq!(OrderSide::from_wire("SIDE_SELL"), Some(OrderSide::Sell));
        assert_eq!(OrderSide::Buy.as_wire(), SIDE_BUY);
        assert_eq!(OrderSide::Sell.as_wire(), SIDE_SELL);
    }

    #[test]
    fn an_unrecognized_side_is_none_not_a_default() {
        // This is the type-level half of the I7 fix: a caller doing position
        // arithmetic literally cannot obtain an `OrderSide` for a value it
        // does not understand, so it cannot silently score it as zero.
        assert_eq!(OrderSide::from_wire("99"), None);
        assert_eq!(OrderSide::from_wire(""), None);
        assert_eq!(OrderSide::from_wire("unspecified"), None);
        assert_eq!(OrderSide::from_wire("buys"), None);
        // Round-trip through the wire fallback: an unknown proto int becomes
        // a number string, which is still not a side.
        assert_eq!(OrderSide::from_wire(&side_wire(99)), None);
    }

    #[test]
    fn order_update_round_trips_with_money_as_strings() {
        let o = OrderUpdate {
            order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            status: "filled".into(),
            qty: "10".into(),
            filled_qty: "10".into(),
            avg_fill_px: "100.26".into(),
            ts_ns: 7,
        };
        let v = serde_json::to_value(&o).unwrap();
        assert_eq!(v["qty"], "10"); // string, not number
        assert_eq!(v["avg_fill_px"], "100.26");
        assert_eq!(v["ts_ns"], 7); // number
        let back: OrderUpdate = serde_json::from_value(v).unwrap();
        assert_eq!(back, o);
    }

    #[test]
    fn position_update_round_trips() {
        let p = PositionUpdate {
            instrument_id: "BTC-USD.X".into(),
            net_qty: "0.001".into(),
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["net_qty"], "0.001");
        let back: PositionUpdate = serde_json::from_value(v).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn a_frame_missing_an_optional_money_field_still_parses() {
        // Real frames always carry every field, but a client that fails to
        // parse an order because avg_fill_px was absent would drop the whole
        // row rather than show it — the wrong failure mode for a blotter.
        let o: OrderUpdate = serde_json::from_str(
            r#"{"order_id":"o1","instrument_id":"AAPL.US","ts_ns":1}"#,
        )
        .unwrap();
        assert_eq!(o.order_id, "o1");
        assert_eq!(o.avg_fill_px, "");
        assert_eq!(o.side, "");
    }

    #[test]
    fn a_frame_missing_its_identity_field_is_rejected() {
        // The opposite call: a row with no order_id cannot be keyed, so it is
        // a parse failure, not a blank row.
        assert!(serde_json::from_str::<OrderUpdate>(r#"{"instrument_id":"AAPL.US","ts_ns":1}"#).is_err());
        assert!(serde_json::from_str::<PositionUpdate>(r#"{"net_qty":"1"}"#).is_err());
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p contracts ws`
Expected: FAIL — `error[E0433]: failed to resolve: use of undeclared crate or module 'ws'` / the module is not declared and none of `side_wire`, `OrderSide`, `OrderUpdate`, `PositionUpdate` exist.

- [ ] **Step 3: Write the module**

Prepend to `crates/contracts/src/ws.rs`:

```rust
//! Shared client-websocket wire types for the order path.
//!
//! CLAUDE.md principle #3 makes `contracts/` the source of truth for anything
//! that crosses a process boundary. Before this module the gateway
//! (`services/gateway/src/events.rs`) and web-ui
//! (`services/web-ui/src/ws/protocol.rs`) each hand-maintained their own
//! shape for the same two entities, and web-ui's was a `serde_json::Value`
//! placeholder that silently discarded every frame. These structs are now the
//! single definition both sides use.
//!
//! **WASM.** This module must keep compiling for `wasm32-unknown-unknown`
//! with `--no-default-features`: `services/web-ui/Cargo.toml` depends on this
//! crate with `default-features = false` to keep `jsonschema` (the only
//! WASM-unsafe dependency, behind the `validation` feature) out of the
//! browser bundle. Nothing here may reach for a gated dependency, the
//! filesystem, a clock, or the network.
//!
//! **Money is never a float** (CLAUDE.md principle #4): every price and size
//! below is a decimal string, passed through verbatim from the bus payload.
//! Parse to `rust_decimal::Decimal` at the point of arithmetic, never here.
//!
//! **Two vocabularies.** The gateway spells enums in lowercase dotted-event
//! style (`"buy"`, `"partially_filled"`); core-api's `GET /orders` spells them
//! with the proto `as_str_name()` constants (`"BUY"`, `"PARTIALLY_FILLED"`,
//! and `"STATUS_UNSPECIFIED"` for the zero value). A UI merging both sources
//! must collapse them, so [`canonical_side`] and [`canonical_status`] live
//! here rather than in a render function.
//!
//! **`QuoteUpdate` is deliberately not shared.** web-ui's copy marks every
//! money field `#[serde(default)]` and the gateway's does not; unifying them
//! would change the shipped quote path's parse behavior for no Branch 2
//! benefit. If that ever becomes worth doing, it is its own change.

use serde::{Deserialize, Serialize};

use crate::proto::orders::{Side as ProtoSide, Status as ProtoStatus};

/// The canonical wire spelling of a buy.
pub const SIDE_BUY: &str = "buy";
/// The canonical wire spelling of a sell.
pub const SIDE_SELL: &str = "sell";

/// One order's latest state, as broadcast on the client websocket
/// (`order.update`) and carried in the `snapshot` frame's `orders` array.
///
/// `order_id` is *our* id — the `client_order_id` the broker echoes back (see
/// `services/core-api/src/oms/state.rs::order_id_of`), not the broker's own
/// id. `side` and `status` are the wire spellings produced by [`side_wire`]
/// and [`status_wire`].
///
/// Identity fields (`order_id`, `instrument_id`, `ts_ns`) are required: a
/// frame missing one cannot be keyed or ordered, so it is a parse failure
/// rather than a blank row. Every money field defaults to the empty string so
/// one absent value degrades a cell, never the whole row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrderUpdate {
    pub order_id: String,
    pub instrument_id: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub qty: String,
    #[serde(default)]
    pub filled_qty: String,
    #[serde(default)]
    pub avg_fill_px: String,
    pub ts_ns: i64,
}

/// One instrument's net position as the **gateway** computes it: a Redis
/// running net accumulated from the order events this gateway process has
/// personally observed.
///
/// This is one of three disagreeing numbers (spec finding I3) and it is *not*
/// the one a Close acts on. `POST /positions/{id}/close` reads the Postgres
/// ledger (`core-api/src/submit/db.rs::net_position`); broker truth comes from
/// `GET /positions`. Any UI that renders this beside a Close affordance must
/// say which number is which — see `services/web-ui/src/trading/positions.rs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PositionUpdate {
    pub instrument_id: String,
    #[serde(default)]
    pub net_qty: String,
}

/// A side this build understands. Deliberately has no `Unknown` variant and
/// no `Default`: position arithmetic takes this type, so a caller cannot
/// obtain one for a value it does not understand and therefore cannot score
/// an unrecognized side as zero (spec finding I7). The fallible parse is
/// [`OrderSide::from_wire`], and its `None` must be handled explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderSide {
    Buy,
    Sell,
}

impl OrderSide {
    /// Parse a wire side from either vocabulary. `None` for anything else —
    /// including `""`, `"unspecified"`, and the numeric fallback string an
    /// unknown proto enum produces via [`side_wire`].
    pub fn from_wire(raw: &str) -> Option<OrderSide> {
        match canonical_side(raw).as_str() {
            SIDE_BUY => Some(OrderSide::Buy),
            SIDE_SELL => Some(OrderSide::Sell),
            _ => None,
        }
    }

    /// The canonical wire spelling.
    pub fn as_wire(self) -> &'static str {
        match self {
            OrderSide::Buy => SIDE_BUY,
            OrderSide::Sell => SIDE_SELL,
        }
    }
}

/// Lowercase and strip the proto enum's type prefix, collapsing core-api's
/// `as_str_name()` spelling onto the gateway's. An unrecognized value is
/// returned lowercased but otherwise verbatim — **never** blanked, so an
/// operator sees `99` rather than an empty cell.
pub fn canonical_side(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower.strip_prefix("side_").unwrap_or(&lower).to_string()
}

/// Lowercase and strip the proto enum's type prefix. See [`canonical_side`].
///
/// Only `Status::Unspecified`'s `as_str_name()` actually carries the
/// `STATUS_` prefix (the rest are bare, e.g. `Filled` -> `"FILLED"`), which
/// mirrors `core-api/src/submit/orders.rs::parse_status_filter`.
pub fn canonical_status(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower.strip_prefix("status_").unwrap_or(&lower).to_string()
}

/// The wire spelling for a proto `Side` int.
///
/// An int outside the known range falls back to the **number**, never the
/// empty string (spec finding I7): the value survives to the operator's
/// screen unprettified instead of vanishing into something indistinguishable
/// from an absent field. This matches core-api's existing behavior
/// (`submit/orders.rs::side_name`, and its
/// `unknown_enum_int_falls_back_to_number_not_dropped` test).
///
/// Driven off the proto enum rather than a hand-written match so a value
/// added to `contracts/proto/orders.proto` gets a name here for free.
pub fn side_wire(v: i32) -> String {
    ProtoSide::try_from(v)
        .map(|s| canonical_side(s.as_str_name()))
        .unwrap_or_else(|_| v.to_string())
}

/// The wire spelling for a proto `Status` int. Same number-fallback rule as
/// [`side_wire`].
pub fn status_wire(v: i32) -> String {
    ProtoStatus::try_from(v)
        .map(|s| canonical_status(s.as_str_name()))
        .unwrap_or_else(|_| v.to_string())
}
```

Add to `crates/contracts/src/lib.rs`, after `pub mod spec;`:

```rust
pub mod ws;
```

and extend the crate doc's module list — replace:

```rust
//! - `registry`: the instrument registry loader, including slashless
//!   order-stream symbol normalization (docs/legacy/LESSONS.md).
```

with:

```rust
//! - `registry`: the instrument registry loader, including slashless
//!   order-stream symbol normalization (docs/legacy/LESSONS.md).
//! - `ws`: hand-written client-websocket wire types for the order path
//!   (order/position updates), shared by the gateway and web-ui. Unlike
//!   `proto` these are not generated — they are the *only* definition, so a
//!   change here is a change to the wire and follows the same additive-only
//!   rule (CLAUDE.md principle #3).
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p contracts ws`
Expected: PASS, 10 tests.

- [ ] **Step 5: Prove it compiles for WASM without the `validation` feature**

This is the constraint that makes decision 1 safe. `jsonschema` does not compile to `wasm32-unknown-unknown`, so web-ui disables default features; the new module must not have re-introduced anything gated.

Run: `rustup target add wasm32-unknown-unknown`
Expected: exit 0 (already installed is fine — it prints `component 'rust-std' for target ... is up to date`).

Run: `cargo build -p contracts --no-default-features --target wasm32-unknown-unknown`
Expected: exit 0.

- [ ] **Step 6: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add crates/contracts/src/ws.rs \
        crates/contracts/src/lib.rs
git commit -m "feat(contracts): shared client-websocket order/position wire types

The gateway and web-ui each hand-maintained a shape for the same two
entities, and web-ui's was a serde_json::Value placeholder that discarded
every frame. CLAUDE.md principle #3 puts the wire truth under contracts/,
so OrderUpdate/PositionUpdate now have one definition.

Also lands the I7 enum fallback: side_wire/status_wire fall back to the
number for an unknown int, never the empty string, matching core-api. And
OrderSide has no Unknown variant, so position arithmetic cannot obtain a
side it does not understand and cannot silently score it as zero.

WASM-safe with --no-default-features: web-ui depends on this crate that
way to keep jsonschema out of the browser bundle."
```

---

### Task 2: Gateway adopts `contracts::ws` and fixes the silent-zero position (finding I7)

Two coupled defects, which is why they are one task.

`gateway/src/events.rs:72-91` returns `""` for any side or status outside the known range, so an unknown enum reaches the client as something indistinguishable from an absent field. `gateway/src/positions.rs:11-18` then string-matches that side against `"buy"`/`"sell"` and maps everything else to `Decimal::ZERO` — so the fill silently never moves the net position.

**Fixing the fallback alone does not fix the second half.** With the numeric fallback in place, `signed_filled` would see `"99"` and still hit the `_ => Decimal::ZERO` arm. The two must change together: `signed_filled` and `apply_delta` now take a typed `contracts::ws::OrderSide`, which has no unknown variant, and the fallible wire→side parse moves to one explicit boundary — the new `positions::position_after`, which returns `Option<Decimal>` and whose `None` the ingest loop logs and meters instead of writing a wrong number.

`gateway::events::{OrderUpdate, PositionUpdate}` become re-exports, so `services/gateway/tests/lvc_it.rs` and `services/gateway/src/lvc.rs` keep compiling against the same paths.

**Files:**
- Modify: `services/gateway/src/events.rs:1-128` (re-export the shared types; delete `side_str`/`status_str`)
- Modify: `services/gateway/src/events.rs:186-194` (replace the `side_and_status_maps` test)
- Modify: `services/gateway/src/positions.rs` (whole file)
- Modify: `services/gateway/src/ingest.rs:63-107` (`run_orders`)
- Test: `services/gateway/src/positions.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `contracts::ws::{OrderSide, OrderUpdate, PositionUpdate, side_wire, status_wire}` (Task 1).
- Produces:
  - `gateway::events::{OrderUpdate, PositionUpdate}` — re-exports of the contracts types, same paths as before.
  - `gateway::positions::signed_filled(OrderSide, &str) -> Decimal`
  - `gateway::positions::apply_delta(Decimal, Option<(OrderSide, &str)>, OrderSide, &str) -> Decimal`
  - `gateway::positions::position_after(Decimal, Option<(&str, &str)>, &str, &str) -> Option<Decimal>` — the wire-string boundary the ingest loop calls.
  - `gateway::events::side_str` / `status_str` are **removed**; call `contracts::ws::side_wire` / `status_wire` instead.

- [ ] **Step 1: Write the failing position tests**

Replace the entire `mod tests` block in `services/gateway/src/positions.rs` (currently lines 34-68) with:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn signed_by_side() {
        assert_eq!(signed_filled(OrderSide::Buy, "3"), dec!(3));
        assert_eq!(signed_filled(OrderSide::Sell, "3"), dec!(-3));
        // An unparseable qty still degrades to zero rather than panicking —
        // unlike an unknown SIDE, a missing number genuinely means "no fill".
        assert_eq!(signed_filled(OrderSide::Buy, ""), dec!(0));
        assert_eq!(signed_filled(OrderSide::Buy, "not-a-number"), dec!(0));
    }

    #[test]
    fn apply_delta_first_fill_and_increment() {
        // First time we see this order: no prior contribution.
        let p = apply_delta(dec!(0), None, OrderSide::Buy, "10");
        assert_eq!(p, dec!(10));
        // Same order goes 10 -> 15 filled: net moves by +5, not +15.
        let p = apply_delta(p, Some((OrderSide::Buy, "10")), OrderSide::Buy, "15");
        assert_eq!(p, dec!(15));
    }

    #[test]
    fn apply_delta_is_idempotent_on_replay() {
        let p = apply_delta(dec!(10), Some((OrderSide::Buy, "10")), OrderSide::Buy, "10");
        assert_eq!(p, dec!(10));
    }

    #[test]
    fn sell_reduces() {
        let p = apply_delta(dec!(10), None, OrderSide::Sell, "4");
        assert_eq!(p, dec!(6));
    }

    #[test]
    fn position_after_nets_a_known_side() {
        assert_eq!(position_after(dec!(0), None, "buy", "10"), Some(dec!(10)));
        assert_eq!(
            position_after(dec!(10), Some(("buy", "10")), "buy", "15"),
            Some(dec!(15))
        );
        assert_eq!(position_after(dec!(10), None, "sell", "4"), Some(dec!(6)));
    }

    #[test]
    fn an_unknown_side_yields_no_update_rather_than_a_silent_zero() {
        // Finding I7, the half the spec's single-change description misses.
        // Before: unknown proto side -> "" -> the `_` arm -> Decimal::ZERO,
        // so a real fill silently never moved the net position and the
        // operator's position number was quietly wrong. Fixing only the
        // enum->string fallback would have produced "99" here, which still
        // is not "buy"/"sell" and still would have hit that arm.
        //
        // `None` is not "zero": the caller must decide what to do, and
        // `ingest::run_orders` logs + meters + leaves the stored net alone.
        assert_eq!(position_after(dec!(10), None, "99", "5"), None);
        assert_eq!(position_after(dec!(10), None, "", "5"), None);
        assert_eq!(position_after(dec!(10), None, "unspecified", "5"), None);

        // Proof the old behavior is really gone: a known side of the same
        // shape does move the net, so `None` above is a refusal, not a no-op
        // that happens to look the same.
        assert_eq!(position_after(dec!(10), None, "buy", "5"), Some(dec!(15)));
    }

    #[test]
    fn an_unknown_prior_side_is_equally_refused() {
        // We cannot remove a contribution we were never able to sign, so
        // guessing here would corrupt the net in the opposite direction.
        assert_eq!(position_after(dec!(10), Some(("99", "5")), "buy", "7"), None);
        assert_eq!(position_after(dec!(10), Some(("", "5")), "buy", "7"), None);
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p gateway positions`
Expected: FAIL — `cannot find value 'OrderSide' in this scope` and `cannot find function 'position_after' in this scope`.

- [ ] **Step 3: Rewrite `positions.rs`**

Replace everything **above** the `#[cfg(test)]` line in `services/gateway/src/positions.rs` (currently lines 1-32) with:

```rust
//! Pure position netting. Net qty per instrument = Σ signed latest cumulative
//! `filled_qty` (buy +, sell −). The consumer maintains the running net by
//! applying the delta between an order's prior and current cumulative fill.
//!
//! The arithmetic takes a typed [`OrderSide`], which has no unknown variant.
//! That is the point: this module used to string-match `"buy"`/`"sell"` and
//! map everything else to `Decimal::ZERO`, so an order whose side the gateway
//! did not recognize contributed nothing to the net position and did so
//! silently (spec finding I7). Making the wire parse fallible and explicit —
//! [`position_after`] returns `Option` — moves that decision to a caller that
//! can log and meter it instead of writing a wrong number.

use std::str::FromStr;

use contracts::ws::OrderSide;
use rust_decimal::Decimal;

/// Signed contribution of one order's cumulative filled qty.
///
/// An unparseable qty contributes zero (degrade, never panic) — that is a
/// genuinely-absent number. An unknown *side* cannot reach this function at
/// all; see the module doc.
pub fn signed_filled(side: OrderSide, filled_qty: &str) -> Decimal {
    let q = Decimal::from_str(filled_qty).unwrap_or(Decimal::ZERO);
    match side {
        OrderSide::Buy => q,
        OrderSide::Sell => -q,
    }
}

/// New net position after an order event: remove the order's prior signed
/// contribution (if we'd seen it before) and add its new one.
pub fn apply_delta(
    old_position: Decimal,
    prior: Option<(OrderSide, &str)>,
    new_side: OrderSide,
    new_filled_qty: &str,
) -> Decimal {
    let removed = prior
        .map(|(s, q)| signed_filled(s, q))
        .unwrap_or(Decimal::ZERO);
    old_position - removed + signed_filled(new_side, new_filled_qty)
}

/// The wire-string boundary: net position after an order event whose sides
/// arrive as the wire spellings stored in the LVC.
///
/// `None` means at least one side is not a value this build understands, so
/// **no position update can be computed**. That is not the same as zero: the
/// caller must leave the stored net alone and surface the fact, because
/// silently treating an unrecognized side as a zero contribution is exactly
/// the bug this replaces (spec finding I7). An unknown *prior* side is
/// refused for the same reason — a contribution we could not sign is one we
/// cannot remove.
pub fn position_after(
    old_position: Decimal,
    prior: Option<(&str, &str)>,
    new_side_wire: &str,
    new_filled_qty: &str,
) -> Option<Decimal> {
    let new_side = OrderSide::from_wire(new_side_wire)?;
    let prior_typed = match prior {
        None => None,
        Some((s, q)) => Some((OrderSide::from_wire(s)?, q)),
    };
    Some(apply_delta(
        old_position,
        prior_typed,
        new_side,
        new_filled_qty,
    ))
}
```

- [ ] **Step 4: Run the position tests to verify they pass**

Run: `cargo test -p gateway positions`
Expected: PASS, 7 tests.

- [ ] **Step 5: Point `events.rs` at the shared types**

In `services/gateway/src/events.rs`, replace lines 1-8 (the module doc and imports) with:

```rust
//! Wire types for the client websocket. Money fields are decimal strings,
//! passed through verbatim from the bus payloads (never parsed to float). The
//! internally-tagged `type` uses the dotted event names the client keys on.
//!
//! `OrderUpdate` and `PositionUpdate` are **re-exported from
//! `contracts::ws`**, not defined here: web-ui deserializes the same two
//! shapes, and CLAUDE.md principle #3 puts one definition under `contracts/`
//! rather than two that drift. `QuoteUpdate` and `ServerMsg` stay local —
//! `ServerMsg`'s variant set is server-side (it doubles as the in-process
//! broadcast payload), and web-ui's `QuoteUpdate` has a deliberately
//! different `#[serde(default)]` posture.

use serde::{Deserialize, Serialize};

use contracts::proto::market::{CryptoMid, Quote};
use contracts::proto::orders::OrderEvent;
pub use contracts::ws::{OrderUpdate, PositionUpdate};
use contracts::ws::{side_wire, status_wire};
```

Delete the local `OrderUpdate` struct (lines 21-31) and the local `PositionUpdate` struct (lines 33-37) entirely.

Delete `side_str` (lines 72-78) and `status_str` (lines 80-91) entirely.

Replace the two conversion lines in `order_from_proto` (lines 121-122):

```rust
        side: side_str(e.side).to_string(),
        status: status_str(e.status).to_string(),
```

with:

```rust
        side: side_wire(e.side),
        status: status_wire(e.status),
```

- [ ] **Step 6: Replace the enum-mapping test with one that pins the fallback**

In `services/gateway/src/events.rs`, replace the `side_and_status_maps` test (lines 186-194) with:

```rust
    #[test]
    fn an_order_event_maps_its_enums_through_the_shared_wire_spelling() {
        use contracts::proto::orders::OrderEvent;
        let ev = |side: i32, status: i32| OrderEvent {
            order_id: "o1".into(),
            broker_order_id: String::new(),
            account_id: String::new(),
            instrument_id: "AAPL.US".into(),
            side,
            status,
            origin: 1,
            strategy_id: String::new(),
            qty: "10".into(),
            filled_qty: "10".into(),
            limit_px: String::new(),
            avg_fill_px: "100.26".into(),
            reason: String::new(),
            ts_ns: 7,
        };

        let known = order_from_proto(&ev(1, 4));
        assert_eq!(known.side, "buy");
        assert_eq!(known.status, "filled");

        // Finding I7: an out-of-range enum used to become "", which the
        // client could not tell from an absent field, and which then made the
        // order contribute nothing to the net position. It now carries the
        // number through.
        let unknown = order_from_proto(&ev(99, 99));
        assert_eq!(unknown.side, "99");
        assert_eq!(unknown.status, "99");
        assert!(!unknown.side.is_empty());
        assert!(!unknown.status.is_empty());
    }
```

- [ ] **Step 7: Run the events tests to verify they pass**

Run: `cargo test -p gateway events`
Expected: PASS, 5 tests.

- [ ] **Step 8: Make the ingest loop handle an unrecognized side explicitly**

In `services/gateway/src/ingest.rs`, replace the body of the `Ok(e)` arm of `run_orders` (lines 67-100) with:

```rust
            Ok(e) => {
                let u = events::order_from_proto(&e);
                // Position delta: prior order (if any) vs the new cumulative fill.
                let prior = lvc::get_order(&mut conn, &u.order_id).await;
                let old_pos = lvc::get_position(&mut conn, &u.instrument_id)
                    .await
                    .and_then(|s| Decimal::from_str(&s).ok())
                    .unwrap_or(Decimal::ZERO);
                // `None` = a side this build does not understand, on this
                // event or on the stored prior one. Leave the net alone and
                // say so — writing a guess (the pre-I7 behavior wrote a
                // silent zero contribution) is how an operator ends up
                // trusting a position number that never moved.
                let next_pos = positions::position_after(
                    old_pos,
                    prior
                        .as_ref()
                        .map(|p| (p.side.as_str(), p.filled_qty.as_str())),
                    &u.side,
                    &u.filled_qty,
                );

                if let Err(e) = lvc::set_order(&mut conn, &u).await {
                    tracing::warn!(error = %e, "lvc set_order");
                    metrics::counter!("gateway_lvc_errors_total").increment(1);
                }
                let _ = lvc::add_order_id(&mut conn, &u.order_id).await;
                let inst = u.instrument_id.clone();
                let order_id = u.order_id.clone();
                let side = u.side.clone();
                let _ = tx.send(ServerMsg::Order(u));

                match next_pos {
                    Some(new_pos) if new_pos != old_pos => {
                        let net = new_pos.to_string();
                        let _ = lvc::set_position(&mut conn, &inst, &net).await;
                        let _ = tx.send(ServerMsg::Position(PositionUpdate {
                            instrument_id: inst,
                            net_qty: net,
                        }));
                    }
                    // Recognized side, no net change (a replayed event, or a
                    // status transition with no new fill). Nothing to do.
                    Some(_) => {}
                    None => {
                        tracing::warn!(
                            order_id = %order_id,
                            instrument_id = %inst,
                            side = %side,
                            "unrecognized order side; net position left unchanged"
                        );
                        metrics::counter!("gateway_unknown_side_total").increment(1);
                    }
                }
            }
```

Note the order still broadcasts and still lands in the LVC either way — an order the gateway cannot net is still an order the operator must see.

- [ ] **Step 9: Run the whole gateway suite**

Run: `cargo test -p gateway`
Expected: PASS. The Redis-gated integration tests in `tests/lvc_it.rs` and `tests/ws_it.rs` are `#[ignore]` and will not run here; that is expected.

- [ ] **Step 10: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/gateway/src/events.rs \
        services/gateway/src/positions.rs \
        services/gateway/src/ingest.rs
git commit -m "fix(gateway): unknown order side no longer silently zeroes a position

Two coupled halves of finding I7. events.rs returned \"\" for any enum
outside the known range, so the client could not tell it from an absent
field; it now uses contracts::ws::{side_wire,status_wire}, which fall back
to the number like core-api already does.

That alone would not have fixed the real damage: positions.rs
string-matched the side against buy/sell and mapped everything else to
Decimal::ZERO, so a numeric fallback string would still have made the
fill contribute nothing. The netting functions now take a typed OrderSide
with no unknown variant, and the wire parse moves to position_after,
whose None makes run_orders log, meter gateway_unknown_side_total, and
leave the stored net alone instead of writing a wrong number.

OrderUpdate/PositionUpdate are now re-exports of the contracts types."
```

---

### Task 3: Gateway delivers account state unfiltered, and stops racing its own snapshot (findings I1, I2)

Three delivery defects, all in the same two files, all fixed together because a test for one would be misleading while the others stand.

**I1a — deltas are gated on the quote subscription set.** `ws.rs:86-96` gates `Order` and `Position` broadcasts on `subs.contains(&inst)` — the same set the client sends for *quotes*. A resting order on an instrument the socket never subscribed a quote for appears once in the snapshot (`snapshot::build` returns all orders) and then never updates. The operator believes an order is live that already filled. Orders and positions are account-level broker facts on a single-operator platform (CLAUDE.md principle #9); there is no correct reason to filter them by a quote subscription.

**I1b — snapshot positions are filtered.** `snapshot.rs:37-53` returns a position only for instruments in the union of the subscribe list and the instruments carrying an order. A held position with no open order and no quote subscription is silently omitted — the module doc already names this as a known defect slated for Branch 2. Fixing it needs an index: positions are stored at `lvc:position:<inst>` with no set to enumerate them, unlike orders' `lvc:orders`. This adds the mirror-image `lvc:positions` set, maintained by `set_position`.

**I2 (server half) — the snapshot races the deltas.** `ws.rs:115-129` releases the `subs` lock, does an async Redis round-trip to build the snapshot, and only then takes the `sender` lock. The send task can interleave: a newer `order.update` reaches the client *before* a snapshot built from older Redis state arrives and overwrites it. Holding both locks across clear-subs → build → send serializes the sequence.

**Lock ordering is load-bearing.** The send task's tick arm takes `subs` then `sender` (`ws.rs:71-72`). The subscribe arm must take them in the *same* order or the two deadlock. Take `subs` first, then `sender`. The comment in the code says so; do not reorder them.

**Files:**
- Modify: `services/gateway/src/lvc.rs:79-84` (add the positions index)
- Modify: `services/gateway/src/snapshot.rs:1-60` (module doc + unfiltered positions)
- Modify: `services/gateway/src/ws.rs:86-96` (ungate the delta arm)
- Modify: `services/gateway/src/ws.rs:115-130` (hold both locks across the subscribe sequence)
- Test: `services/gateway/tests/ws_it.rs` (add one Redis-gated end-to-end test)

**Interfaces:**
- Consumes: `gateway::events::{OrderUpdate, PositionUpdate}` (Task 2), `gateway::lvc::Conn`.
- Produces: `gateway::lvc::POSITIONS_SET: &str`, `gateway::lvc::all_position_instruments(&mut Conn) -> Vec<String>`. `lvc::set_position` gains the index write (same signature). `snapshot::build` keeps its signature; only its position selection widens.

- [ ] **Step 1: Add the positions index to the LVC**

In `services/gateway/src/lvc.rs`, replace lines 1-3 (the module doc):

```rust
//! Redis last-value cache. Values are JSON; only the latest per key is kept.
//! Keys: lvc:quote:<inst>, lvc:cryptomid:<inst>, lvc:order:<id>, the set
//! lvc:orders, lvc:position:<inst>. Money stays a decimal string inside JSON.
```

with:

```rust
//! Redis last-value cache. Values are JSON; only the latest per key is kept.
//! Keys: lvc:quote:<inst>, lvc:cryptomid:<inst>, lvc:order:<id>, the set
//! lvc:orders, lvc:position:<inst>, the set lvc:positions. Money stays a
//! decimal string inside JSON.
//!
//! `lvc:positions` is the index that lets `snapshot::build` enumerate every
//! instrument this cache holds a position for. Without it a held position on
//! an instrument with no open order and no quote subscription was silently
//! omitted from the snapshot (spec finding I1) — the same role `lvc:orders`
//! already plays for orders.
```

Then replace `set_position` and add the enumerator (lines 79-84):

```rust
pub async fn set_position(conn: &mut Conn, inst: &str, net_qty: &str) -> redis::RedisResult<()> {
    conn.set::<_, _, ()>(position_key(inst), net_qty).await
}
pub async fn get_position(conn: &mut Conn, inst: &str) -> Option<String> {
    conn.get(position_key(inst)).await.ok().flatten()
}
```

with:

```rust
/// Write the running net for an instrument and index the instrument in
/// [`POSITIONS_SET`] so `snapshot::build` can enumerate it. Both writes are
/// best-effort in the same sense as every other LVC write: the cache is
/// regenerable, and a missed `sadd` costs that instrument its unsolicited
/// snapshot row only until its next position update.
pub async fn set_position(conn: &mut Conn, inst: &str, net_qty: &str) -> redis::RedisResult<()> {
    conn.set::<_, _, ()>(position_key(inst), net_qty).await?;
    conn.sadd::<_, _, ()>(POSITIONS_SET, inst).await
}
pub async fn get_position(conn: &mut Conn, inst: &str) -> Option<String> {
    conn.get(position_key(inst)).await.ok().flatten()
}

/// Every instrument this cache holds a position for. Empty (never an error)
/// if the set is missing — a gateway whose Redis was flushed simply has no
/// positions it knows about yet.
pub async fn all_position_instruments(conn: &mut Conn) -> Vec<String> {
    conn.smembers(POSITIONS_SET).await.unwrap_or_default()
}
```

Add the constant beside `ORDERS_SET` at line 12:

```rust
pub const ORDERS_SET: &str = "lvc:orders";
pub const POSITIONS_SET: &str = "lvc:positions";
```

- [ ] **Step 2: Send every position in the snapshot**

In `services/gateway/src/snapshot.rs`, replace the module doc (lines 1-18) with:

```rust
//! Assemble the `snapshot` message from the LVC for a subscription: the latest
//! quote (or crypto mid) for each subscribed instrument, plus all orders and
//! all positions.
//!
//! Orders and positions are both sent in full, unfiltered by who is asking,
//! because the platform is single-operator by design: they are account-level
//! broker facts on one broker account, not per-user rows (CLAUDE.md principle
//! #9). That is an invariant to uphold, not an oversight to fix — adding a
//! second operator means adding a sub-ledger reconciled against broker truth,
//! and this function would be one of the places that has to change.
//!
//! Positions used to be filtered to the union of the caller's subscribed
//! instruments and the instruments carrying an order, so a held position with
//! no open order and no quote subscription vanished from the snapshot. That
//! was spec finding I1 and it is fixed here: `lvc::all_position_instruments`
//! (the `lvc:positions` index) enumerates every position the cache holds, and
//! the subscribed instruments and order instruments are unioned on top so the
//! result is a strict superset of the old behavior even against a Redis that
//! predates the index.
//!
//! The position list is sorted by instrument id. `SMEMBERS` returns an
//! arbitrary order, and a snapshot whose row order changes between runs is
//! not something a golden fixture can pin.
```

Replace the position-building block (lines 37-53) with:

```rust
    // Every instrument the cache holds a position for, unioned with the
    // caller's subscribed instruments and every instrument carrying an order.
    // The union keeps this a superset of the pre-index behavior: a Redis that
    // has positions written but no `lvc:positions` members yet still yields
    // exactly what it used to.
    let indexed = lvc::all_position_instruments(conn).await;
    let mut positions = Vec::new();
    let mut seen = HashSet::new();
    for inst in indexed
        .iter()
        .chain(instruments.iter())
        .chain(orders.iter().map(|o| &o.instrument_id))
    {
        if seen.insert(inst.clone()) {
            if let Some(net) = lvc::get_position(conn, inst).await {
                positions.push(PositionUpdate {
                    instrument_id: inst.clone(),
                    net_qty: net,
                });
            }
        }
    }
    positions.sort_by(|a, b| a.instrument_id.cmp(&b.instrument_id));
```

- [ ] **Step 3: Stop gating order and position deltas on the quote subscription**

In `services/gateway/src/ws.rs`, replace the broadcast arm (lines 86-96):

```rust
                            Ok(m @ (ServerMsg::Order(_) | ServerMsg::Position(_))) => {
                                let inst = match &m {
                                    ServerMsg::Order(o) => o.instrument_id.clone(),
                                    ServerMsg::Position(p) => p.instrument_id.clone(),
                                    _ => unreachable!(),
                                };
                                if subs.lock().await.contains(&inst) {
                                    let mut s = sender.lock().await;
                                    if send(&mut s, m).await.is_err() { return; }
                                }
                            }
```

with:

```rust
                            // Account state is NEVER filtered by the quote
                            // subscription set (spec finding I1). Orders and
                            // positions are account-level facts on one broker
                            // account (CLAUDE.md principle #9), and
                            // `snapshot::build` already sends all of them —
                            // gating the deltas on `subs` meant a resting
                            // order on an unsubscribed instrument showed as
                            // `accepted` in the snapshot and then never
                            // updated, so the operator believed an order was
                            // live that had already filled.
                            //
                            // This arm takes only `sender`. Anything that
                            // needs both locks must take `subs` first — see
                            // the tick arm above and the subscribe arm below.
                            Ok(m @ (ServerMsg::Order(_) | ServerMsg::Position(_))) => {
                                let mut s = sender.lock().await;
                                if send(&mut s, m).await.is_err() { return; }
                            }
```

- [ ] **Step 4: Serialize the subscribe sequence against the send task**

In `services/gateway/src/ws.rs`, replace the `Subscribe` arm (lines 115-130):

```rust
            Ok(ClientMsg::Subscribe { mut instruments }) => {
                instruments.truncate(st.max_instruments);
                {
                    let mut set = subs.lock().await;
                    set.clear();
                    set.extend(instruments.iter().cloned());
                }
                let snap = {
                    let mut conn = st.conn.clone();
                    snapshot::build(&mut conn, &instruments).await
                };
                let mut s = sender.lock().await;
                if send(&mut s, snap).await.is_err() {
                    break;
                }
            }
```

with:

```rust
            Ok(ClientMsg::Subscribe { mut instruments }) => {
                instruments.truncate(st.max_instruments);
                // LOCK ORDER: `subs` then `sender`, ALWAYS — the send task's
                // tick arm takes them in that order, and inverting them here
                // deadlocks the connection.
                //
                // Both are held across clear-subs -> build -> send so the
                // whole sequence is serialized against the send task (spec
                // finding I2). Previously the snapshot was built — an async
                // Redis round-trip — with neither lock held, so a newer
                // order.update could be delivered first and then be
                // overwritten client-side by a snapshot assembled from older
                // Redis state.
                //
                // Cost: quote conflation and account-state delivery stall for
                // the duration of `snapshot::build`, which is N sequential
                // Redis GETs over the unbounded `lvc:orders` set. That set is
                // a known scaling problem (spec Risks) and is not fixed here;
                // it is bounded work on a single-operator book.
                let mut set = subs.lock().await;
                let mut s = sender.lock().await;
                set.clear();
                set.extend(instruments.iter().cloned());
                let snap = {
                    let mut conn = st.conn.clone();
                    snapshot::build(&mut conn, &instruments).await
                };
                if send(&mut s, snap).await.is_err() {
                    break;
                }
            }
```

- [ ] **Step 5: Write the failing end-to-end test**

Add to `services/gateway/tests/ws_it.rs`, after `subscribe_snapshot_then_quote_update`:

```rust
/// Spec finding I1: account state is not filtered by the quote subscription.
/// The client subscribes to AAPL.US only, and must still receive (a) a
/// snapshot position for SPY.US, which it never subscribed to and which has
/// no order, and (b) a live order.update for BTC-USD.X.
#[tokio::test]
#[ignore]
async fn account_state_reaches_an_instrument_the_client_never_subscribed_to() {
    let _serial = REDIS_SERIAL.lock().await;
    let mut conn = redis_conn().await;
    gateway::lvc::set_quote(&mut conn, &q("AAPL.US", "100"))
        .await
        .unwrap();
    // A held position on an instrument with no quote subscription and no
    // order — exactly the row the old filter dropped.
    gateway::lvc::set_position(&mut conn, "SPY.US", "7")
        .await
        .unwrap();

    let (tx, _rx) = broadcast::channel(64);
    let core = spawn_mock_core_api().await;
    let ws_url = spawn_gateway(tx.clone(), conn, core).await;

    let mut req = ws_url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Cookie", "session=valid-abc".parse().unwrap());
    let (mut sock, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    sock.send(TMsg::Text(
        r#"{"type":"subscribe","instruments":["AAPL.US"]}"#.into(),
    ))
    .await
    .unwrap();

    let snap = next_json(&mut sock).await;
    assert_eq!(snap["type"], "snapshot");
    let positions = snap["positions"].as_array().expect("positions array");
    assert!(
        positions
            .iter()
            .any(|p| p["instrument_id"] == "SPY.US" && p["net_qty"] == "7"),
        "unsubscribed position missing from snapshot: {positions:?}"
    );

    // A live order on a third instrument, also never subscribed.
    tokio::time::sleep(Duration::from_millis(10)).await;
    tx.send(ServerMsg::Order(gateway::events::OrderUpdate {
        order_id: "o-btc-1".into(),
        instrument_id: "BTC-USD.X".into(),
        side: "buy".into(),
        status: "filled".into(),
        qty: "0.001".into(),
        filled_qty: "0.001".into(),
        avg_fill_px: "65806.2".into(),
        ts_ns: 11,
    }))
    .unwrap();

    let upd = next_json(&mut sock).await;
    assert_eq!(upd["type"], "order.update");
    assert_eq!(upd["instrument_id"], "BTC-USD.X");
    assert_eq!(upd["status"], "filled");
}
```

- [ ] **Step 6: Run the end-to-end test against a throwaway Redis**

Start a throwaway Redis:

```bash
docker run -d --rm --name capy-gw-test-redis -p 6399:6379 redis:7
```

Run:

```bash
GATEWAY_TEST_REDIS=redis://localhost:6399 \
  cargo test -p gateway --test ws_it -- --ignored
```

Expected: PASS, 3 tests (`unauthenticated_upgrade_is_rejected`,
`subscribe_snapshot_then_quote_update`,
`account_state_reaches_an_instrument_the_client_never_subscribed_to`).

Leave the container running — Task 4 needs a Redis. If it cannot be started, say so in the report; do not report an un-run `#[ignore]` test as passing.

- [ ] **Step 7: Run the rest of the suite**

Run: `cargo test -p gateway`
Expected: PASS (the `#[ignore]` tests are skipped here, as before).

- [ ] **Step 8: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/gateway/src/lvc.rs \
        services/gateway/src/snapshot.rs \
        services/gateway/src/ws.rs \
        services/gateway/tests/ws_it.rs
git commit -m "fix(gateway): deliver account state unfiltered and stop racing the snapshot

Finding I1: order and position deltas were gated on the *quote*
subscription set, while snapshot::build sent all orders — so a resting
order on an unsubscribed instrument showed as accepted once and never
updated. Snapshot positions were filtered the same way, dropping a held
position with no open order. Positions are now enumerated from a new
lvc:positions index and unioned with the old sources, so the result is a
strict superset; the delta arm no longer consults subs at all.

Finding I2: the snapshot was built outside both locks, so a newer
order.update could be overtaken by a snapshot assembled from older Redis
state. Subscribe now holds subs then sender across clear -> build -> send.
That lock order matches the send task's tick arm; inverting it deadlocks."
```

---

### Task 4: Capture the real gateway WS frames as a golden fixture

`docs/legacy/LESSONS.md`, first rule: **golden fixtures are captured real wire frames, never hand-written.** The old system's fabricated fixtures stayed green while real frames failed. No captured gateway WS frame exists in this repo — `tools/replay/tests/fixtures/` and `services/core-api/tests/fixtures/` are all upstream Alpaca captures, and `services/gateway/tests/ws_it.rs` hand-builds its test data with a local `q()` helper.

This task captures the frames the corrected gateway actually emits — which is why it runs *after* Tasks 2 and 3, not before — and freezes them beside a `PROVENANCE.md` written to the convention in `tools/replay/tests/fixtures/PROVENANCE.md`: real capture run, timestamp, symbols, frame count, explicit no-secrets note, and how to regenerate.

**Do not add a capture tee to the gateway.** `marketdata::capture`'s `CAPTURE_PATH` tee exists for vendor feeds; building the equivalent inside `gateway::ws` is a separate slice. This task adds an ordinary `#[ignore]`d integration test that connects as a *client* — the same thing a browser does — and writes what it receives.

**If a real order or position frame cannot be produced locally, capture what IS obtainable.** A snapshot with empty `orders`/`positions` arrays is still a real envelope, and the parse test in Task 5 is written to validate it either way. Record in `PROVENANCE.md` exactly what could not be captured and why. **Never hand-write a frame and label it golden** — that is the specific failure this rule exists to prevent.

**Files:**
- Create: `services/gateway/tests/capture_ws.rs`
- Create: `crates/contracts/tests/fixtures/gateway_ws_frames.ndjson` (captured output)
- Create: `crates/contracts/tests/fixtures/PROVENANCE.md`
- Create: `crates/contracts/tests/ws_golden.rs`

**Interfaces:**
- Consumes: `contracts::ws::{OrderUpdate, PositionUpdate}` (Task 1); a running gateway from Task 3.
- Produces: the fixture file at `crates/contracts/tests/fixtures/gateway_ws_frames.ndjson`, one raw frame's JSON text per line. Task 5 reads the same file via `include_str!`.

- [ ] **Step 1: Write the capture harness**

Create `services/gateway/tests/capture_ws.rs`:

```rust
//! One-time golden-fixture capture: connect to a **running** gateway as an
//! ordinary websocket client and write every text frame it sends, verbatim,
//! one per line.
//!
//! This is not a test of anything — it is the reproducible recipe recorded in
//! `crates/contracts/tests/fixtures/PROVENANCE.md`, kept in the repo so the
//! fixture can be regenerated the same way it was made (the same role
//! `GOLDEN_UPDATE=1` plays for the replay goldens). It is `#[ignore]`d and
//! env-gated so it never runs in CI.
//!
//! Deliberately a plain client, NOT a capture tee inside `gateway::ws`: a
//! general tee for the client websocket is its own slice, and this needs to
//! record exactly the bytes a browser would receive.
//!
//! Usage — with a gateway already serving `/ws` and a session cookie that its
//! core-api `/auth/me` accepts:
//!
//! ```sh
//! GATEWAY_CAPTURE_URL=ws://localhost:8080/ws \
//! GATEWAY_CAPTURE_COOKIE='session=<paste from browser devtools>' \
//! GATEWAY_CAPTURE_INSTRUMENTS='BTC-USD.X,AAPL.US' \
//! GATEWAY_CAPTURE_SECS=90 \
//! GATEWAY_CAPTURE_OUT=crates/contracts/tests/fixtures/gateway_ws_frames.ndjson \
//!   cargo test -p gateway --test capture_ws -- --ignored --nocapture
//! ```

use std::io::Write;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TMsg;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"))
}

#[tokio::test]
#[ignore]
async fn capture_gateway_ws_frames() {
    let url = env("GATEWAY_CAPTURE_URL");
    let cookie = env("GATEWAY_CAPTURE_COOKIE");
    let out_path = env("GATEWAY_CAPTURE_OUT");
    let instruments: Vec<String> = std::env::var("GATEWAY_CAPTURE_INSTRUMENTS")
        .unwrap_or_else(|_| "BTC-USD.X,AAPL.US".to_string())
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let secs: u64 = std::env::var("GATEWAY_CAPTURE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);

    let mut req = url.into_client_request().expect("valid ws url");
    req.headers_mut()
        .insert("Cookie", cookie.parse().expect("valid cookie header"));
    let (mut sock, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("gateway must be running and the cookie accepted by /auth/me");

    let subscribe =
        serde_json::json!({ "type": "subscribe", "instruments": instruments }).to_string();
    sock.send(TMsg::Text(subscribe.into()))
        .await
        .expect("subscribe");

    let mut out = std::fs::File::create(&out_path).expect("create fixture file");
    let mut frames = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, sock.next()).await {
            Ok(Some(Ok(TMsg::Text(t)))) => {
                // Verbatim, one frame per line. No re-serialization: the
                // point of a captured fixture is the bytes the server sent.
                writeln!(out, "{t}").expect("write frame");
                frames += 1;
                println!("[{frames}] {t}");
            }
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(e))) => panic!("socket error after {frames} frames: {e}"),
            Ok(None) => break,
            Err(_) => break,
        }
    }

    out.flush().expect("flush");
    println!("captured {frames} frames to {out_path}");
    assert!(frames > 0, "captured nothing — is the gateway subscribed to a live feed?");
}
```

- [ ] **Step 2: Stand up a local gateway with real order flow**

The goal is a genuinely real `order.update` and `position.update`, which means a real order event travelling `POST /orders` → OMS → `broker.order_updates.v1` → `oms.order_events.v1` → `gateway::ingest::run_orders` → the socket. That is the full local stack.

Bring it up per the repo's local deploy path (k3d + Tilt), and reach the gateway through the **Ingress-routed** port, not the Tilt pod port-forward — `services/web-ui/README.md` ("WebSocket routing") explains that `localhost:8081` tunnels straight to the web-ui pod and never reaches `/ws`:

```bash
just dev
```

Then log in through `http://localhost:8080/login` in a browser and copy the `session` cookie out of devtools (Application → Cookies). Confirm the socket is reachable before capturing.

If the full stack cannot be started, fall back in this order and record which rung you reached:
1. Full stack + a real paper order (best: yields snapshot + order.update + position.update).
2. Full stack, no new order, but with pre-existing `lvc:orders` / `lvc:positions` content (yields a populated snapshot).
3. Gateway + Redis + a stub `/auth/me` only (yields a real `snapshot` envelope with empty arrays, plus `pong`).

Rung 3 is still a real captured envelope and is acceptable. **Fabricating an `order.update` line is not.**

- [ ] **Step 3: Run the capture**

With the gateway reachable and the cookie in hand:

```bash
GATEWAY_CAPTURE_URL=ws://localhost:8080/ws \
GATEWAY_CAPTURE_COOKIE='session=<paste>' \
GATEWAY_CAPTURE_INSTRUMENTS='BTC-USD.X,AAPL.US' \
GATEWAY_CAPTURE_SECS=90 \
GATEWAY_CAPTURE_OUT=crates/contracts/tests/fixtures/gateway_ws_frames.ndjson \
  cargo test -p gateway --test capture_ws -- --ignored --nocapture
```

While it runs, if you reached rung 1, place one small throwaway paper order in another terminal purely to generate frames (a capture activity, not the product order path — the same thing `alpaca_trade_updates.ndjson` was captured by doing):

```bash
curl -s -X POST http://localhost:8080/orders \
  -H 'Content-Type: application/json' \
  -H 'Cookie: session=<paste>' \
  -H 'x-csrf-token: <paste from GET /auth/csrf>' \
  -d '{"instrument_id":"BTC-USD.X","side":"buy","order_type":"market","qty":"0.0001","time_in_force":"gtc"}'
```

Expected: the capture prints each frame as it arrives and finishes with `captured N frames to ...`.

- [ ] **Step 4: Inspect the capture for secrets before committing it**

Run: `cat crates/contracts/tests/fixtures/gateway_ws_frames.ndjson`

Read every line. Gateway frames carry instrument ids, order ids, quantities, and prices — no credentials by construction — but confirm it directly rather than assuming: no API key, no API secret, no Alpaca account number, no session cookie. If anything sensitive appears, do not commit the file; report it.

- [ ] **Step 5: Write the provenance record**

Create `crates/contracts/tests/fixtures/PROVENANCE.md`. Fill every bracketed value from the run you actually performed — a placeholder left in this file makes the fixture untrustworthy:

```markdown
# Golden fixture provenance

`gateway_ws_frames.ndjson` — **real captured wire frames**, never hand-written
(CLAUDE.md / docs/legacy/LESSONS.md rule).

- Source: this platform's own gateway client websocket (`GET /ws`,
  `services/gateway/src/ws.rs`), captured as an ordinary websocket client —
  exactly the bytes a browser receives. The gateway has no capture tee; a
  general one is a separate slice.
- Captured: [YYYY-MM-DD HH:MM TZ] by running
  `cargo test -p gateway --test capture_ws -- --ignored --nocapture` against a
  local [k3d/Tilt | native] stack, with the gateway commit at
  [git rev-parse --short HEAD] — i.e. **after** the SP3 Branch 2 gateway fixes
  (findings I1, I2, I7), so these frames pin the corrected wire, not the old
  one.
- Subscribe frame sent: `{"type":"subscribe","instruments":[...]}` with
  instruments [list].
- Frames: [N] total — [N] `snapshot`, [N] `quote.update`, [N] `order.update`,
  [N] `position.update`, [N] `pong`, [N] `error`.
- Order flow: [describe exactly what was done to generate order frames, e.g.
  "one throwaway BTC-USD.X market buy qty 0.0001 placed via POST /orders
  against the paper account purely to generate frames (a capture activity, not
  the product order path)" — or, if none, say so explicitly:]
  **Not captured: [order.update | position.update]. Reason: [why].** These
  arrays are therefore empty in the snapshot frame(s) below. The envelope is
  still real and the Task 5 parse test validates it as such, but a follow-up
  capture is required before any UI acts on those frames (SP3 Branch 4).
- No API key, API secret, Alpaca account number, or session cookie appears in
  any frame (read line by line before committing).
- Format: one raw websocket text frame per line, verbatim, not
  re-serialized — a captured fixture's value is the bytes the server sent.

Consumed by:
- `crates/contracts/tests/ws_golden.rs` — every frame must deserialize into
  the shared `contracts::ws` types.
- `services/web-ui/src/ws/protocol.rs` (`mod tests`) — every frame must
  deserialize into web-ui's `ServerMsg` and fold into `MarketState` without
  losing a row.

Regenerate with the command in the "Captured" bullet above. Regenerating is a
**new capture**, never an edit: do not hand-modify a line in this file.
```

- [ ] **Step 6: Write the failing contracts golden test**

Create `crates/contracts/tests/ws_golden.rs`:

```rust
//! The shared `contracts::ws` types must parse the frames the gateway really
//! sends — not the frames we imagine it sends.
//!
//! `crates/contracts/tests/fixtures/gateway_ws_frames.ndjson` is a real
//! capture from a running gateway (see `PROVENANCE.md` beside it). This test
//! is the reason the capture exists: the legacy system's hand-written
//! fixtures stayed green while real frames failed (docs/legacy/LESSONS.md).

use contracts::ws::{OrderUpdate, PositionUpdate};

const FRAMES: &str = include_str!("fixtures/gateway_ws_frames.ndjson");

fn frames() -> impl Iterator<Item = (usize, serde_json::Value)> {
    FRAMES
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            let v: serde_json::Value = serde_json::from_str(l)
                .unwrap_or_else(|e| panic!("line {}: not JSON: {e}: {l}", i + 1));
            (i + 1, v)
        })
}

#[test]
fn the_fixture_is_not_empty() {
    assert!(frames().count() > 0, "captured fixture has no frames");
}

#[test]
fn every_frame_carries_a_type_tag() {
    for (line, v) in frames() {
        assert!(
            v.get("type").and_then(|t| t.as_str()).is_some(),
            "line {line}: frame has no `type` tag: {v}"
        );
    }
}

#[test]
fn every_captured_order_deserializes_into_the_shared_type() {
    let mut seen = 0usize;
    for (line, v) in frames() {
        let candidates: Vec<serde_json::Value> = match v["type"].as_str() {
            Some("order.update") => vec![v.clone()],
            Some("snapshot") => v["orders"].as_array().cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        for c in candidates {
            let parsed: OrderUpdate = serde_json::from_value(c.clone())
                .unwrap_or_else(|e| panic!("line {line}: order does not fit OrderUpdate: {e}: {c}"));
            assert!(!parsed.order_id.is_empty(), "line {line}: empty order_id");
            assert!(
                !parsed.instrument_id.is_empty(),
                "line {line}: empty instrument_id"
            );
            seen += 1;
        }
    }
    // Zero is allowed: see PROVENANCE.md, which records explicitly when a
    // capture could not produce order frames. The assertions above still ran
    // over whatever the capture DID contain.
    println!("validated {seen} captured order rows");
}

#[test]
fn every_captured_position_deserializes_into_the_shared_type() {
    let mut seen = 0usize;
    for (line, v) in frames() {
        let candidates: Vec<serde_json::Value> = match v["type"].as_str() {
            Some("position.update") => vec![v.clone()],
            Some("snapshot") => v["positions"].as_array().cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        for c in candidates {
            let parsed: PositionUpdate = serde_json::from_value(c.clone()).unwrap_or_else(|e| {
                panic!("line {line}: position does not fit PositionUpdate: {e}: {c}")
            });
            assert!(
                !parsed.instrument_id.is_empty(),
                "line {line}: empty instrument_id"
            );
            seen += 1;
        }
    }
    println!("validated {seen} captured position rows");
}

#[test]
fn no_captured_enum_value_is_the_empty_string() {
    // Finding I7's regression guard, pinned against real frames: the gateway
    // used to emit "" for an out-of-range side or status. A captured frame
    // with an empty `side`/`status` means the fix regressed or the fixture
    // predates it.
    for (line, v) in frames() {
        let rows: Vec<serde_json::Value> = match v["type"].as_str() {
            Some("order.update") => vec![v.clone()],
            Some("snapshot") => v["orders"].as_array().cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        for r in rows {
            assert_ne!(r["side"], "", "line {line}: empty side in {r}");
            assert_ne!(r["status"], "", "line {line}: empty status in {r}");
        }
    }
}
```

- [ ] **Step 7: Run the golden test**

Run: `cargo test -p contracts --test ws_golden`
Expected: PASS, 5 tests. A failure here means the captured wire and the shared type genuinely disagree — **fix the type, never the fixture**.

- [ ] **Step 8: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/gateway/tests/capture_ws.rs \
        crates/contracts/tests/fixtures/gateway_ws_frames.ndjson \
        crates/contracts/tests/fixtures/PROVENANCE.md \
        crates/contracts/tests/ws_golden.rs
git commit -m "test(contracts): golden fixture of real gateway websocket frames

No captured gateway WS frame existed anywhere in the repo — ws_it.rs
hand-builds its data — so the shared wire types had nothing real to be
validated against. LESSONS rule one: golden fixtures are captured real
wire frames, because the legacy system's fabricated ones stayed green
while real frames failed.

Captured by connecting an ordinary websocket client to a running gateway
(no capture tee added to the gateway — that is its own slice), after the
Branch 2 gateway fixes so the fixture pins the corrected wire. PROVENANCE
records the run, the frame counts, and anything the capture could not
produce."
```

---

### Task 5: web-ui parses order and position frames instead of discarding them (finding I2, client half)

`services/web-ui/src/ws/protocol.rs:24-45` types `ServerMsg::Order` and `ServerMsg::Position` as `serde_json::Value` placeholders marked `// SP3`, and they fall into `fold`'s catch-all `_ => {}` arm — every one is parsed and then dropped.

**The spec's description of the snapshot problem is one step downstream of the truth.** It says `fold` discards a snapshot's orders and positions. In fact `ServerMsg::Snapshot` currently has **only** a `quotes` field, and serde ignores unknown fields by default, so a real snapshot's `orders` and `positions` arrays are gone **before `fold` ever runs**. Adding them to `fold` without adding them to the struct would change nothing. State it correctly in the code comment so the next reader is not hunting in the wrong function.

`fold` also **merges** a snapshot into existing state (`insert` per row, nothing cleared first), so a reconnect can only add or update keys — never remove one. A canceled order, an expired order, or a position that went flat while the socket was down stays on screen forever. Snapshot frames must **replace**.

**Files:**
- Modify: `services/web-ui/src/ws/protocol.rs:1-98` (types, `MarketState`, `fold`)
- Test: `services/web-ui/src/ws/protocol.rs` (existing `mod tests`)

**Interfaces:**
- Consumes: `contracts::ws::{OrderUpdate, PositionUpdate}` (Task 1); the fixture at `crates/contracts/tests/fixtures/gateway_ws_frames.ndjson` (Task 4).
- Produces:
  - `ws::protocol::MarketState { quotes: BTreeMap<String, QuoteUpdate>, orders: BTreeMap<String, OrderUpdate>, positions: BTreeMap<String, PositionUpdate> }` — orders keyed by `order_id`, positions by `instrument_id`.
  - `ws::protocol::ServerMsg::{Order(OrderUpdate), Position(PositionUpdate)}` and `Snapshot { quotes, orders, positions }`.
  - `fold` keeps its signature: `fold(MarketState, ServerMsg) -> MarketState`. `ws::socket::run_connection` needs no change — it already applies whatever `fold` does.

- [ ] **Step 1: Write the failing tests**

Add to the existing `mod tests` in `services/web-ui/src/ws/protocol.rs` (do not touch the five tests already there — `parses_quote_update`, `fold_updates_the_right_instrument`, `effective_mid_prefers_mid_then_bidask`, `backoff_doubles_and_caps`, `subscribe_json_round_trips`):

```rust
    /// The real captured gateway frames (Task 4). Embedded at compile time,
    /// inside `#[cfg(test)]`, so nothing reaches the WASM bundle.
    const CAPTURED_FRAMES: &str = include_str!(
        "../../../../crates/contracts/tests/fixtures/gateway_ws_frames.ndjson"
    );

    fn order(order_id: &str, status: &str) -> OrderUpdate {
        OrderUpdate {
            order_id: order_id.into(),
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            status: status.into(),
            qty: "10".into(),
            filled_qty: "0".into(),
            avg_fill_px: "".into(),
            ts_ns: 1,
        }
    }

    fn position(instrument_id: &str, net_qty: &str) -> PositionUpdate {
        PositionUpdate {
            instrument_id: instrument_id.into(),
            net_qty: net_qty.into(),
        }
    }

    #[test]
    fn parses_a_typed_order_update() {
        let m: ServerMsg = serde_json::from_str(
            r#"{"type":"order.update","order_id":"o1","instrument_id":"AAPL.US","side":"buy","status":"filled","qty":"10","filled_qty":"10","avg_fill_px":"100.26","ts_ns":7}"#,
        )
        .unwrap();
        match m {
            ServerMsg::Order(o) => {
                assert_eq!(o.order_id, "o1");
                assert_eq!(o.status, "filled");
                assert_eq!(o.avg_fill_px, "100.26"); // decimal string, verbatim
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn parses_a_typed_position_update() {
        let m: ServerMsg = serde_json::from_str(
            r#"{"type":"position.update","instrument_id":"BTC-USD.X","net_qty":"0.001"}"#,
        )
        .unwrap();
        match m {
            ServerMsg::Position(p) => {
                assert_eq!(p.instrument_id, "BTC-USD.X");
                assert_eq!(p.net_qty, "0.001");
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn a_snapshot_keeps_its_orders_and_positions() {
        // The real defect: `Snapshot` had ONLY a `quotes` field, so serde
        // silently dropped these two arrays before `fold` ever saw them.
        let m: ServerMsg = serde_json::from_str(
            r#"{"type":"snapshot","quotes":[],
                "orders":[{"order_id":"o1","instrument_id":"AAPL.US","side":"buy","status":"accepted","qty":"10","filled_qty":"0","avg_fill_px":"","ts_ns":1}],
                "positions":[{"instrument_id":"AAPL.US","net_qty":"10"}]}"#,
        )
        .unwrap();
        match m {
            ServerMsg::Snapshot { orders, positions, .. } => {
                assert_eq!(orders.len(), 1);
                assert_eq!(positions.len(), 1);
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn fold_keys_orders_by_order_id_and_positions_by_instrument() {
        let s = fold(MarketState::default(), ServerMsg::Order(order("o1", "new")));
        let s = fold(s, ServerMsg::Order(order("o2", "new")));
        let s = fold(s, ServerMsg::Position(position("AAPL.US", "10")));
        assert_eq!(s.orders.len(), 2);
        assert!(s.orders.contains_key("o1"));
        assert_eq!(s.positions.len(), 1);
        assert_eq!(s.positions["AAPL.US"].net_qty, "10");
    }

    #[test]
    fn a_later_delta_replaces_the_same_key() {
        let s = fold(MarketState::default(), ServerMsg::Order(order("o1", "new")));
        let s = fold(s, ServerMsg::Order(order("o1", "filled")));
        assert_eq!(s.orders.len(), 1);
        assert_eq!(s.orders["o1"].status, "filled");
    }

    #[test]
    fn a_snapshot_replaces_state_rather_than_merging_into_it() {
        // Finding I2, client half. Merging meant a reconnect could only ADD
        // or UPDATE keys, never REMOVE one — so a canceled order, an expired
        // order, or a position that went flat while the socket was down
        // stayed on screen forever.
        let stale = fold(MarketState::default(), ServerMsg::Order(order("gone", "accepted")));
        let stale = fold(stale, ServerMsg::Position(position("SPY.US", "5")));
        let stale = fold(
            stale,
            ServerMsg::Quote(QuoteUpdate {
                instrument_id: "SPY.US".into(),
                bid_px: "1".into(),
                ask_px: "3".into(),
                mid: "".into(),
                bid_sz: "".into(),
                ask_sz: "".into(),
                ts_ns: 1,
            }),
        );
        assert_eq!(stale.orders.len(), 1);
        assert_eq!(stale.positions.len(), 1);
        assert_eq!(stale.quotes.len(), 1);

        let fresh = fold(
            stale,
            ServerMsg::Snapshot {
                quotes: Vec::new(),
                orders: vec![order("still-here", "new")],
                positions: Vec::new(),
            },
        );

        assert!(!fresh.orders.contains_key("gone"), "stale order survived a snapshot");
        assert!(fresh.orders.contains_key("still-here"));
        assert_eq!(fresh.orders.len(), 1);
        assert!(fresh.positions.is_empty(), "stale position survived a snapshot");
        assert!(fresh.quotes.is_empty(), "stale quote survived a snapshot");
    }

    #[test]
    fn folding_the_same_snapshot_twice_is_idempotent() {
        let snap = || ServerMsg::Snapshot {
            quotes: Vec::new(),
            orders: vec![order("o1", "new")],
            positions: vec![position("AAPL.US", "10")],
        };
        let once = fold(MarketState::default(), snap());
        let twice = fold(once.clone(), snap());
        assert_eq!(once, twice);
    }

    #[test]
    fn pong_and_error_leave_state_untouched() {
        let s = fold(MarketState::default(), ServerMsg::Order(order("o1", "new")));
        let after_pong = fold(s.clone(), ServerMsg::Pong);
        assert_eq!(after_pong, s);
        let after_error = fold(
            s.clone(),
            ServerMsg::Error {
                message: "bad frame".into(),
            },
        );
        assert_eq!(after_error, s);
    }

    #[test]
    fn every_captured_gateway_frame_parses_and_folds() {
        // Real captured frames, never hand-written
        // (crates/contracts/tests/fixtures/PROVENANCE.md).
        let mut state = MarketState::default();
        let mut seen = 0usize;
        for (i, line) in CAPTURED_FRAMES.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let parsed: ServerMsg = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("line {}: {e}: {line}", i + 1));
            state = fold(state, parsed);
            seen += 1;
        }
        assert!(seen > 0, "captured fixture has no frames");
    }

    #[test]
    fn a_captured_snapshot_loses_no_row_to_serde() {
        // This is the exact bug, pinned against the real wire: count the rows
        // in the raw JSON, then count them after deserialization. They must
        // match. Holds for an empty capture too (0 == 0), and becomes a real
        // regression guard the moment a populated snapshot is captured.
        for (i, line) in CAPTURED_FRAMES.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let raw: serde_json::Value = serde_json::from_str(line).unwrap();
            if raw["type"] != "snapshot" {
                continue;
            }
            let raw_orders = raw["orders"].as_array().map(|a| a.len()).unwrap_or(0);
            let raw_positions = raw["positions"].as_array().map(|a| a.len()).unwrap_or(0);
            let raw_quotes = raw["quotes"].as_array().map(|a| a.len()).unwrap_or(0);

            match serde_json::from_str::<ServerMsg>(line).unwrap() {
                ServerMsg::Snapshot { quotes, orders, positions } => {
                    assert_eq!(orders.len(), raw_orders, "line {}: orders lost", i + 1);
                    assert_eq!(positions.len(), raw_positions, "line {}: positions lost", i + 1);
                    assert_eq!(quotes.len(), raw_quotes, "line {}: quotes lost", i + 1);
                }
                other => panic!("line {}: snapshot parsed as {other:?}", i + 1),
            }
        }
    }
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server protocol`
Expected: FAIL — a compile error, `struct variant 'ServerMsg::Snapshot' has no field named 'orders'`, plus `cannot find type 'OrderUpdate' in this scope`. A compile failure is the correct RED here: the placeholder types cannot express the assertions.

- [ ] **Step 3: Type the variants, widen `MarketState`, and make `fold` replace**

In `services/web-ui/src/ws/protocol.rs`, replace lines 1-6 (module doc and imports):

```rust
//! Pure, WASM-safe gateway WS protocol: parse the ServerMsg wire, fold quotes
//! into MarketState, build the subscribe frame, compute reconnect backoff.
//! No web-sys / no I/O here — that lives in socket.rs and stays untested-by-unit.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
```

with:

```rust
//! Pure, WASM-safe gateway WS protocol: parse the ServerMsg wire, fold
//! quotes, orders, and positions into MarketState, build the subscribe frame,
//! compute reconnect backoff. No web-sys / no I/O here — that lives in
//! socket.rs and stays untested-by-unit.
//!
//! `OrderUpdate` and `PositionUpdate` come from `contracts::ws` — one
//! definition shared with the gateway (CLAUDE.md principle #3). They used to
//! be `serde_json::Value` placeholders that `fold` dropped on the floor.
//! `QuoteUpdate` stays local on purpose: its `#[serde(default)]` posture
//! differs from the gateway's copy and unifying them is not this branch's
//! job (see `contracts::ws`'s module doc).

use contracts::ws::{OrderUpdate, PositionUpdate};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
```

Replace the `ServerMsg` enum (lines 24-45):

```rust
/// Server -> client frames.
///
/// `Snapshot` carries all three collections. It previously declared **only**
/// `quotes`, and serde ignores unknown fields by default — so a real
/// snapshot's `orders` and `positions` arrays were discarded here, at
/// deserialization, before `fold` ever ran. Adding them to `fold` alone would
/// have changed nothing; the fields had to exist first.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type")]
pub enum ServerMsg {
    #[serde(rename = "snapshot")]
    Snapshot {
        #[serde(default)]
        quotes: Vec<QuoteUpdate>,
        #[serde(default)]
        orders: Vec<OrderUpdate>,
        #[serde(default)]
        positions: Vec<PositionUpdate>,
    },
    #[serde(rename = "quote.update")]
    Quote(QuoteUpdate),
    #[serde(rename = "order.update")]
    Order(OrderUpdate),
    #[serde(rename = "position.update")]
    Position(PositionUpdate),
    #[serde(rename = "pong")]
    Pong,
    #[serde(rename = "error")]
    Error {
        #[serde(default)]
        message: String,
    },
}
```

Replace `MarketState` (lines 47-50):

```rust
/// Everything the socket knows right now.
///
/// `orders` is keyed by `order_id` — which *is* the `client_order_id` the
/// broker echoes back (`core-api/src/oms/state.rs::order_id_of`), not the
/// broker's own id. `positions` is keyed by `instrument_id` and holds the
/// **gateway's** Redis running net, which is one of three disagreeing
/// position numbers and is not the one a Close acts on (spec finding I3, and
/// see `contracts::ws::PositionUpdate`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarketState {
    pub quotes: BTreeMap<String, QuoteUpdate>,      // by instrument_id
    pub orders: BTreeMap<String, OrderUpdate>,      // by order_id
    pub positions: BTreeMap<String, PositionUpdate>, // by instrument_id
}
```

Replace `fold` (lines 74-88):

```rust
/// Fold one message into state.
///
/// A delta (`Quote`/`Order`/`Position`) upserts its own key. A `Snapshot`
/// **replaces** every collection outright rather than merging into it (spec
/// finding I2): merging meant a reconnect could only add or update keys and
/// could never remove one, so an order canceled or expired while the socket
/// was down — or a position that went flat, or every row after a cancel-all —
/// stayed on screen indefinitely. The snapshot is the server's complete
/// current answer; anything absent from it no longer exists.
pub fn fold(mut state: MarketState, msg: ServerMsg) -> MarketState {
    match msg {
        ServerMsg::Quote(q) => {
            state.quotes.insert(q.instrument_id.clone(), q);
        }
        ServerMsg::Order(o) => {
            state.orders.insert(o.order_id.clone(), o);
        }
        ServerMsg::Position(p) => {
            state.positions.insert(p.instrument_id.clone(), p);
        }
        ServerMsg::Snapshot {
            quotes,
            orders,
            positions,
        } => {
            state.quotes = quotes
                .into_iter()
                .map(|q| (q.instrument_id.clone(), q))
                .collect();
            state.orders = orders
                .into_iter()
                .map(|o| (o.order_id.clone(), o))
                .collect();
            state.positions = positions
                .into_iter()
                .map(|p| (p.instrument_id.clone(), p))
                .collect();
        }
        ServerMsg::Pong | ServerMsg::Error { .. } => {}
    }
    state
}
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server protocol`
Expected: PASS, 14 tests (the 5 pre-existing plus the 9 added).

- [ ] **Step 5: Build both targets**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0. This is the first build in which web-ui actually *uses* `contracts::` — the dependency was wired in SP1 but unreferenced. If it fails on a gated dependency, the fault is in `contracts::ws`, not here.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 6: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/web-ui/src/ws/protocol.rs
git commit -m "feat(web-ui): typed order/position frames and snapshot-replaces-merge

ServerMsg::Order and ::Position were serde_json::Value placeholders that
fold discarded. They are now the shared contracts::ws types.

The spec put the snapshot bug in fold; it was one step earlier. Snapshot
declared only a quotes field and serde ignores unknown fields, so a real
snapshot's orders and positions were gone before fold ran — adding them to
fold alone would have changed nothing.

fold now REPLACES on a snapshot instead of merging (finding I2): merging
could only add or update keys, so an order canceled or expired while the
socket was down stayed on screen forever. Validated against the real
captured frames, not hand-written JSON."
```

---

### Task 6: core-api exposes the ledger position — the number Close acts on (finding I3)

Three different numbers claim to be "the position" (spec finding I3):

1. **Broker truth** — `GET /positions` (`submit/http.rs:113-118`), a live Alpaca read.
2. **The gateway's Redis running net** — `gateway/src/ingest.rs`, accumulated only from events *this gateway process* has observed, with no TTL and no reconciliation. Flush Redis and it restarts at zero.
3. **The Postgres ledger** — `submit/db.rs::net_position`, a live `SUM(...)` over `oms_orders`.

`close_position` (`submit/http.rs:289`) reads **the third**. Research confirmed it: `db::net_position(&st.pool, &instrument_id)`. So the number a UI renders beside a Close affordance has to be the ledger number, or the operator will confirm one quantity and the server will act on another.

Nothing currently exposes it. `db::net_positions` — the all-instruments sibling already used by the admin flatten-all sweep — is exactly the query needed, so this is a new route over an existing function: no migration, no new SQL.

Nothing in Branch 2 renders a Close button (that is Branch 4). This endpoint exists so the panel built in Task 8 shows the right number from the start.

**Files:**
- Modify: `services/core-api/src/submit/http.rs:43-58` (route table)
- Modify: `services/core-api/src/submit/http.rs:60-118` (view type + handler)
- Test: `services/core-api/src/submit/http.rs` (existing `mod tests`)

**Interfaces:**
- Consumes: `submit::db::net_positions(&PgPool) -> Result<Vec<(String, Decimal)>, sqlx::Error>` (exists).
- Produces: `GET /positions/ledger` returning `Json(Vec<LedgerPositionView>)` where `LedgerPositionView { instrument_id: String, net_qty: String }`; and the pure `submit::http::map_ledger_positions(Vec<(String, Decimal)>) -> Vec<LedgerPositionView>`. Task 7 mirrors this JSON shape in web-ui.

- [ ] **Step 1: Write the failing mapping tests**

Add to the existing `mod tests` in `services/core-api/src/submit/http.rs`:

```rust
    #[test]
    fn map_ledger_positions_renders_decimals_as_strings_verbatim() {
        let rows = vec![
            ("AAPL.US".to_string(), Decimal::from_str("10").unwrap()),
            ("BTC-USD.X".to_string(), Decimal::from_str("0.001").unwrap()),
            ("SOXL.US".to_string(), Decimal::from_str("-5").unwrap()),
        ];
        let views = map_ledger_positions(rows);
        assert_eq!(views.len(), 3);
        assert_eq!(views[0].instrument_id, "AAPL.US");
        assert_eq!(views[0].net_qty, "10");
        assert_eq!(views[1].net_qty, "0.001");
        // A short is a negative net, not an absent row.
        assert_eq!(views[2].net_qty, "-5");
    }

    #[test]
    fn map_ledger_positions_preserves_scale_rather_than_normalizing() {
        // "0.50" and "0.5" are the same number but not the same string. The
        // wire carries the ledger's own rendering; the UI compares as Decimal
        // (never as a string) and displays verbatim.
        let rows = vec![("AAPL.US".to_string(), Decimal::from_str("0.50").unwrap())];
        assert_eq!(map_ledger_positions(rows)[0].net_qty, "0.50");
    }

    #[test]
    fn map_ledger_positions_on_a_flat_book_is_empty_not_an_error() {
        assert!(map_ledger_positions(Vec::new()).is_empty());
    }
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p core-api map_ledger_positions`
Expected: FAIL — `cannot find function 'map_ledger_positions' in this scope`.

- [ ] **Step 3: Add the view type, the mapping, and the handler**

In `services/core-api/src/submit/http.rs`, add after the `EquityView` struct (line 71):

```rust
/// One instrument's net position **as the Postgres ledger computes it** —
/// `Σ filled buys − Σ filled sells` over `oms_orders`
/// (`submit::db::net_position`).
///
/// This is the number `POST /positions/{instrument_id}/close` actually acts
/// on (`close_position` below reads exactly that function), which is why it
/// is exposed separately from `GET /positions` (broker truth) and from the
/// gateway's Redis running net. All three can disagree — spec finding I3 —
/// and a UI that renders a Close affordance must show the operator the
/// number the server will use, not whichever one it happened to have.
///
/// Broker `qty_available` also participates in capping the close size
/// (`close::closeable_side_qty`), but it is not this number.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LedgerPositionView {
    pub instrument_id: String,
    pub net_qty: String,
}

/// Render `db::net_positions`' rows to the wire view. `net_qty` is the
/// `Decimal`'s own string form — scale preserved, never rounded, never a
/// float (CLAUDE.md principle #4).
pub(crate) fn map_ledger_positions(rows: Vec<(String, Decimal)>) -> Vec<LedgerPositionView> {
    rows.into_iter()
        .map(|(instrument_id, net)| LedgerPositionView {
            instrument_id,
            net_qty: net.to_string(),
        })
        .collect()
}
```

Add the handler after `positions` (line 118):

```rust
/// `GET /positions/ledger` — read-only. Every instrument with a non-zero net
/// filled position in the OMS ledger.
///
/// `db::net_positions` already excludes zero nets in SQL (`HAVING ... <> 0`),
/// so a flat book returns `[]`, not a list of zeros. Additive: a new route
/// over a function the admin flatten-all sweep already uses. No migration.
async fn ledger_positions(State(st): State<SubmitState>) -> axum::response::Response {
    match db::net_positions(&st.pool).await {
        Ok(rows) => (StatusCode::OK, Json(map_ledger_positions(rows))).into_response(),
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("net_positions: {e}"),
        ),
    }
}
```

Add the route to `router` (line 54), immediately after the existing `/positions` route. The literal segment `ledger` does not collide with `/positions/{instrument_id}/close` or `/positions/{instrument_id}/cancel-orders` — those are three-segment paths, this is two:

```rust
        .route("/positions", get(positions))
        .route("/positions/ledger", get(ledger_positions))
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p core-api map_ledger_positions`
Expected: PASS, 3 tests.

- [ ] **Step 5: Run the full core-api suite**

Run: `cargo test -p core-api`
Expected: PASS. The DB-gated integration tests are `#[ignore]` and will not run; that is expected.

- [ ] **Step 6: Verify the route responds**

Start core-api locally with `AUTH_ENABLED=false` and the submission arm armed (it lives on the submit router, so `SUBMIT_ENABLED=false` correctly 404s it — that is the pre-existing behavior `GET /capabilities` from Branch 1 exists to explain).

Run: `curl -s -i localhost:8080/positions/ledger`

Expected: `200` with a JSON array. On a flat book that is `[]`; with filled orders in `oms_orders` it is one object per instrument, e.g. `[{"instrument_id":"BTC-USD.X","net_qty":"0.001"}]`.

Report the actual status and body. If the local stack cannot be started, say so rather than asserting the check passed.

- [ ] **Step 7: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/core-api/src/submit/http.rs
git commit -m "feat(core-api): add GET /positions/ledger

Three numbers claim to be the position (finding I3): broker truth from
GET /positions, the gateway's Redis running net, and the Postgres ledger.
close_position acts on the third, and nothing exposed it — so a UI could
only ever render a number the server would not use.

Additive: a new read-only route over db::net_positions, the same function
the admin flatten-all sweep already calls. No migration, no new SQL. Zero
nets are excluded in SQL, so a flat book returns []."
```

---

### Task 7: Seed endpoints and the pure merge logic for both panels

The panels read HTTP seeds and overlay live WS state. This task lands the three server-fn proxies and all the pure logic — no rsx, no signals — so the merge rules are unit-tested before anything renders them.

Three things make this more than a `zip`:

**Two vocabularies.** `GET /orders` returns the proto `as_str_name()` spelling (`"BUY"`, `"FILLED"`); the WS returns the gateway's (`"buy"`, `"filled"`). They are **not** the same strings. `contracts::ws::{canonical_side, canonical_status}` collapses them.

**Three position numbers.** Broker truth, ledger, and the gateway's live net all get their own column. The ledger is the one a Close will act on and is labeled as such; where broker and ledger disagree, both are shown rather than one silently picked (spec finding I3).

**`Decimal` comparison, never string comparison.** The legacy React code filtered with `net_qty !== "0"`, so `"0.00"` rendered as an open position. Every zero/equality decision here parses to `Decimal` first.

**Files:**
- Modify: `services/web-ui/src/api.rs` (three view types + three server fns)
- Create: `services/web-ui/src/trading/mod.rs`
- Create: `services/web-ui/src/trading/blotter.rs`
- Create: `services/web-ui/src/trading/positions.rs`
- Modify: `services/web-ui/src/lib.rs` and `services/web-ui/src/main.rs` (declare `mod trading;`)
- Test: `services/web-ui/src/trading/blotter.rs` and `services/web-ui/src/trading/positions.rs` (unit tests, same files)

**Interfaces:**
- Consumes: `contracts::ws::{OrderUpdate, PositionUpdate, canonical_side, canonical_status}` (Task 1); `ws::protocol::MarketState` (Task 5); `crate::server::proxy::forward_get`, `crate::api::safe_error_kind` (existing); core-api's `GET /orders`, `GET /positions`, `GET /positions/ledger` (Task 6).
- Produces:
  - `api::OrderView` (12 fields, mirrors `core-api/src/submit/orders.rs::OrderView`), `api::PositionView { instrument_id, qty, avg_price }`, `api::LedgerPositionView { instrument_id, net_qty }`
  - `api::orders() -> Result<Vec<OrderView>, ServerFnError>`, `api::positions() -> Result<Vec<PositionView>, ServerFnError>`, `api::ledger_positions() -> Result<Vec<LedgerPositionView>, ServerFnError>`
  - `trading::blotter::{BlotterRow, merge_orders}` — `merge_orders(&[OrderView], &BTreeMap<String, OrderUpdate>) -> Vec<BlotterRow>`
  - `trading::positions::{PositionRow, merge_positions}` — `merge_positions(&[LedgerPositionView], &[PositionView], &BTreeMap<String, PositionUpdate>) -> Vec<PositionRow>`

- [ ] **Step 1: Add the three view types and three server fns**

Add to `services/web-ui/src/api.rs`, after `CapabilitiesView`:

```rust
/// One row of core-api's `GET /orders`, mirrored field-for-field from
/// `services/core-api/src/submit/orders.rs::OrderView`.
///
/// `order_id` is *our* id — it is the `client_order_id`
/// (`core-api/src/oms/state.rs::order_id_of`) — and `broker_order_id` is
/// Alpaca's, on the same row.
///
/// **`side`/`status`/`origin` use a different vocabulary from the gateway
/// websocket.** This endpoint renders the proto `as_str_name()` constants
/// (`"BUY"`, `"FILLED"`, `"STATUS_UNSPECIFIED"`); the WS renders the gateway's
/// lowercase dotted-event spelling (`"buy"`, `"filled"`). Anything merging the
/// two must collapse them through `contracts::ws::{canonical_side,
/// canonical_status}` — see `crate::trading::blotter`. Every money field is a
/// decimal string and renders verbatim (CLAUDE.md principle #4).
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct OrderView {
    pub order_id: String,
    pub broker_order_id: String,
    pub instrument_id: String,
    pub side: String,
    pub status: String,
    pub origin: String,
    pub qty: String,
    pub filled_qty: String,
    pub avg_fill_px: Option<String>,
    pub limit_px: Option<String>,
    pub reason: String,
    pub ts_ns: i64,
}

/// One row of core-api's `GET /positions` — **broker truth**, a live Alpaca
/// read mapped through the instrument registry
/// (`core-api/src/submit/http.rs::PositionView`). `qty` is negative for a
/// short. This is not the number a Close acts on; see [`LedgerPositionView`].
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct PositionView {
    pub instrument_id: String,
    pub qty: String,
    pub avg_price: String,
}

/// One row of core-api's `GET /positions/ledger` — the Postgres ledger net
/// (`core-api/src/submit/db.rs::net_position`), which is the number
/// `POST /positions/{id}/close` actually acts on (spec finding I3). Zero nets
/// are excluded server-side, so every row here is a live position.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct LedgerPositionView {
    pub instrument_id: String,
    pub net_qty: String,
}

/// Proxy `GET /orders` to core-api using the forwarded session cookie.
///
/// No query string: core-api defaults to the 100 most-recently-updated rows
/// (`submit/orders.rs::list_orders`, hard-capped at 500). Deliberately seeded
/// from HTTP rather than from the WS snapshot — the snapshot rebuilds an
/// unbounded Redis set with N sequential GETs on every subscribe, and the
/// client re-subscribes on every reconnect.
#[server]
pub async fn orders() -> Result<Vec<OrderView>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/orders")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/orders",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("orders unavailable"));
    }

    resp.json::<Vec<OrderView>>()
        .await
        .map_err(|_| ServerFnError::new("orders response was not understood"))
}

/// Proxy `GET /positions` (broker truth) to core-api.
#[server]
pub async fn positions() -> Result<Vec<PositionView>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/positions")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/positions",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("positions unavailable"));
    }

    resp.json::<Vec<PositionView>>()
        .await
        .map_err(|_| ServerFnError::new("positions response was not understood"))
}

/// Proxy `GET /positions/ledger` to core-api. This is the number a Close
/// would act on, so it must never be silently defaulted on error — an empty
/// list and "we could not ask" are different facts and the caller has to be
/// able to tell them apart.
#[server]
pub async fn ledger_positions() -> Result<Vec<LedgerPositionView>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/positions/ledger")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/positions/ledger",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("ledger positions unavailable"));
    }

    resp.json::<Vec<LedgerPositionView>>()
        .await
        .map_err(|_| ServerFnError::new("ledger positions response was not understood"))
}
```

- [ ] **Step 2: Write the failing blotter tests**

Create `services/web-ui/src/trading/blotter.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn seed(order_id: &str, side: &str, status: &str, ts_ns: i64) -> OrderView {
        OrderView {
            order_id: order_id.into(),
            broker_order_id: "b-1".into(),
            instrument_id: "AAPL.US".into(),
            side: side.into(),
            status: status.into(),
            origin: "MANUAL".into(),
            qty: "10".into(),
            filled_qty: "0".into(),
            avg_fill_px: None,
            limit_px: None,
            reason: String::new(),
            ts_ns,
        }
    }

    fn live(order_id: &str, side: &str, status: &str, ts_ns: i64) -> OrderUpdate {
        OrderUpdate {
            order_id: order_id.into(),
            instrument_id: "AAPL.US".into(),
            side: side.into(),
            status: status.into(),
            qty: "10".into(),
            filled_qty: "10".into(),
            avg_fill_px: "100.26".into(),
            ts_ns,
        }
    }

    fn live_map(updates: Vec<OrderUpdate>) -> BTreeMap<String, OrderUpdate> {
        updates
            .into_iter()
            .map(|u| (u.order_id.clone(), u))
            .collect()
    }

    #[test]
    fn the_two_vocabularies_collapse_to_one() {
        // GET /orders says "BUY"/"FILLED"; the websocket says "buy"/"filled".
        // A blotter that showed both spellings would look like two systems.
        let rows = merge_orders(&[seed("o1", "BUY", "FILLED", 1)], &BTreeMap::new());
        assert_eq!(rows[0].side, "buy");
        assert_eq!(rows[0].status, "filled");

        let rows = merge_orders(&[], &live_map(vec![live("o2", "buy", "filled", 1)]));
        assert_eq!(rows[0].side, "buy");
        assert_eq!(rows[0].status, "filled");
    }

    #[test]
    fn the_proto_zero_value_reads_as_unspecified() {
        let rows = merge_orders(
            &[seed("o1", "SIDE_UNSPECIFIED", "STATUS_UNSPECIFIED", 1)],
            &BTreeMap::new(),
        );
        assert_eq!(rows[0].side, "unspecified");
        assert_eq!(rows[0].status, "unspecified");
    }

    #[test]
    fn an_unrecognized_status_is_shown_verbatim_never_blanked() {
        // Finding I7's UI half: an operator seeing an empty status cell
        // learns nothing. "99" at least says "something unexpected".
        let rows = merge_orders(&[seed("o1", "99", "99", 1)], &BTreeMap::new());
        assert_eq!(rows[0].side, "99");
        assert_eq!(rows[0].status, "99");
    }

    #[test]
    fn live_wins_over_the_seed_for_the_same_order() {
        let rows = merge_orders(
            &[seed("o1", "BUY", "ACCEPTED", 1)],
            &live_map(vec![live("o1", "buy", "filled", 9)]),
        );
        assert_eq!(rows.len(), 1, "one order must produce one row");
        assert_eq!(rows[0].status, "filled");
        assert_eq!(rows[0].filled_qty, "10");
        assert_eq!(rows[0].avg_fill_px, "100.26");
        assert!(rows[0].live);
    }

    #[test]
    fn a_seed_only_row_keeps_the_fields_the_websocket_does_not_carry() {
        // broker_order_id, origin, limit_px, and reason exist only on the
        // HTTP row — a live overlay must not blank them.
        let mut s = seed("o1", "BUY", "REJECTED", 1);
        s.reason = "exceeds_notional".into();
        s.limit_px = Some("99.50".into());
        let rows = merge_orders(&[s], &BTreeMap::new());
        assert_eq!(rows[0].broker_order_id, "b-1");
        assert_eq!(rows[0].origin, "manual");
        assert_eq!(rows[0].limit_px.as_deref(), Some("99.50"));
        assert_eq!(rows[0].reason, "exceeds_notional");
        assert!(!rows[0].live);
    }

    #[test]
    fn a_live_overlay_preserves_the_seed_only_fields() {
        let mut s = seed("o1", "BUY", "ACCEPTED", 1);
        s.limit_px = Some("99.50".into());
        let rows = merge_orders(&[s], &live_map(vec![live("o1", "buy", "filled", 9)]));
        assert_eq!(rows[0].status, "filled", "live wins on the shared fields");
        assert_eq!(rows[0].limit_px.as_deref(), Some("99.50"));
        assert_eq!(rows[0].broker_order_id, "b-1");
    }

    #[test]
    fn a_live_only_order_still_appears() {
        // An order placed after the page loaded has no seed row.
        let rows = merge_orders(&[], &live_map(vec![live("o-new", "buy", "new", 5)]));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].order_id, "o-new");
        assert_eq!(rows[0].broker_order_id, "");
    }

    #[test]
    fn rows_are_newest_first_and_deterministic() {
        let rows = merge_orders(
            &[
                seed("o-old", "BUY", "FILLED", 1),
                seed("o-new", "BUY", "FILLED", 9),
                seed("a-tie", "BUY", "FILLED", 9),
            ],
            &BTreeMap::new(),
        );
        let ids: Vec<&str> = rows.iter().map(|r| r.order_id.as_str()).collect();
        // ts_ns descending; ties broken by order_id ascending so a re-render
        // never reshuffles rows under the operator's cursor.
        assert_eq!(ids, vec!["a-tie", "o-new", "o-old"]);
    }

    #[test]
    fn merging_is_idempotent() {
        let s = vec![seed("o1", "BUY", "ACCEPTED", 1)];
        let l = live_map(vec![live("o1", "buy", "filled", 9)]);
        assert_eq!(merge_orders(&s, &l), merge_orders(&s, &l));
    }

    #[test]
    fn a_duplicated_seed_row_still_produces_one_row() {
        // Defensive: core-api keys on order_id, but a blotter that could ever
        // render the same order twice is a blotter an operator cannot count.
        let rows = merge_orders(
            &[seed("o1", "BUY", "ACCEPTED", 1), seed("o1", "BUY", "FILLED", 2)],
            &BTreeMap::new(),
        );
        assert_eq!(rows.len(), 1);
    }
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server blotter`
Expected: FAIL — the module is not declared and `merge_orders` / `BlotterRow` do not exist.

- [ ] **Step 4: Write the blotter merge**

Prepend to `services/web-ui/src/trading/blotter.rs`:

```rust
//! Pure orders-blotter merge: the HTTP seed (`GET /orders`) overlaid with
//! live websocket `order.update` frames. No rsx, no signals, no I/O.
//!
//! **Live wins, keyed on `order_id`** — which *is* the `client_order_id`
//! (`core-api/src/oms/state.rs::order_id_of`), so the two sources key on the
//! same value. A live frame is by definition newer than the page's seed.
//!
//! The two sources spell enums differently: `GET /orders` uses the proto
//! `as_str_name()` constants (`"BUY"`, `"FILLED"`) and the websocket uses the
//! gateway's lowercase spelling (`"buy"`, `"filled"`). Both are collapsed
//! through `contracts::ws::{canonical_side, canonical_status}`. An
//! unrecognized value passes through verbatim rather than being blanked — an
//! empty status cell tells the operator nothing.
//!
//! Money renders verbatim: every quantity and price here is the decimal
//! string from the wire, never parsed to a float (CLAUDE.md principle #4).

use std::collections::BTreeMap;

use contracts::ws::{canonical_side, canonical_status, OrderUpdate};

use crate::api::OrderView;

/// One blotter row. Derives `PartialEq` so a `use_memo` over a
/// `Vec<BlotterRow>` can suppress a re-render when a quote tick leaves the
/// orders unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlotterRow {
    /// Our id — the `client_order_id`. The row key; never an index.
    pub order_id: String,
    /// Alpaca's id. Empty for a live-only row: the websocket frame does not
    /// carry it.
    pub broker_order_id: String,
    pub instrument_id: String,
    /// Canonical lowercase side.
    pub side: String,
    /// Canonical lowercase status.
    pub status: String,
    /// Canonical lowercase origin (`manual`/`bot`). Seed-only; empty on a
    /// live-only row.
    pub origin: String,
    pub qty: String,
    pub filled_qty: String,
    /// Empty when unknown, not `"0"` — an unfilled order has no average
    /// price, which is not the same as an average price of zero.
    pub avg_fill_px: String,
    /// Seed-only.
    pub limit_px: Option<String>,
    /// Seed-only; populated on a rejection or cancellation.
    pub reason: String,
    pub ts_ns: i64,
    /// True when a live websocket frame supplied this row's mutable fields.
    pub live: bool,
}

fn row_from_seed(v: &OrderView) -> BlotterRow {
    BlotterRow {
        order_id: v.order_id.clone(),
        broker_order_id: v.broker_order_id.clone(),
        instrument_id: v.instrument_id.clone(),
        side: canonical_side(&v.side),
        status: canonical_status(&v.status),
        origin: v.origin.trim().to_ascii_lowercase(),
        qty: v.qty.clone(),
        filled_qty: v.filled_qty.clone(),
        avg_fill_px: v.avg_fill_px.clone().unwrap_or_default(),
        limit_px: v.limit_px.clone(),
        reason: v.reason.clone(),
        ts_ns: v.ts_ns,
        live: false,
    }
}

fn row_from_live(u: &OrderUpdate) -> BlotterRow {
    BlotterRow {
        order_id: u.order_id.clone(),
        broker_order_id: String::new(),
        instrument_id: u.instrument_id.clone(),
        side: canonical_side(&u.side),
        status: canonical_status(&u.status),
        origin: String::new(),
        qty: u.qty.clone(),
        filled_qty: u.filled_qty.clone(),
        avg_fill_px: u.avg_fill_px.clone(),
        limit_px: None,
        reason: String::new(),
        ts_ns: u.ts_ns,
        live: true,
    }
}

/// Overlay `live` onto `seed`, keyed on `order_id`, live wins.
///
/// The result is the union of both sources — an order placed after the page
/// loaded exists only in `live`, and an order that has fallen out of the
/// gateway's LVC exists only in `seed`. Rows are newest-first by `ts_ns` with
/// ties broken by `order_id` ascending, so the order is total and a re-render
/// never reshuffles rows under the operator's cursor.
///
/// Fields the websocket frame does not carry (`broker_order_id`, `origin`,
/// `limit_px`, `reason`) are taken from the seed row when one exists, so a
/// live overlay never blanks a column.
pub fn merge_orders(seed: &[OrderView], live: &BTreeMap<String, OrderUpdate>) -> Vec<BlotterRow> {
    let mut by_id: BTreeMap<String, BlotterRow> = BTreeMap::new();

    for v in seed {
        // A later duplicate replaces an earlier one; one order is one row.
        by_id.insert(v.order_id.clone(), row_from_seed(v));
    }

    for (order_id, u) in live {
        let mut row = row_from_live(u);
        if let Some(prior) = by_id.get(order_id) {
            row.broker_order_id = prior.broker_order_id.clone();
            row.origin = prior.origin.clone();
            row.limit_px = prior.limit_px.clone();
            row.reason = prior.reason.clone();
        }
        by_id.insert(order_id.clone(), row);
    }

    let mut rows: Vec<BlotterRow> = by_id.into_values().collect();
    rows.sort_by(|a, b| b.ts_ns.cmp(&a.ts_ns).then_with(|| a.order_id.cmp(&b.order_id)));
    rows
}
```

Create `services/web-ui/src/trading/mod.rs`:

```rust
//! Read-only order-path panels: the pure merge logic behind the orders
//! blotter and the positions panel.
//!
//! Everything here is a pure function over plain data — no rsx, no signals,
//! no I/O — so the rules that decide what an operator sees are unit-tested
//! rather than inferred from a rendered page. The screen that consumes them
//! is `crate::screens::trading`.
//!
//! Nothing in this module can place, modify, cancel, or close an order. The
//! order ticket is SP3 Branch 3; Close and Cancel-open-orders are Branch 4.

pub mod blotter;
pub mod positions;
```

Add `pub mod trading;` to `services/web-ui/src/lib.rs`, alphabetically after `pub mod screens;`:

```rust
pub mod screens;
#[cfg(feature = "server")]
pub mod server;
pub mod trading;
pub mod ws;
```

Read `services/web-ui/src/main.rs` first and add the module declaration there too, matching however its siblings are declared in that file — the two files differ, and a module declared in only one will fail to build for the other target.

- [ ] **Step 5: Run the blotter tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server blotter`
Expected: PASS, 10 tests.

- [ ] **Step 6: Write the failing positions tests**

Create `services/web-ui/src/trading/positions.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(instrument_id: &str, net_qty: &str) -> LedgerPositionView {
        LedgerPositionView {
            instrument_id: instrument_id.into(),
            net_qty: net_qty.into(),
        }
    }

    fn broker(instrument_id: &str, qty: &str) -> PositionView {
        PositionView {
            instrument_id: instrument_id.into(),
            qty: qty.into(),
            avg_price: "100.00".into(),
        }
    }

    fn live_map(updates: Vec<(&str, &str)>) -> BTreeMap<String, PositionUpdate> {
        updates
            .into_iter()
            .map(|(i, n)| {
                (
                    i.to_string(),
                    PositionUpdate {
                        instrument_id: i.into(),
                        net_qty: n.into(),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn a_zero_point_zero_zero_net_is_not_an_open_position() {
        // The legacy React bug: `net_qty !== "0"` is a STRING compare, so
        // "0.00" rendered as an open position. Every zero decision here goes
        // through Decimal.
        let rows = merge_positions(
            &[ledger("AAPL.US", "0.00")],
            &[broker("AAPL.US", "0")],
            &live_map(vec![("AAPL.US", "0.000")]),
        );
        assert!(rows.is_empty(), "a flat position must not render: {rows:?}");
    }

    #[test]
    fn a_negative_net_is_an_open_short() {
        let rows = merge_positions(&[ledger("SOXL.US", "-5")], &[], &BTreeMap::new());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].ledger_qty, "-5");
    }

    #[test]
    fn a_fractional_crypto_net_survives_verbatim() {
        let rows = merge_positions(&[ledger("BTC-USD.X", "0.00010000")], &[], &BTreeMap::new());
        assert_eq!(rows.len(), 1);
        // Displayed exactly as the ledger rendered it — never rounded, never
        // round-tripped through a float.
        assert_eq!(rows[0].ledger_qty, "0.00010000");
    }

    #[test]
    fn the_ledger_number_is_the_one_close_would_act_on() {
        // Finding I3. All three are carried; `ledger_qty` is the one the
        // server uses, so it is required, not optional.
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[broker("AAPL.US", "12")],
            &live_map(vec![("AAPL.US", "8")]),
        );
        assert_eq!(rows[0].ledger_qty, "10");
        assert_eq!(rows[0].broker_qty.as_deref(), Some("12"));
        assert_eq!(rows[0].live_qty.as_deref(), Some("8"));
    }

    #[test]
    fn a_ledger_broker_disagreement_is_flagged_and_both_numbers_survive() {
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[broker("AAPL.US", "12")],
            &BTreeMap::new(),
        );
        assert!(rows[0].broker_disagrees, "disagreement must be visible, not resolved");
        assert_eq!(rows[0].ledger_qty, "10");
        assert_eq!(rows[0].broker_qty.as_deref(), Some("12"));
    }

    #[test]
    fn agreement_across_differing_scales_is_not_a_disagreement() {
        // "10" and "10.00" are the same position. A string compare would call
        // this a discrepancy and cry wolf on every crypto row.
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[broker("AAPL.US", "10.00")],
            &BTreeMap::new(),
        );
        assert!(!rows[0].broker_disagrees);
    }

    #[test]
    fn an_instrument_only_the_broker_knows_about_still_appears() {
        // A position the ledger has no record of is the most alarming case
        // there is; dropping the row would hide it.
        let rows = merge_positions(&[], &[broker("TSLA.US", "3")], &BTreeMap::new());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].instrument_id, "TSLA.US");
        assert_eq!(rows[0].ledger_qty, "0");
        assert!(rows[0].broker_disagrees);
    }

    #[test]
    fn an_instrument_only_the_gateway_knows_about_still_appears() {
        let rows = merge_positions(&[], &[], &live_map(vec![("BTC-USD.X", "0.001")]));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].live_qty.as_deref(), Some("0.001"));
        assert_eq!(rows[0].broker_qty, None);
    }

    #[test]
    fn an_unparseable_quantity_keeps_the_row_and_flags_it() {
        // Fail loud. A number we cannot read is not a reason to hide a
        // position from the operator.
        let rows = merge_positions(
            &[ledger("AAPL.US", "not-a-number")],
            &[broker("AAPL.US", "10")],
            &BTreeMap::new(),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].ledger_qty, "not-a-number");
        assert!(rows[0].broker_disagrees);
    }

    #[test]
    fn broker_avg_price_rides_along_when_the_broker_has_the_row() {
        let rows = merge_positions(&[ledger("AAPL.US", "10")], &[broker("AAPL.US", "10")], &BTreeMap::new());
        assert_eq!(rows[0].avg_price.as_deref(), Some("100.00"));
        let rows = merge_positions(&[ledger("AAPL.US", "10")], &[], &BTreeMap::new());
        assert_eq!(rows[0].avg_price, None);
    }

    #[test]
    fn rows_are_sorted_by_instrument_and_merging_is_idempotent() {
        let l = vec![ledger("SPY.US", "1"), ledger("AAPL.US", "1")];
        let rows = merge_positions(&l, &[], &BTreeMap::new());
        let ids: Vec<&str> = rows.iter().map(|r| r.instrument_id.as_str()).collect();
        assert_eq!(ids, vec!["AAPL.US", "SPY.US"]);
        assert_eq!(rows, merge_positions(&l, &[], &BTreeMap::new()));
    }
}
```

- [ ] **Step 7: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server trading::positions`
Expected: FAIL — `merge_positions` and `PositionRow` do not exist.

- [ ] **Step 8: Write the positions merge**

Prepend to `services/web-ui/src/trading/positions.rs`:

```rust
//! Pure positions-panel merge over the three numbers that all claim to be
//! "the position" (spec finding I3):
//!
//! 1. **The Postgres ledger** (`GET /positions/ledger`) — `Σ filled buys −
//!    Σ filled sells` over `oms_orders`. **This is the number
//!    `POST /positions/{id}/close` actually acts on**
//!    (`core-api/src/submit/http.rs::close_position` reads
//!    `db::net_position`), so it is the required field on every row.
//! 2. **Broker truth** (`GET /positions`) — a live Alpaca read.
//! 3. **The gateway's Redis running net** (websocket `position.update`) —
//!    accumulated only from the events that gateway process has personally
//!    observed, with no TTL and no reconciliation.
//!
//! Where they disagree the panel **shows all of them and says so** rather
//! than silently picking one. Nothing in Branch 2 renders a Close button
//! (that is Branch 4), but the row is built so the number beside it, when it
//! arrives, is already the one the server will use.
//!
//! **Every zero and equality decision compares as `Decimal`, never as a
//! string.** The legacy React panel filtered with `net_qty !== "0"`, so a
//! flat `"0.00"` rendered as an open position. Display is still the verbatim
//! decimal string — parsing happens only to compare (CLAUDE.md principle #4).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use contracts::ws::PositionUpdate;
use rust_decimal::Decimal;

use crate::api::{LedgerPositionView, PositionView};

/// One positions-panel row. Derives `PartialEq` so a `use_memo` over a
/// `Vec<PositionRow>` suppresses re-renders when a quote tick leaves the
/// positions unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionRow {
    pub instrument_id: String,
    /// The Postgres ledger net — **the number a Close will act on**. `"0"`
    /// when the ledger has no row for this instrument, which is itself worth
    /// showing beside a non-zero broker qty.
    pub ledger_qty: String,
    /// Broker truth, when the broker reports this instrument at all.
    pub broker_qty: Option<String>,
    /// The gateway's running net, when the socket has one.
    pub live_qty: Option<String>,
    /// Broker average entry price. Broker-only; the ledger does not carry it.
    pub avg_price: Option<String>,
    /// True when the ledger and broker figures differ as `Decimal`s, when the
    /// broker reports a position the ledger does not, or when either value
    /// could not be parsed at all. All three are things an operator must see,
    /// not things to resolve silently.
    pub broker_disagrees: bool,
}

/// Parse a wire quantity. `None` for anything that is not a decimal — the
/// caller treats that as "unknown", never as zero.
fn qty(raw: &str) -> Option<Decimal> {
    Decimal::from_str(raw.trim()).ok()
}

/// True when the value is a decimal that is exactly zero. An unparseable
/// value is **not** zero: it is unknown, and an unknown position stays on
/// screen.
fn is_flat(raw: &str) -> bool {
    qty(raw) == Some(Decimal::ZERO)
}

/// Build one row per instrument across all three sources.
///
/// A row is kept when **any** source reports a non-zero (or unparseable)
/// quantity. Rows are sorted by `instrument_id`, so the order is total and a
/// re-render never reshuffles them.
pub fn merge_positions(
    ledger: &[LedgerPositionView],
    broker: &[PositionView],
    live: &BTreeMap<String, PositionUpdate>,
) -> Vec<PositionRow> {
    let by_ledger: BTreeMap<&str, &LedgerPositionView> = ledger
        .iter()
        .map(|l| (l.instrument_id.as_str(), l))
        .collect();
    let by_broker: BTreeMap<&str, &PositionView> = broker
        .iter()
        .map(|b| (b.instrument_id.as_str(), b))
        .collect();

    let ids: BTreeSet<&str> = by_ledger
        .keys()
        .copied()
        .chain(by_broker.keys().copied())
        .chain(live.keys().map(|k| k.as_str()))
        .collect();

    ids.into_iter()
        .filter_map(|id| {
            let ledger_qty = by_ledger
                .get(id)
                .map(|l| l.net_qty.clone())
                .unwrap_or_else(|| "0".to_string());
            let broker_qty = by_broker.get(id).map(|b| b.qty.clone());
            let live_qty = live.get(id).map(|p| p.net_qty.clone());
            let avg_price = by_broker.get(id).map(|b| b.avg_price.clone());

            // Decimal comparison, never string comparison: "0.00" is flat.
            let all_flat = is_flat(&ledger_qty)
                && broker_qty.as_deref().map(is_flat).unwrap_or(true)
                && live_qty.as_deref().map(is_flat).unwrap_or(true);
            if all_flat {
                return None;
            }

            let broker_disagrees = match (&broker_qty, qty(&ledger_qty)) {
                // Broker has no row: a disagreement only if the ledger claims
                // a position the broker does not report.
                (None, Some(l)) => l != Decimal::ZERO,
                (None, None) => true, // ledger qty unreadable
                (Some(b), Some(l)) => match qty(b) {
                    Some(b) => b != l,
                    None => true, // broker qty unreadable
                },
                (Some(_), None) => true, // ledger qty unreadable
            };

            Some(PositionRow {
                instrument_id: id.to_string(),
                ledger_qty,
                broker_qty,
                live_qty,
                avg_price,
                broker_disagrees,
            })
        })
        .collect()
}
```

- [ ] **Step 9: Run the positions tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server trading::positions`
Expected: PASS, 11 tests.

- [ ] **Step 10: Build both targets and run the suite**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0. `trading/` is pure and WASM-safe; the `#[server]` macro keeps the three proxies' bodies out of the client bundle.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 11: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/web-ui/src/api.rs \
        services/web-ui/src/trading/mod.rs \
        services/web-ui/src/trading/blotter.rs \
        services/web-ui/src/trading/positions.rs \
        services/web-ui/src/lib.rs \
        services/web-ui/src/main.rs
git commit -m "feat(web-ui): seed proxies and pure merge logic for the order panels

Three read-only server fns (GET /orders, /positions, /positions/ledger)
plus the pure logic behind both panels, unit-tested before anything
renders it.

GET /orders and the websocket use different enum vocabularies -- BUY vs
buy, FILLED vs filled -- so merge_orders collapses both through
contracts::ws::canonical_*, with live winning per order_id and seed-only
fields preserved under the overlay.

merge_positions carries all three position numbers (finding I3) with the
Postgres ledger -- what close_position actually acts on -- as the required
field, and flags rather than resolves a broker/ledger disagreement. Every
zero and equality test compares as Decimal: the legacy string compare
rendered a flat 0.00 as an open position."
```

---

### Task 8: The read-only `/trading` screen

The two panels, on a new authed route. **Read-only: no button on this screen mutates anything.** The order ticket is Branch 3; Close and Cancel-open-orders are Branch 4.

Two structural requirements from the spec, both load-bearing:

**Re-render isolation.** Dioxus signals subscribe at whole-signal granularity and quotes tick continuously, so reading `MarketState` directly in a leaf table — which `screens/dashboard.rs::QuotesTable` does, acceptably, because quotes are what it renders — would re-render both panels on every quote. Every consumer of orders or positions sits behind a `use_memo` whose output derives `PartialEq`, and children take `ReadSignal<T>`.

**SSR safety.** `use_live` is a paired `#[cfg]` pair of free functions with the same signature, called unconditionally, exactly as `screens/dashboard.rs:56-70` does it. Reuse that shape rather than inventing a second seam.

**Files:**
- Create: `services/web-ui/src/screens/trading.rs`
- Modify: `services/web-ui/src/screens/mod.rs` (declare the module)
- Modify: `services/web-ui/src/app.rs` (add the route)
- Modify: `services/web-ui/src/components/mod.rs` (nav link)
- Modify: `services/web-ui/README.md` (document the screen)
- Test: `services/web-ui/src/screens/trading.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `api::{orders, positions, ledger_positions}` and `api::{OrderView, PositionView, LedgerPositionView}` (Task 7); `trading::blotter::{BlotterRow, merge_orders}`, `trading::positions::{PositionRow, merge_positions}` (Task 7); `ws::protocol::{MarketState, Status}` (Task 5); `screens::dashboard::{INSTRUMENTS, status_label}` (existing, both `pub`); `components::NavHeader`.
- Produces: `app::Route::Trading {}` at `/trading`; `screens::trading::Trading`; `screens::trading::{qty_cell, disagreement_note}` (pure display helpers).

- [ ] **Step 1: Write the failing display-helper tests**

Create `services/web-ui/src/screens/trading.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_quantity_renders_as_an_em_dash_not_as_zero() {
        // "—" means "this source has no row". "0" means "this source says
        // flat". Collapsing them would hide a broker/ledger disagreement.
        assert_eq!(qty_cell(None), "—");
        assert_eq!(qty_cell(Some("0")), "0");
        assert_eq!(qty_cell(Some("10.00")), "10.00");
        // Verbatim: never reformatted, never rounded.
        assert_eq!(qty_cell(Some("0.00010000")), "0.00010000");
    }

    #[test]
    fn an_agreeing_row_has_no_disagreement_note() {
        assert_eq!(disagreement_note(false), None);
    }

    #[test]
    fn a_disagreeing_row_names_which_number_close_would_use() {
        let note = disagreement_note(true).expect("a note");
        assert!(note.contains("ledger"), "the note must name the ledger: {note}");
        assert!(note.contains("broker"), "the note must name the broker: {note}");
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server trading::tests`
Expected: FAIL — the module is not declared and `qty_cell` / `disagreement_note` do not exist.

- [ ] **Step 3: Write the screen**

Prepend to `services/web-ui/src/screens/trading.rs`:

```rust
//! The `/trading` screen: a positions panel and an orders blotter, both
//! **read-only**.
//!
//! Nothing here places, modifies, cancels, or closes an order. The order
//! ticket is SP3 Branch 3; per-row Close and Cancel-open-orders are Branch 4.
//! The panels are built now so those affordances attach to rows that already
//! show the right numbers.
//!
//! **Data flow:** an HTTP seed (`api::orders`, `api::positions`,
//! `api::ledger_positions`) fetched once per page via SSR, overlaid with live
//! gateway websocket state. Deliberately seeded from HTTP rather than from
//! the websocket snapshot — the snapshot rebuilds an unbounded Redis set with
//! N sequential GETs on every subscribe, and the client re-subscribes on
//! every reconnect.
//!
//! **Re-render isolation is the load-bearing state decision.** Dioxus signals
//! subscribe at whole-signal granularity and quotes tick continuously, so
//! both panels sit behind a `use_memo` whose output (`Vec<BlotterRow>`,
//! `Vec<PositionRow>`) derives `PartialEq`: a quote tick that leaves the
//! orders unchanged produces an equal `Vec` and no re-render. Children take
//! `ReadSignal<T>` and never a writable `Signal`.
//!
//! **Positions show three numbers** (spec finding I3). The ledger column is
//! the one `POST /positions/{id}/close` will act on; broker truth and the
//! gateway's running net sit beside it, and a disagreement is called out
//! rather than resolved. See `crate::trading::positions`.
//!
//! **SSR.** `use_live` is a `#[cfg]`-gated pair of free functions with the
//! same signature, called unconditionally from the component body — the same
//! shape `screens::dashboard` uses, so hook-call order is identical within
//! whichever build compiled.

use dioxus::prelude::*;

use crate::api;
use crate::components::NavHeader;
use crate::screens::dashboard::{status_label, INSTRUMENTS};
use crate::trading::blotter::{merge_orders, BlotterRow};
use crate::trading::positions::{merge_positions, PositionRow};
use crate::ws::protocol::{MarketState, Status};

/// Live gateway connection: real WebSocket on the `web` build, constant
/// "not connected yet" signals on the server build (SSR never opens a
/// browser socket). Both variants call `use_signal`/`use_hook`-based hooks
/// unconditionally, so hook order is stable within whichever build compiled.
#[cfg(feature = "web")]
fn use_live(instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>) {
    crate::ws::socket::use_gateway(instruments)
}

#[cfg(not(feature = "web"))]
fn use_live(_instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>) {
    let market = use_signal(MarketState::default);
    let status = use_signal(|| Status::Connecting);
    (market, status)
}

/// A quantity cell. `None` — this source has no row for the instrument —
/// renders as an em dash, which is a different fact from `"0"` ("this source
/// says flat"). Collapsing the two would hide exactly the disagreement the
/// panel exists to surface. The value renders verbatim; money is never
/// reformatted here (CLAUDE.md principle #4).
pub fn qty_cell(value: Option<&str>) -> &str {
    value.unwrap_or("—")
}

/// The warning shown on a row whose ledger and broker figures disagree.
/// Names both sources and says which one a Close would use, because the
/// operator's next question is always "so which is it?".
pub fn disagreement_note(broker_disagrees: bool) -> Option<&'static str> {
    if broker_disagrees {
        Some(
            "Ledger and broker disagree. A close acts on the ledger quantity; \
             the broker figure is shown for comparison.",
        )
    } else {
        None
    }
}

#[component]
pub fn Trading() -> Element {
    let instruments: Vec<String> = INSTRUMENTS.iter().map(|s| s.to_string()).collect();
    let (market, status) = use_live(instruments);

    let orders_res = use_server_future(api::orders)?;
    let positions_res = use_server_future(api::positions)?;
    let ledger_res = use_server_future(api::ledger_positions)?;

    // Both panels read these memos, never `market()` directly: quotes tick
    // continuously and a whole-signal read in a leaf table is a re-render
    // storm. `Vec<BlotterRow>`/`Vec<PositionRow>` derive `PartialEq`, so an
    // unchanged result short-circuits the child.
    let blotter_rows = use_memo(move || {
        let seed = orders_res().and_then(|r| r.ok()).unwrap_or_default();
        merge_orders(&seed, &market().orders)
    });

    let position_rows = use_memo(move || {
        let ledger = ledger_res().and_then(|r| r.ok()).unwrap_or_default();
        let broker = positions_res().and_then(|r| r.ok()).unwrap_or_default();
        merge_positions(&ledger, &broker, &market().positions)
    });

    // A failed seed is surfaced, never swallowed: the panels still render
    // from live state, but the operator has to know they are incomplete.
    let seed_failed = use_memo(move || {
        orders_res().is_some_and(|r| r.is_err())
            || positions_res().is_some_and(|r| r.is_err())
            || ledger_res().is_some_and(|r| r.is_err())
    });

    let (label, badge_class) = status_label(status());

    rsx! {
        div { class: "min-h-screen bg-slate-50",
            NavHeader {}
            div { class: "mx-auto max-w-6xl p-6",
                div { class: "mb-4 flex items-center gap-3",
                    h1 { class: "text-xl font-semibold text-slate-800", "Trading" }
                    span { class: "rounded-full px-3 py-1 text-xs font-semibold {badge_class}", "{label}" }
                    span { class: "rounded bg-slate-200 px-2 py-0.5 text-xs font-semibold text-slate-700",
                        "READ ONLY"
                    }
                }
                if seed_failed() {
                    div {
                        class: "mb-4 rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                        role: "status",
                        "Could not load the order/position history from the server. \
                         Showing live data only — this view may be incomplete."
                    }
                }
                PositionsPanel { rows: position_rows.into() }
                div { class: "mt-6",
                    OrdersBlotter { rows: blotter_rows.into() }
                }
            }
        }
    }
}

/// Account-wide positions. Single-operator platform: these are account-level
/// broker facts, not this user's slice of them (CLAUDE.md principle #9).
#[component]
fn PositionsPanel(rows: ReadSignal<Vec<PositionRow>>) -> Element {
    let rows = rows();
    rsx! {
        div {
            h2 { class: "mb-2 text-sm font-semibold text-slate-600",
                "Positions — account-wide"
            }
            div { class: "overflow-x-auto rounded-md bg-white shadow-sm",
                table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                    thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                        tr {
                            th { class: "px-4 py-2", "Instrument" }
                            th { class: "px-4 py-2", title: "The quantity a close would act on",
                                "Ledger qty"
                            }
                            th { class: "px-4 py-2", "Broker qty" }
                            th { class: "px-4 py-2", "Live qty" }
                            th { class: "px-4 py-2", "Avg price" }
                        }
                    }
                    tbody { class: "divide-y divide-slate-100",
                        if rows.is_empty() {
                            tr {
                                td { class: "px-4 py-3 text-slate-400", colspan: "5",
                                    "No open positions."
                                }
                            }
                        }
                        for row in rows.iter() {
                            tr { key: "{row.instrument_id}",
                                class: if row.broker_disagrees { "bg-amber-50" } else { "" },
                                td { class: "px-4 py-2 font-mono", "{row.instrument_id}" }
                                td { class: "px-4 py-2 font-mono font-semibold", "{row.ledger_qty}" }
                                td { class: "px-4 py-2 font-mono", "{qty_cell(row.broker_qty.as_deref())}" }
                                td { class: "px-4 py-2 font-mono", "{qty_cell(row.live_qty.as_deref())}" }
                                td { class: "px-4 py-2 font-mono", "{qty_cell(row.avg_price.as_deref())}" }
                            }
                            if let Some(note) = disagreement_note(row.broker_disagrees) {
                                tr { key: "{row.instrument_id}-note",
                                    td { class: "px-4 pb-2 text-xs text-amber-900", colspan: "5",
                                        "{note}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The orders blotter. Rows are keyed on `order_id`, never an index.
#[component]
fn OrdersBlotter(rows: ReadSignal<Vec<BlotterRow>>) -> Element {
    let rows = rows();
    rsx! {
        div {
            h2 { class: "mb-2 text-sm font-semibold text-slate-600",
                "Orders — account-wide, most recent first"
            }
            div { class: "overflow-x-auto rounded-md bg-white shadow-sm",
                table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                    thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                        tr {
                            th { class: "px-4 py-2", "Instrument" }
                            th { class: "px-4 py-2", "Side" }
                            th { class: "px-4 py-2", "Status" }
                            th { class: "px-4 py-2", "Qty" }
                            th { class: "px-4 py-2", "Filled" }
                            th { class: "px-4 py-2", "Avg fill" }
                            th { class: "px-4 py-2", "Order id" }
                        }
                    }
                    tbody { class: "divide-y divide-slate-100",
                        if rows.is_empty() {
                            tr {
                                td { class: "px-4 py-3 text-slate-400", colspan: "7",
                                    "No orders."
                                }
                            }
                        }
                        for row in rows.iter() {
                            tr { key: "{row.order_id}",
                                td { class: "px-4 py-2 font-mono", "{row.instrument_id}" }
                                td { class: "px-4 py-2", "{row.side}" }
                                td { class: "px-4 py-2", "{row.status}" }
                                td { class: "px-4 py-2 font-mono", "{row.qty}" }
                                td { class: "px-4 py-2 font-mono", "{row.filled_qty}" }
                                td { class: "px-4 py-2 font-mono", "{qty_cell(Some(&row.avg_fill_px))}" }
                                td { class: "px-4 py-2 font-mono text-xs text-slate-500", "{row.order_id}" }
                            }
                            if !row.reason.is_empty() {
                                tr { key: "{row.order_id}-reason",
                                    td { class: "px-4 pb-2 text-xs text-red-700", colspan: "7",
                                        // A text node, never dangerous_inner_html.
                                        "{row.reason}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
```

If `blotter_rows.into()` does not typecheck against Dioxus 0.7.9's actual `Memo<T>` → `ReadSignal<T>` conversion, adapt the *call site* to whatever that version provides. Do not change the child components' prop types to a writable `Signal` — `ReadSignal<T>` down is the rule, and a writable signal handed to a child is the thing it exists to prevent.

- [ ] **Step 4: Run the helper tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server trading::tests`
Expected: PASS, 3 tests.

- [ ] **Step 5: Declare the module and add the route**

In `services/web-ui/src/screens/mod.rs`, add the declaration alongside the existing screens (read the file first and match its ordering):

```rust
pub mod trading;
```

In `services/web-ui/src/app.rs`, add the route inside the `RequireAuth` layer:

```rust
#[derive(Clone, Debug, PartialEq, Routable)]
#[rustfmt::skip]
pub enum Route {
    #[route("/login")]
    Login {},
    #[layout(RequireAuth)]
        #[route("/")]
        Leaderboard {},
        #[route("/dashboard")]
        Dashboard {},
        #[route("/trading")]
        Trading {},
}
```

and the import beside the others:

```rust
use crate::screens::trading::Trading;
```

- [ ] **Step 6: Add the nav link**

In `services/web-ui/src/components/mod.rs`, add a third link inside `NavHeader`'s `<nav>`, after the Leaderboard link:

```rust
            Link { to: Route::Trading {}, class: "hover:text-slate-900", "Trading" }
```

- [ ] **Step 7: Build both targets and run the suite**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 8: Document the screen**

In `services/web-ui/README.md`, add to the "Screens" list, after the `/dashboard` bullet:

```markdown
- `/trading` (behind `RequireAuth`) — the read-only order-path panels
  (`src/screens/trading.rs`): an account-wide positions panel and an orders
  blotter. **Read-only** — nothing on this screen places, modifies, cancels,
  or closes an order; the order ticket is SP3 Branch 3 and Close /
  Cancel-open-orders is Branch 4. Seeded from `GET /orders`,
  `GET /positions`, and `GET /positions/ledger` and overlaid with live
  gateway `order.update` / `position.update` frames (`src/trading/`, pure and
  unit-tested).

  The positions panel shows **three** quantities per instrument, because
  three exist and they can disagree: the **ledger** quantity (core-api's
  `GET /positions/ledger`, computed from `oms_orders` — this is the number a
  close would act on), **broker** truth (`GET /positions`, a live Alpaca
  read), and the **live** gateway net (its Redis running total, which has no
  TTL and is never reconciled). A ledger/broker disagreement highlights the
  row and says which number a close would use, rather than picking one
  silently. Every quantity is compared as `Decimal` and displayed as the
  verbatim decimal string.
```

- [ ] **Step 9: Verify in a real browser**

With the local stack running (`just dev`), log in and load `http://localhost:8080/trading` — the Ingress-routed port, not the Tilt pod port-forward at `8081`, which never reaches `/ws` (see the README's "WebSocket routing").

Expected:
- The nav shows a **Trading** link and the screen carries a `READ ONLY` badge.
- The connection badge reads `live` once the socket is open.
- With a position on the books, the positions panel shows a row with the ledger, broker, and live columns populated. With a flat book it reads "No open positions" — and specifically does **not** show a row for an instrument whose net is `0.00`.
- The blotter lists recent orders, newest first, with lowercase sides and statuses (not a mix of `BUY` and `buy`).
- No button on the page mutates anything.

Report what actually rendered, including whether the three position numbers agreed. If the local stack cannot be started, say so plainly rather than claiming the check passed.

- [ ] **Step 10: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/web-ui/src/screens/trading.rs \
        services/web-ui/src/screens/mod.rs \
        services/web-ui/src/app.rs \
        services/web-ui/src/components/mod.rs \
        services/web-ui/README.md
git commit -m "feat(web-ui): read-only /trading positions panel and orders blotter

HTTP seed overlaid with live websocket state. Nothing on this screen
mutates anything -- the ticket is Branch 3, Close/Cancel is Branch 4 --
but the rows are built now so those affordances attach to numbers that are
already right.

Both panels sit behind a use_memo whose output derives PartialEq, so a
quote tick does not re-render them; children take ReadSignal.

Positions show all three quantities (finding I3) with the ledger column --
what close_position actually acts on -- emphasized, and flag a
ledger/broker disagreement instead of silently picking one."
```

---

## Not in this branch

- **The order ticket** — draft state, advisory validation, the `Decimal` geometry recompute, the `time_in_force` derivation (finding I4), the review-then-confirm flow, and `client_order_id` reminting: SP3 **Branch 3**. Branch 1 already landed the CSRF plumbing and the caller-supplied `client_order_id` that branch consumes.
- **Per-row Close and Cancel-open-orders** — SP3 **Branch 4**. Task 8's positions panel is built so the ledger quantity is already the number a Close will act on, but it renders no Close affordance and no mutating call.
- **The admin panic screen** — SP3 **Branch 5**, blocked on finding I9: `/admin/panic` runs `cancel_all` *then* `flatten_all`, and `admin/cancel.rs:44` cancels account-wide including the broker-held bracket/OCO legs that are the only protection for every bot position (CLAUDE.md principle #6). If flatten then partially fails, those positions are naked and the endpoint still returns 200.
- **A general capture tee inside the gateway.** Task 4 captures with an ordinary client on purpose (settled decision 2). A `CAPTURE_PATH`-style tee for `gateway::ws`, if it is ever wanted, is its own slice.
- **Reconciling the gateway's Redis position net** against broker or ledger truth. Branch 2 surfaces the disagreement to the operator; it does not fix the source. The net still has no TTL and is still never reconciled.
- **`lvc:orders` scaling.** The snapshot still rebuilds an unbounded Redis set with N sequential GETs on every subscribe. Task 7 seeds the blotter from `GET /orders` specifically to avoid making it worse.
- **Sharing `QuoteUpdate`** between the gateway and web-ui. The two copies have deliberately different `#[serde(default)]` postures; unifying them changes the shipped quote path for no Branch 2 benefit (recorded in `contracts::ws`'s module doc).

## Risks / open questions

Things this plan could not resolve from the research file, stated so a reviewer is not surprised by them.

1. **The fixture may be thinner than we want.** Whether a real `order.update` or `position.update` can be captured locally depends on whether the full k3d/Tilt stack and a paper order can be driven in one session. Task 4 instructs the implementer to capture whatever is genuinely obtainable, record the gap in `PROVENANCE.md`, and never fabricate a frame. If the capture lands at rung 3 (a real envelope with empty arrays), the golden tests still validate the envelope but the order/position row shapes are unproven against the real wire — **a follow-up capture is required before Branch 4 acts on those frames.**

2. **`Memo<T>` → `ReadSignal<T>` conversion was not verified** against the vendored Dioxus 0.7.9 source. Task 8 uses `.into()` at the call site and tells the implementer to adapt the call site, not the prop types, if that is wrong.

3. **Holding both locks across `snapshot::build` makes the `lvc:orders` cost more visible.** Task 3 trades a snapshot/delta race (silent wrong data) for a bounded stall on subscribe (visible latency). That is the right trade on a single-operator book, but if `lvc:orders` ever grows large the stall becomes the symptom that surfaces first.

4. **`lvc:positions` is only populated going forward.** An existing Redis has positions written but no set members until each instrument's next position update. The snapshot unions the index with the subscribed instruments and order instruments precisely so behavior is never *worse* than today — but a long-flat instrument may not reappear in the snapshot until it trades again. Not fixable without a backfill, which the LVC's regenerable-cache posture does not warrant.

5. **`origin` has no websocket counterpart.** `GET /orders` carries `origin` (`MANUAL`/`BOT`); the WS `order.update` does not. A live-only blotter row therefore has a blank origin. This is a wire gap, not a merge bug; widening `contracts::ws::OrderUpdate` would be an additive proto-to-wire change worth doing in the branch that needs it.

6. **The blotter shows at most the 100 most-recently-updated orders** plus whatever the socket adds. `GET /orders` defaults to 100 (capped at 500) and this branch adds no pagination UI. Adequate for a single-operator book; worth revisiting if the blotter ever needs history.

7. **Multi-replica gateway remains broken**, and Task 3 does not change that. One Kafka consumer group and in-process broadcast fan-out mean a second replica would serve a client that never sees the other replica's events. Ungating the delta arm neither helps nor hurts; recording it here because the `/trading` screen is the first UI that depends on the WS for order state.
