# Submission Arm (Phase 2 Slice D) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add the write side of the one order path — an HTTP intake in `core-api` that runs a proposed order through the slice-C risk engine and, only on acceptance, submits it to Alpaca (client-side paced), plus a protective position-close; rejections are recorded to a durable table and an `oms.rejections.v1` topic.

**Architecture:** New `submit/` module tree in `core-api`. Pure units (payload mapping, `min()` sizing, rejection encoding, response parsing) are unit-tested offline; the async Alpaca REST client is `RateGate`-paced and mirrors `feed-handlers/backfill.rs`; the write-ahead `order_submissions` ledger + `order_rejections` audit mirror `oms/db.rs` transactions. Resulting fills flow back through the existing A→B path; D never writes `oms_orders`.

**Tech Stack:** Rust, axum 0.8, reqwest 0.12 (rustls), sqlx 0.8 (Postgres, runtime queries), rust_decimal, prost, serde/serde_json, uuid v4, tokio. Full spec: `docs/superpowers/specs/2026-07-14-submission-arm-design.md`.

## Global Constraints

- **Money is never a float.** Every price/size is a decimal string on the wire and in JSON, parsed to `rust_decimal::Decimal` in code; never `f64` for money math.
- **One order path.** No vendor call happens before `risk::evaluate` returns `Accept`. The Alpaca trading client lives only in `core-api::submit`.
- **Contracts additive-only within v1.** `orders.proto` changes are additive; `scripts/check_proto_additive.py` must stay green. Never mutate an existing field number.
- **Pace outbound broker calls client-side** via `common::rate::RateGate` (paper ≈ 200 req/min).
- **Errors:** `thiserror` in library code, `anyhow` only at the binary edge. Never silently swallow a vendor error.
- **No config constants for business values in code.** Env + overlay values. Technical bounds (timeouts) may be constants with a comment.
- **Instrument ids** come only from the registry (`AAPL.US`, `BTC-USD.X`). The Alpaca submission symbol is `registry.get(id).venues["alpaca"].symbol`.
- **Commits:** conventional, no attribution trailer. Branch `phase-2-submission` (already created, stacked on `phase-2-risk`). Never `git add -A` — stage explicit paths.
- **Gate (full, at the end):** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `python3 scripts/check_proto_additive.py`, `python3 scripts/validate_contracts.py`.

---

### Task 1: Add `RejectionEvent` + `Violation` to the orders proto

**Files:**
- Modify: `contracts/proto/orders.proto` (append two messages after `OrderEvent`)
- Test: `crates/contracts/tests/rejection_event_roundtrip.rs`

**Interfaces:**
- Produces: `contracts::proto::orders::{RejectionEvent, Violation}`. `RejectionEvent { client_order_id: String, instrument_id: String, side: i32, order_type: String, qty: String, notional: String, limit_px: String, violations: Vec<Violation>, ts_ns: i64 }`; `Violation { code: String, message: String }`.

- [ ] **Step 1: Write the failing test**

Create `crates/contracts/tests/rejection_event_roundtrip.rs`:

```rust
use contracts::proto::orders::{RejectionEvent, Violation};
use prost::Message;

#[test]
fn rejection_event_round_trips() {
    let ev = RejectionEvent {
        client_order_id: "capy-abc".into(),
        instrument_id: "AAPL.US".into(),
        side: 1,
        order_type: "market".into(),
        qty: "10".into(),
        notional: String::new(),
        limit_px: String::new(),
        violations: vec![Violation {
            code: "exceeds_notional".into(),
            message: "estimated notional 2000000 exceeds max 1000000".into(),
        }],
        ts_ns: 42,
    };
    let bytes = ev.encode_to_vec();
    let back = RejectionEvent::decode(bytes.as_slice()).expect("decodes");
    assert_eq!(ev, back);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p contracts rejection_event_round_trips`
Expected: FAIL — `RejectionEvent`/`Violation` do not exist (compile error).

- [ ] **Step 3: Append the messages to the proto**

Append to `contracts/proto/orders.proto` after the `OrderEvent` message (reuses the existing `Side` enum; field numbers start fresh per message):

```proto
// One risk-engine rejection reason. `code` is a stable lowercase slug
// (e.g. "exceeds_notional") — downstream keys on it, not the free text.
message Violation {
  string code = 1;
  string message = 2;
}

// Emitted on oms.rejections.v1 when the risk engine rejects a proposed order
// (the order never reaches the broker). Additive-only, like OrderEvent.
message RejectionEvent {
  string client_order_id = 1;  // ours; the id the order would have carried
  string instrument_id = 2;    // canonical id, "" if unknown
  Side side = 3;
  string order_type = 4;
  string qty = 5;              // decimal-as-string, "" if absent
  string notional = 6;         // decimal-as-string, "" if absent
  string limit_px = 7;         // decimal-as-string, "" if absent
  repeated Violation violations = 8;
  int64 ts_ns = 9;
}
```

- [ ] **Step 4: Run test + proto-additive check**

Run: `cargo test -p contracts rejection_event_round_trips` → PASS.
Run: `python3 scripts/check_proto_additive.py && python3 scripts/validate_contracts.py` → both exit 0.

- [ ] **Step 5: Commit**

```bash
git add contracts/proto/orders.proto crates/contracts/tests/rejection_event_roundtrip.rs
git commit -m "feat: add RejectionEvent/Violation to orders proto (phase 2, slice D)"
```

---

### Task 2: `oms.rejections.v1` topic + `BusMessage for RejectionEvent`

**Files:**
- Modify: `crates/bus/src/topics.rs` (add const + `ALL` entry)
- Modify: `crates/bus/src/message.rs` (add impl + assertion)

**Interfaces:**
- Consumes: `contracts::proto::orders::RejectionEvent` (Task 1).
- Produces: `bus::topics::ORDER_REJECTIONS == "oms.rejections.v1"`; `impl BusMessage for RejectionEvent` (partition key = `instrument_id`, fallback `client_order_id`).

- [ ] **Step 1: Write the failing test**

Add to the `tests` module in `crates/bus/src/message.rs`:

```rust
#[test]
fn rejection_event_maps_to_its_topic_and_keys() {
    use contracts::proto::orders::RejectionEvent;
    assert_eq!(RejectionEvent::TOPIC, "oms.rejections.v1");
    let known = RejectionEvent { instrument_id: "AAPL.US".into(), client_order_id: "capy-1".into(), ..Default::default() };
    assert_eq!(known.partition_key(), "AAPL.US");
    let unknown = RejectionEvent { instrument_id: String::new(), client_order_id: "capy-1".into(), ..Default::default() };
    assert_eq!(unknown.partition_key(), "capy-1");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p bus rejection_event_maps_to_its_topic_and_keys`
Expected: FAIL — `ORDER_REJECTIONS`/impl missing (compile error).

- [ ] **Step 3: Add the topic constant**

In `crates/bus/src/topics.rs`, after `BROKER_ORDER_UPDATES`:

```rust
/// Risk-engine rejections (orders that never reached the broker). Payload:
/// `contracts::proto::orders::RejectionEvent`. Produced by the submission arm
/// (sub-project D); a durable audit trail also lives in Postgres.
pub const ORDER_REJECTIONS: &str = "oms.rejections.v1";
```

And add `ORDER_REJECTIONS,` to the `ALL` slice.

- [ ] **Step 4: Add the BusMessage impl**

In `crates/bus/src/message.rs`, change the orders import to `use contracts::proto::orders::{OrderEvent, RejectionEvent};`, then after the `BrokerOrderUpdate` impl:

```rust
// A rejection may carry an empty instrument_id (unknown symbol was itself the
// reason), so fall back to client_order_id to keep one order's events together.
impl BusMessage for RejectionEvent {
    const TOPIC: &'static str = topics::ORDER_REJECTIONS;
    fn partition_key(&self) -> &str {
        if self.instrument_id.is_empty() {
            &self.client_order_id
        } else {
            &self.instrument_id
        }
    }
}
```

- [ ] **Step 5: Run tests + commit**

Run: `cargo test -p bus` → PASS.

```bash
git add crates/bus/src/topics.rs crates/bus/src/message.rs
git commit -m "feat: add oms.rejections.v1 topic + RejectionEvent BusMessage (phase 2, slice D)"
```

---

### Task 3: Migration `0002_submit.sql` — write-ahead + audit tables

**Files:**
- Create: `services/core-api/migrations/0002_submit.sql`

**Interfaces:**
- Produces: tables `order_submissions` (PK `client_order_id`) and `order_rejections` (PK `id`), consumed by Task 8's `submit/db.rs`.

- [ ] **Step 1: Write the migration**

Create `services/core-api/migrations/0002_submit.sql`:

```sql
-- Write-ahead intent ledger: what we ASKED the broker to do. Distinct from
-- oms_orders (broker TRUTH, fed by the A->B stream). The PK is the dedup point
-- BEFORE the vendor call — a duplicate client_order_id never re-submits.
CREATE TABLE IF NOT EXISTS order_submissions (
    client_order_id TEXT PRIMARY KEY,
    instrument_id   TEXT        NOT NULL,
    side            SMALLINT    NOT NULL,
    request         JSONB       NOT NULL,
    broker_order_id TEXT,
    status          TEXT        NOT NULL,  -- pending | submitted | rejected | failed
    http_status     SMALLINT,
    ts_submitted    BIGINT      NOT NULL,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Durable audit of risk rejections (also fanned out on oms.rejections.v1).
CREATE TABLE IF NOT EXISTS order_rejections (
    id              BIGSERIAL   PRIMARY KEY,
    client_order_id TEXT        NOT NULL,
    instrument_id   TEXT        NOT NULL,
    request         JSONB       NOT NULL,
    codes           TEXT[]      NOT NULL,
    messages        JSONB       NOT NULL,
    ts_ns           BIGINT      NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
```

- [ ] **Step 2: Verify it applies (throwaway postgres:16)**

```bash
docker run -d --rm --name capy-submit-mig -e POSTGRES_PASSWORD=trading -e POSTGRES_USER=trading -e POSTGRES_DB=trading -p 55432:5432 postgres:16
sleep 3
PGPASSWORD=trading psql -h localhost -p 55432 -U trading -d trading -f services/core-api/migrations/0001_oms.sql
PGPASSWORD=trading psql -h localhost -p 55432 -U trading -d trading -f services/core-api/migrations/0002_submit.sql
PGPASSWORD=trading psql -h localhost -p 55432 -U trading -d trading -c '\d order_submissions' -c '\d order_rejections'
docker stop capy-submit-mig
```
Expected: both `\d` describe the tables with the columns above.

- [ ] **Step 3: Commit**

```bash
git add services/core-api/migrations/0002_submit.sql
git commit -m "feat: order_submissions + order_rejections migration (phase 2, slice D)"
```

---

### Task 4: `submit/order.rs` — pure OrderRequest → Alpaca payload mapping

**Files:**
- Create: `services/core-api/src/submit/mod.rs` (declare `pub mod order;` — grows over later tasks)
- Create: `services/core-api/src/submit/order.rs`
- Modify: `services/core-api/src/lib.rs` (add `pub mod submit;`)
- Modify: `services/core-api/Cargo.toml` (add `uuid` + `reqwest`; promote `serde_json` to a real dep)
- Modify: root `Cargo.toml` (`[workspace.dependencies]`: add `uuid`)

**Interfaces:**
- Consumes: `crate::risk::request::OrderRequest`, `contracts::registry::{Registry, AssetClass}`.
- Produces: `pub fn build_alpaca_order(req: &OrderRequest, registry: &Registry) -> Result<serde_json::Value, MapError>`; `pub fn new_client_order_id() -> String`. `MapError` (thiserror): `UnknownInstrument(String)`.

- [ ] **Step 1: Add dependencies**

Root `Cargo.toml` `[workspace.dependencies]`:
```toml
uuid = { version = "1", features = ["v4"] }
```
`services/core-api/Cargo.toml`: move `serde_json` from `[dev-dependencies]` to `[dependencies]` and add:
```toml
reqwest = { workspace = true }
uuid = { workspace = true }
```

- [ ] **Step 2: Write the failing tests**

Create `services/core-api/src/submit/order.rs` with the tests first:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::request::OrderRequest;
    use contracts::registry::Registry;

    fn reg() -> Registry { Registry::load_default().unwrap() }

    fn crypto_market() -> OrderRequest {
        OrderRequest {
            instrument_id: "BTC-USD.X".into(), side: "buy".into(),
            order_type: "market".into(), notional: Some("100".into()),
            time_in_force: "gtc".into(), ..Default::default()
        }
    }

    #[test]
    fn crypto_uses_slashed_symbol_and_forces_gtc() {
        let mut req = crypto_market();
        req.time_in_force = "day".into(); // caller lied; crypto must be gtc
        let body = build_alpaca_order(&req, &reg()).unwrap();
        assert_eq!(body["symbol"], "BTC/USD");
        assert_eq!(body["time_in_force"], "gtc");
        assert_eq!(body["notional"], "100");
        assert_eq!(body["side"], "buy");
        assert_eq!(body["type"], "market");
    }

    #[test]
    fn equity_keeps_symbol_and_tif_and_maps_limit() {
        let req = OrderRequest {
            instrument_id: "AAPL.US".into(), side: "sell".into(),
            order_type: "limit".into(), qty: Some("5".into()),
            limit_price: Some("190.25".into()), time_in_force: "day".into(),
            ..Default::default()
        };
        let body = build_alpaca_order(&req, &reg()).unwrap();
        assert_eq!(body["symbol"], "AAPL");
        assert_eq!(body["time_in_force"], "day");
        assert_eq!(body["qty"], "5");
        assert_eq!(body["limit_price"], "190.25");
        assert_eq!(body["type"], "limit");
    }

    #[test]
    fn bracket_class_emits_take_profit_and_stop_loss_legs() {
        let mut req = OrderRequest {
            instrument_id: "AAPL.US".into(), side: "buy".into(),
            order_type: "market".into(), qty: Some("1".into()),
            order_class: "bracket".into(), time_in_force: "day".into(),
            ..Default::default()
        };
        req.take_profit = Some(crate::risk::request::TakeProfit { limit_price: "200".into() });
        req.stop_loss = Some(crate::risk::request::StopLoss { stop_price: "150".into(), limit_price: None });
        let body = build_alpaca_order(&req, &reg()).unwrap();
        assert_eq!(body["order_class"], "bracket");
        assert_eq!(body["take_profit"]["limit_price"], "200");
        assert_eq!(body["stop_loss"]["stop_price"], "150");
        assert!(body["stop_loss"].get("limit_price").is_none()
            || body["stop_loss"]["limit_price"].is_null());
    }

    #[test]
    fn unknown_instrument_is_an_error() {
        let mut req = crypto_market();
        req.instrument_id = "NOPE.US".into();
        assert!(matches!(build_alpaca_order(&req, &reg()), Err(MapError::UnknownInstrument(_))));
    }

    #[test]
    fn new_client_order_id_is_prefixed_and_unique() {
        let a = new_client_order_id();
        let b = new_client_order_id();
        assert!(a.starts_with("capy-"));
        assert_ne!(a, b);
    }
}
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test -p core-api submit::order`
Expected: FAIL — module/functions undefined (compile error).

- [ ] **Step 4: Write the implementation**

Prepend to `services/core-api/src/submit/order.rs` (above the test module):

```rust
//! Pure mapping from a validated `OrderRequest` to the Alpaca `POST /v2/orders`
//! JSON body. Asset-class rules live here: crypto submits the slashed venue
//! symbol and is forced to GTC (DAY is rejected for crypto — LESSONS). No I/O.

use contracts::registry::{AssetClass, Registry};
use serde_json::{json, Map, Value};
use thiserror::Error;

use crate::risk::request::OrderRequest;

#[derive(Debug, Error)]
pub enum MapError {
    #[error("unknown instrument_id {0:?}")]
    UnknownInstrument(String),
}

/// A fresh client order id. `capy-` prefix marks ours in the broker stream.
pub fn new_client_order_id() -> String {
    format!("capy-{}", uuid::Uuid::new_v4())
}

/// Build the Alpaca order body. Assumes `req` already passed risk validation.
pub fn build_alpaca_order(req: &OrderRequest, registry: &Registry) -> Result<Value, MapError> {
    let inst = registry
        .get(&req.instrument_id)
        .ok_or_else(|| MapError::UnknownInstrument(req.instrument_id.clone()))?;
    let alpaca_symbol = inst
        .venues
        .get("alpaca")
        .map(|v| v.symbol.clone())
        .ok_or_else(|| MapError::UnknownInstrument(req.instrument_id.clone()))?;

    // Crypto is always GTC regardless of what the caller asked for.
    let tif = if inst.asset_class == AssetClass::Crypto {
        "gtc"
    } else {
        req.time_in_force.as_str()
    };

    let mut body = Map::new();
    body.insert("symbol".into(), json!(alpaca_symbol));
    body.insert("side".into(), json!(req.side));
    body.insert("type".into(), json!(req.order_type));
    body.insert("time_in_force".into(), json!(tif));
    if let Some(q) = &req.qty {
        body.insert("qty".into(), json!(q));
    }
    if let Some(n) = &req.notional {
        body.insert("notional".into(), json!(n));
    }
    if let Some(lp) = &req.limit_price {
        body.insert("limit_price".into(), json!(lp));
    }
    if let Some(sp) = &req.stop_price {
        body.insert("stop_price".into(), json!(sp));
    }
    if !req.order_class.is_empty() {
        body.insert("order_class".into(), json!(req.order_class));
    }
    if let Some(tp) = &req.take_profit {
        body.insert("take_profit".into(), json!({ "limit_price": tp.limit_price }));
    }
    if let Some(sl) = &req.stop_loss {
        let mut leg = Map::new();
        leg.insert("stop_price".into(), json!(sl.stop_price));
        if let Some(lp) = &sl.limit_price {
            leg.insert("limit_price".into(), json!(lp));
        }
        body.insert("stop_loss".into(), Value::Object(leg));
    }
    Ok(Value::Object(body))
}
```

Create `services/core-api/src/submit/mod.rs` with `pub mod order;`, and add `pub mod submit;` to `services/core-api/src/lib.rs`.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test -p core-api submit::order` → PASS (6 tests).

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/submit/mod.rs services/core-api/src/submit/order.rs services/core-api/src/lib.rs services/core-api/Cargo.toml Cargo.toml Cargo.lock
git commit -m "feat: pure Alpaca order-payload mapping with crypto GTC rules (phase 2, slice D)"
```

---

### Task 5: `submit/close.rs` — pure `min(ledger, available)` sizing

**Files:**
- Create: `services/core-api/src/submit/close.rs`
- Modify: `services/core-api/src/submit/mod.rs` (add `pub mod close;`)

**Interfaces:**
- Produces: `pub fn closeable_qty(ledger_qty: Decimal, qty_available: Decimal) -> Decimal` — `min`, clamped at zero.

- [ ] **Step 1: Write the failing tests + impl**

Create `services/core-api/src/submit/close.rs`:

```rust
//! Pure protective-close sizing. A notional (fee-shaved) buy can leave broker
//! `qty_available` below our ledger qty, so we sell `min(ledger, available)` —
//! never more than the broker says is sellable (LESSONS). No I/O.

use rust_decimal::Decimal;

/// The quantity to submit on a protective close: `min(ledger, available)`,
/// clamped at zero (nothing closeable if either is non-positive).
pub fn closeable_qty(ledger_qty: Decimal, qty_available: Decimal) -> Decimal {
    let m = ledger_qty.min(qty_available);
    if m > Decimal::ZERO { m } else { Decimal::ZERO }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    fn d(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

    #[test]
    fn fee_shave_available_below_ledger_sells_available() {
        assert_eq!(closeable_qty(d("1.0"), d("0.997")), d("0.997"));
    }
    #[test]
    fn ledger_below_available_sells_ledger() {
        assert_eq!(closeable_qty(d("2"), d("5")), d("2"));
    }
    #[test]
    fn zero_available_is_nothing_closeable() {
        assert_eq!(closeable_qty(d("2"), d("0")), Decimal::ZERO);
    }
    #[test]
    fn negative_ledger_is_nothing_closeable() {
        assert_eq!(closeable_qty(d("-1"), d("5")), Decimal::ZERO);
    }
}
```

- [ ] **Step 2: Run tests**

Run: `cargo test -p core-api submit::close` → PASS (4 tests). Add `pub mod close;` to `submit/mod.rs`.

- [ ] **Step 3: Commit**

```bash
git add services/core-api/src/submit/close.rs services/core-api/src/submit/mod.rs
git commit -m "feat: pure protective-close min(ledger,available) sizing (phase 2, slice D)"
```

---

### Task 6: `submit/reject.rs` — Decision → RejectionEvent + wire codes

**Files:**
- Create: `services/core-api/src/submit/reject.rs`
- Modify: `services/core-api/src/submit/mod.rs` (add `pub mod reject;`)

**Interfaces:**
- Consumes: `crate::risk::decision::{Violation, ViolationCode}`, `crate::risk::request::OrderRequest`, `contracts::proto::orders::{RejectionEvent, Violation as PbViolation, Side}`.
- Produces: `pub fn code_str(code: ViolationCode) -> &'static str`; `pub fn build_rejection_event(client_order_id: &str, req: &OrderRequest, violations: &[Violation], ts_ns: i64) -> RejectionEvent`.

- [ ] **Step 1: Write the failing tests**

Create `services/core-api/src/submit/reject.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::decision::{Violation, ViolationCode};
    use crate::risk::request::OrderRequest;

    #[test]
    fn codes_map_to_stable_lowercase_slugs() {
        assert_eq!(code_str(ViolationCode::UnknownInstrument), "unknown_instrument");
        assert_eq!(code_str(ViolationCode::ExceedsNotional), "exceeds_notional");
        assert_eq!(code_str(ViolationCode::UnpricedSize), "unpriced_size");
        assert_eq!(code_str(ViolationCode::BadBracketLeg), "bad_bracket_leg");
    }

    #[test]
    fn builds_event_with_side_and_violations() {
        let req = OrderRequest {
            instrument_id: "AAPL.US".into(), side: "sell".into(),
            order_type: "market".into(), qty: Some("10".into()),
            ..Default::default()
        };
        let vs = vec![Violation { code: ViolationCode::ExceedsQty, message: "too big".into() }];
        let ev = build_rejection_event("capy-1", &req, &vs, 99);
        assert_eq!(ev.client_order_id, "capy-1");
        assert_eq!(ev.instrument_id, "AAPL.US");
        assert_eq!(ev.side, contracts::proto::orders::Side::Sell as i32);
        assert_eq!(ev.qty, "10");
        assert_eq!(ev.ts_ns, 99);
        assert_eq!(ev.violations.len(), 1);
        assert_eq!(ev.violations[0].code, "exceeds_qty");
        assert_eq!(ev.violations[0].message, "too big");
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p core-api submit::reject` → FAIL (undefined).

- [ ] **Step 3: Write the implementation**

Prepend to `services/core-api/src/submit/reject.rs`:

```rust
//! Turn a risk `Decision::Reject` into the `oms.rejections.v1` payload. The
//! `ViolationCode` enum maps to stable lowercase slugs so the wire contract is
//! language-neutral and downstream keys on the slug, not the free text.

use contracts::proto::orders::{RejectionEvent, Side, Violation as PbViolation};

use crate::risk::decision::{Violation, ViolationCode};
use crate::risk::request::OrderRequest;

pub fn code_str(code: ViolationCode) -> &'static str {
    match code {
        ViolationCode::Malformed => "malformed",
        ViolationCode::UnknownInstrument => "unknown_instrument",
        ViolationCode::BadSize => "bad_size",
        ViolationCode::MissingPrice => "missing_price",
        ViolationCode::Marketable => "marketable",
        ViolationCode::StaleQuote => "stale_quote",
        ViolationCode::ExceedsNotional => "exceeds_notional",
        ViolationCode::ExceedsQty => "exceeds_qty",
        ViolationCode::UnpricedSize => "unpriced_size",
        ViolationCode::BadBracketLeg => "bad_bracket_leg",
    }
}

fn side_of(req: &OrderRequest) -> i32 {
    match req.side.as_str() {
        "buy" => Side::Buy as i32,
        "sell" => Side::Sell as i32,
        _ => Side::Unspecified as i32,
    }
}

pub fn build_rejection_event(
    client_order_id: &str,
    req: &OrderRequest,
    violations: &[Violation],
    ts_ns: i64,
) -> RejectionEvent {
    RejectionEvent {
        client_order_id: client_order_id.to_string(),
        instrument_id: req.instrument_id.clone(),
        side: side_of(req),
        order_type: req.order_type.clone(),
        qty: req.qty.clone().unwrap_or_default(),
        notional: req.notional.clone().unwrap_or_default(),
        limit_px: req.limit_price.clone().unwrap_or_default(),
        violations: violations
            .iter()
            .map(|v| PbViolation { code: code_str(v.code).to_string(), message: v.message.clone() })
            .collect(),
        ts_ns,
    }
}
```

Add `pub mod reject;` to `submit/mod.rs`.

- [ ] **Step 4: Run tests + commit**

Run: `cargo test -p core-api submit::reject` → PASS.

```bash
git add services/core-api/src/submit/reject.rs services/core-api/src/submit/mod.rs
git commit -m "feat: rejection-event encoding with stable violation slugs (phase 2, slice D)"
```

---

### Task 7: `submit/context.rs` — parse Alpaca quote/clock → MarketContext

**Files:**
- Create: `services/core-api/src/submit/context.rs`
- Modify: `services/core-api/src/submit/mod.rs` (add `pub mod context;`)

**Interfaces:**
- Consumes: `crate::risk::context::{MarketContext, Touch, RiskLimits}`, `contracts::registry::AssetClass`.
- Produces: `pub fn parse_latest_quote(body: &str) -> Option<Touch>`; `pub fn parse_clock_open(body: &str) -> Option<bool>`; `pub fn build_context(quote: Option<Touch>, asset_class: AssetClass, clock_open: Option<bool>, now_ns: i64, limits: RiskLimits, max_quote_age_ns: i64) -> MarketContext` (crypto ⇒ always open; equity ⇒ clock, default CLOSED when unknown).

- [ ] **Step 1: Write the failing tests**

Create `services/core-api/src/submit/context.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use contracts::registry::AssetClass;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn limits() -> crate::risk::context::RiskLimits {
        crate::risk::context::RiskLimits { max_notional: Decimal::from(1_000_000), max_qty: None }
    }

    #[test]
    fn parses_alpaca_latest_quote() {
        let body = r#"{"symbol":"AAPL","quote":{"bp":190.10,"ap":190.20,"t":"2026-07-14T13:30:00Z"}}"#;
        let t = parse_latest_quote(body).unwrap();
        assert_eq!(t.bid, Decimal::from_str("190.10").unwrap());
        assert_eq!(t.ask, Decimal::from_str("190.20").unwrap());
        assert!(t.ts_ns > 0);
    }

    #[test]
    fn missing_quote_is_none() {
        assert!(parse_latest_quote(r#"{"symbol":"AAPL"}"#).is_none());
        assert!(parse_latest_quote("not json").is_none());
    }

    #[test]
    fn parses_clock_open() {
        assert_eq!(parse_clock_open(r#"{"is_open":true}"#), Some(true));
        assert_eq!(parse_clock_open(r#"{"is_open":false}"#), Some(false));
        assert_eq!(parse_clock_open("nope"), None);
    }

    #[test]
    fn crypto_is_always_open_ignoring_clock() {
        let ctx = build_context(None, AssetClass::Crypto, Some(false), 10, limits(), 1_000);
        assert!(ctx.market_open);
    }

    #[test]
    fn equity_uses_clock_and_defaults_closed_when_unknown() {
        let open = build_context(None, AssetClass::UsEquity, Some(true), 10, limits(), 1_000);
        assert!(open.market_open);
        let unknown = build_context(None, AssetClass::UsEquity, None, 10, limits(), 1_000);
        assert!(!unknown.market_open, "unknown clock must fail closed to closed-market");
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p core-api submit::context` → FAIL (undefined).

- [ ] **Step 3: Write the implementation**

Prepend to `services/core-api/src/submit/context.rs`:

```rust
//! Build the risk engine's `MarketContext` from Alpaca REST responses. Pure
//! parsing (no I/O — the caller fetches the bytes). Crypto is always open;
//! equities follow the clock and fail closed (treated as closed) when the clock
//! is unavailable, so a missing clock never lets a freshness/marketability check
//! run against a stale quote.

use contracts::registry::AssetClass;
use rust_decimal::Decimal;
use serde::Deserialize;
use std::str::FromStr;

use crate::risk::context::{MarketContext, RiskLimits, Touch};

#[derive(Deserialize)]
struct QuoteEnvelope {
    quote: Option<QuoteBody>,
}
#[derive(Deserialize)]
struct QuoteBody {
    bp: Option<f64>,
    ap: Option<f64>,
    t: Option<String>,
}
#[derive(Deserialize)]
struct Clock {
    is_open: Option<bool>,
}

/// Parse Alpaca's latest-quote body into a `Touch`. Prices arrive as JSON
/// numbers; we stringify then parse to `Decimal` (never keep the f64 for
/// arithmetic). Any missing field ⇒ `None` (quote-dependent checks then skip).
pub fn parse_latest_quote(body: &str) -> Option<Touch> {
    let env: QuoteEnvelope = serde_json::from_str(body).ok()?;
    let q = env.quote?;
    let bid = Decimal::from_str(&format!("{}", q.bp?)).ok()?;
    let ask = Decimal::from_str(&format!("{}", q.ap?)).ok()?;
    let ts_ns = q.t.and_then(|s| rfc3339_to_ns(&s)).unwrap_or(0);
    Some(Touch { bid, ask, ts_ns })
}

pub fn parse_clock_open(body: &str) -> Option<bool> {
    serde_json::from_str::<Clock>(body).ok().and_then(|c| c.is_open)
}

fn rfc3339_to_ns(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|dt| dt.timestamp_nanos_opt().unwrap_or(0))
}

/// Assemble the `MarketContext`. Crypto ⇒ always open. Equity ⇒ the clock's
/// `is_open`, defaulting to CLOSED when the clock is unknown.
pub fn build_context(
    quote: Option<Touch>,
    asset_class: AssetClass,
    clock_open: Option<bool>,
    now_ns: i64,
    limits: RiskLimits,
    max_quote_age_ns: i64,
) -> MarketContext {
    let market_open = match asset_class {
        AssetClass::Crypto => true,
        _ => clock_open.unwrap_or(false),
    };
    MarketContext { quote, market_open, now_ns, limits, max_quote_age_ns }
}
```

Add `pub mod context;` to `submit/mod.rs`.

- [ ] **Step 4: Run tests + commit**

Run: `cargo test -p core-api submit::context` → PASS.

```bash
git add services/core-api/src/submit/context.rs services/core-api/src/submit/mod.rs
git commit -m "feat: build MarketContext from Alpaca quote/clock (crypto always-open) (phase 2, slice D)"
```

---

### Task 8: `submit/db.rs` — write-ahead ledger + net-position + rejection record

**Files:**
- Create: `services/core-api/src/submit/db.rs`
- Modify: `services/core-api/src/submit/mod.rs` (add `pub mod db;`)
- Test: `services/core-api/tests/submit_db_it.rs` (Postgres-gated, `#[ignore]`)

**Interfaces:**
- Consumes: `sqlx::PgPool`, `crate::risk::request::OrderRequest`.
- Produces:
  - `pub struct SubmissionRow { pub client_order_id: String, pub status: String, pub broker_order_id: Option<String> }`
  - `pub enum WriteAhead { Inserted, Duplicate(SubmissionRow) }`
  - `pub async fn write_ahead(pool, client_order_id: &str, req: &OrderRequest) -> Result<WriteAhead, sqlx::Error>`
  - `pub async fn mark_submitted(pool, client_order_id: &str, broker_order_id: &str, http_status: i16) -> Result<(), sqlx::Error>`
  - `pub async fn mark_status(pool, client_order_id: &str, status: &str, http_status: i16) -> Result<(), sqlx::Error>`
  - `pub async fn record_rejection(pool, client_order_id: &str, req: &OrderRequest, codes: &[&str], messages: &serde_json::Value, ts_ns: i64) -> Result<(), sqlx::Error>`
  - `pub async fn net_position(pool, instrument_id: &str) -> Result<Decimal, sqlx::Error>`

- [ ] **Step 1: Write the failing integration test**

Create `services/core-api/tests/submit_db_it.rs` (mirrors `oms_db_it.rs`: gated on `SUBMIT_TEST_URL`, `#[ignore]`):

```rust
//! Postgres-gated submission-ledger tests. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test submit_db_it -- --ignored`.

use core_api::risk::request::OrderRequest;
use core_api::submit::db;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE order_submissions, order_rejections, oms_orders")
        .execute(&pool).await.unwrap();
    pool
}

fn req() -> OrderRequest {
    OrderRequest { instrument_id: "AAPL.US".into(), side: "buy".into(),
        order_type: "market".into(), qty: Some("10".into()),
        time_in_force: "day".into(), ..Default::default() }
}

#[tokio::test]
#[ignore]
async fn write_ahead_dedups_a_duplicate_client_order_id() {
    let pool = pool().await;
    let first = db::write_ahead(&pool, "capy-x", &req()).await.unwrap();
    assert!(matches!(first, db::WriteAhead::Inserted));
    let second = db::write_ahead(&pool, "capy-x", &req()).await.unwrap();
    assert!(matches!(second, db::WriteAhead::Duplicate(_)));
}

#[tokio::test]
#[ignore]
async fn record_rejection_persists_codes() {
    let pool = pool().await;
    let msgs = serde_json::json!(["too big"]);
    db::record_rejection(&pool, "capy-r", &req(), &["exceeds_qty"], &msgs, 7).await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM order_rejections WHERE client_order_id='capy-r'")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
#[ignore]
async fn net_position_sums_filled_buys_minus_sells() {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    let pool = pool().await;
    // Two filled orders on AAPL: buy 10, sell 4 → net 6.
    for (oid, side, filled) in [("o1", 1i16, "10"), ("o2", 2i16, "4")] {
        sqlx::query(
            "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
             VALUES ($1,'b','AAPL.US',$2,4,1,'10',$3,0)")
            .bind(oid).bind(side).bind(filled).execute(&pool).await.unwrap();
    }
    let net = db::net_position(&pool, "AAPL.US").await.unwrap();
    assert_eq!(net, Decimal::from_str("6").unwrap());
}
```

(If `oms_orders` columns differ from the bind list above, adjust to match `services/core-api/migrations/0001_oms.sql` — read it before writing this test.)

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p core-api --test submit_db_it`
Expected: FAIL — `core_api::submit::db` symbols undefined (compile error).

- [ ] **Step 3: Write the implementation**

Create `services/core-api/src/submit/db.rs`:

```rust
//! The submission-intent ledger (`order_submissions`) and rejection audit
//! (`order_rejections`), plus the net-position read over B's `oms_orders`. The
//! write-ahead INSERT is the pre-vendor dedup point; `oms_orders` stays B's.

use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

use crate::risk::request::OrderRequest;

pub struct SubmissionRow {
    pub client_order_id: String,
    pub status: String,
    pub broker_order_id: Option<String>,
}

pub enum WriteAhead {
    Inserted,
    Duplicate(SubmissionRow),
}

fn side_code(side: &str) -> i16 {
    match side { "buy" => 1, "sell" => 2, _ => 0 }
}

/// Insert the pending intent row. `ON CONFLICT DO NOTHING`: 0 rows ⇒ this
/// client_order_id was already submitted — load and return the prior row so the
/// caller returns the earlier result instead of re-submitting.
pub async fn write_ahead(
    pool: &PgPool,
    client_order_id: &str,
    req: &OrderRequest,
) -> Result<WriteAhead, sqlx::Error> {
    let request = serde_json::to_value(RequestEcho::from(req)).unwrap_or(serde_json::Value::Null);
    let inserted = sqlx::query(
        "INSERT INTO order_submissions
           (client_order_id, instrument_id, side, request, status, ts_submitted)
         VALUES ($1,$2,$3,$4,'pending', extract(epoch from now())::bigint * 1000000000)
         ON CONFLICT (client_order_id) DO NOTHING",
    )
    .bind(client_order_id)
    .bind(&req.instrument_id)
    .bind(side_code(&req.side))
    .bind(&request)
    .execute(pool)
    .await?;
    if inserted.rows_affected() == 1 {
        return Ok(WriteAhead::Inserted);
    }
    let row = sqlx::query(
        "SELECT client_order_id, status, broker_order_id FROM order_submissions WHERE client_order_id=$1",
    )
    .bind(client_order_id)
    .fetch_one(pool)
    .await?;
    Ok(WriteAhead::Duplicate(SubmissionRow {
        client_order_id: row.get("client_order_id"),
        status: row.get("status"),
        broker_order_id: row.get("broker_order_id"),
    }))
}

pub async fn mark_submitted(
    pool: &PgPool,
    client_order_id: &str,
    broker_order_id: &str,
    http_status: i16,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE order_submissions SET status='submitted', broker_order_id=$2,
                http_status=$3, updated_at=now() WHERE client_order_id=$1",
    )
    .bind(client_order_id)
    .bind(broker_order_id)
    .bind(http_status)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn mark_status(
    pool: &PgPool,
    client_order_id: &str,
    status: &str,
    http_status: i16,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE order_submissions SET status=$2, http_status=$3, updated_at=now()
         WHERE client_order_id=$1",
    )
    .bind(client_order_id)
    .bind(status)
    .bind(http_status)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_rejection(
    pool: &PgPool,
    client_order_id: &str,
    req: &OrderRequest,
    codes: &[&str],
    messages: &serde_json::Value,
    ts_ns: i64,
) -> Result<(), sqlx::Error> {
    let request = serde_json::to_value(RequestEcho::from(req)).unwrap_or(serde_json::Value::Null);
    let codes: Vec<String> = codes.iter().map(|s| s.to_string()).collect();
    sqlx::query(
        "INSERT INTO order_rejections
           (client_order_id, instrument_id, request, codes, messages, ts_ns)
         VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(client_order_id)
    .bind(&req.instrument_id)
    .bind(&request)
    .bind(&codes)
    .bind(messages)
    .bind(ts_ns)
    .execute(pool)
    .await?;
    Ok(())
}

/// Net filled position for an instrument over B's projection: Σ filled buys −
/// Σ filled sells. Side 1 = buy, 2 = sell (mirrors the OMS `Side` codes).
pub async fn net_position(pool: &PgPool, instrument_id: &str) -> Result<Decimal, sqlx::Error> {
    let row = sqlx::query(
        "SELECT COALESCE(SUM(CASE WHEN side=1 THEN filled_qty
                                  WHEN side=2 THEN -filled_qty ELSE 0 END), 0) AS net
         FROM oms_orders WHERE instrument_id=$1",
    )
    .bind(instrument_id)
    .fetch_one(pool)
    .await?;
    Ok(row.get::<Decimal, _>("net"))
}

#[derive(serde::Serialize)]
struct RequestEcho<'a> {
    instrument_id: &'a str,
    side: &'a str,
    order_type: &'a str,
    order_class: &'a str,
    qty: &'a Option<String>,
    notional: &'a Option<String>,
    limit_price: &'a Option<String>,
    stop_price: &'a Option<String>,
    time_in_force: &'a str,
}

impl<'a> From<&'a OrderRequest> for RequestEcho<'a> {
    fn from(r: &'a OrderRequest) -> Self {
        Self {
            instrument_id: &r.instrument_id,
            side: &r.side,
            order_type: &r.order_type,
            order_class: &r.order_class,
            qty: &r.qty,
            notional: &r.notional,
            limit_price: &r.limit_price,
            stop_price: &r.stop_price,
            time_in_force: &r.time_in_force,
        }
    }
}
```

Add `pub mod db;` to `submit/mod.rs`.

- [ ] **Step 4: Verify compile + gated tests pass against a throwaway Postgres**

Run: `cargo test -p core-api --test submit_db_it` → compiles, tests skipped (not `--ignored`).
Then, with a throwaway `postgres:16` on 55432 (as in Task 3):
```bash
SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
  cargo test -p core-api --test submit_db_it -- --ignored
```
Expected: 3 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/submit/db.rs services/core-api/src/submit/mod.rs services/core-api/tests/submit_db_it.rs
git commit -m "feat: submission write-ahead ledger + net-position + rejection record (phase 2, slice D)"
```

---

### Task 9: `submit/alpaca.rs` — RateGate-paced trading REST client

**Files:**
- Create: `services/core-api/src/submit/alpaca.rs`
- Modify: `services/core-api/src/submit/mod.rs` (add `pub mod alpaca;`)

**Interfaces:**
- Consumes: `common::rate::RateGate`, `reqwest::Client`, `serde_json::Value`, `contracts::registry::AssetClass`, `crate::submit::context::parse_clock_open`.
- Produces: `pub struct PlacedOrder { pub broker_order_id: String }`; `pub struct TradingClient` with `pub fn new(trading_base, data_base, key, secret, min_interval) -> Self` and async `place_order(&self, body: &Value) -> Result<PlacedOrder, VendorError>`, `latest_quote(&self, alpaca_symbol: &str, asset_class: AssetClass) -> Result<Option<String>, VendorError>`, `clock_open(&self) -> Result<Option<bool>, VendorError>`, `position_qty_available(&self, alpaca_symbol: &str) -> Result<Decimal, VendorError>`. Pure helper `pub fn quote_url(data_base, alpaca_symbol, asset_class) -> String`. `VendorError` (thiserror): `Http`, `Status(u16, String)`, `Parse(String)`.

- [ ] **Step 1: Write the failing unit test (pure URL builder)**

Create `services/core-api/src/submit/alpaca.rs` with the test module first:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use contracts::registry::AssetClass;

    #[test]
    fn equity_quote_url_uses_stocks_endpoint() {
        let u = quote_url("https://data.alpaca.markets", "AAPL", AssetClass::UsEquity);
        assert_eq!(u, "https://data.alpaca.markets/v2/stocks/AAPL/quotes/latest");
    }

    #[test]
    fn crypto_quote_url_uses_crypto_endpoint_and_encodes_slash() {
        let u = quote_url("https://data.alpaca.markets", "BTC/USD", AssetClass::Crypto);
        assert!(u.contains("/v1beta3/crypto/us/latest/quotes?symbols=BTC%2FUSD"), "url was {u}");
    }
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p core-api submit::alpaca` → FAIL (undefined).

- [ ] **Step 3: Write the implementation**

Prepend to `services/core-api/src/submit/alpaca.rs` (async I/O mirrors `feed-handlers/src/backfill.rs`: `RateGate` before each call, `APCA-*` headers, non-2xx → error, decode at the boundary):

```rust
//! The Alpaca trading REST client — the ONLY place `core-api` calls the broker.
//! Every outbound call is `RateGate`-paced (paper ≈ 200 req/min; an SDK
//! 429-retry hang is worse than waiting for a slot). Mirrors the auth/pacing of
//! `feed-handlers::backfill`.

use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use std::str::FromStr;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::Mutex;

use common::rate::RateGate;
use contracts::registry::AssetClass;

#[derive(Debug, Error)]
pub enum VendorError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("alpaca returned {0}: {1}")]
    Status(u16, String),
    #[error("parse error: {0}")]
    Parse(String),
}

pub struct PlacedOrder {
    pub broker_order_id: String,
}

pub struct TradingClient {
    client: reqwest::Client,
    trading_base: String,
    data_base: String,
    key: String,
    secret: String,
    gate: Mutex<RateGate>,
}

/// Alpaca's latest-quote URL. Equities: `/v2/stocks/{sym}/quotes/latest`.
/// Crypto: `/v1beta3/crypto/us/latest/quotes?symbols={sym}` (slash encoded).
pub fn quote_url(data_base: &str, alpaca_symbol: &str, asset_class: AssetClass) -> String {
    let base = data_base.trim_end_matches('/');
    match asset_class {
        AssetClass::Crypto => format!(
            "{base}/v1beta3/crypto/us/latest/quotes?symbols={}",
            alpaca_symbol.replace('/', "%2F")
        ),
        _ => format!("{base}/v2/stocks/{alpaca_symbol}/quotes/latest"),
    }
}

impl TradingClient {
    pub fn new(
        trading_base: String,
        data_base: String,
        key: String,
        secret: String,
        min_interval: Duration,
    ) -> Self {
        Self {
            client: reqwest::Client::new(),
            trading_base,
            data_base,
            key,
            secret,
            gate: Mutex::new(RateGate::new(min_interval)),
        }
    }

    async fn pace(&self) {
        self.gate.lock().await.wait().await;
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        rb.header("APCA-API-KEY-ID", &self.key)
            .header("APCA-API-SECRET-KEY", &self.secret)
    }

    pub async fn place_order(&self, body: &Value) -> Result<PlacedOrder, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self.auth(self.client.post(&url)).json(body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        #[derive(Deserialize)]
        struct Placed { id: String }
        let placed: Placed = serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
        Ok(PlacedOrder { broker_order_id: placed.id })
    }

    /// Returns the raw quote body for `context::parse_latest_quote`, or `None`
    /// on a 404. Crypto responses wrap quotes under `quotes.{sym}`; we reshape
    /// to the same `{"quote":{...}}` the parser expects.
    pub async fn latest_quote(
        &self,
        alpaca_symbol: &str,
        asset_class: AssetClass,
    ) -> Result<Option<String>, VendorError> {
        self.pace().await;
        let url = quote_url(&self.data_base, alpaca_symbol, asset_class);
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        if asset_class == AssetClass::Crypto {
            let v: Value = serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
            let inner = v.get("quotes").and_then(|q| q.get(alpaca_symbol)).cloned();
            return Ok(inner.map(|q| serde_json::json!({ "quote": q }).to_string()));
        }
        Ok(Some(text))
    }

    pub async fn clock_open(&self) -> Result<Option<bool>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/clock", self.trading_base.trim_end_matches('/'));
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        Ok(crate::submit::context::parse_clock_open(&text))
    }

    /// `qty_available` for a held position; a 404 (no position) ⇒ zero.
    pub async fn position_qty_available(&self, alpaca_symbol: &str) -> Result<Decimal, VendorError> {
        self.pace().await;
        let url = format!(
            "{}/v2/positions/{}",
            self.trading_base.trim_end_matches('/'),
            alpaca_symbol.replace('/', "%2F")
        );
        let resp = self.auth(self.client.get(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status.as_u16() == 404 {
            return Ok(Decimal::ZERO);
        }
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        #[derive(Deserialize)]
        struct Pos { qty_available: Option<String> }
        let pos: Pos = serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))?;
        match pos.qty_available {
            Some(q) => Decimal::from_str(&q).map_err(|e| VendorError::Parse(e.to_string())),
            None => Ok(Decimal::ZERO),
        }
    }
}
```

Add `pub mod alpaca;` to `submit/mod.rs`.

- [ ] **Step 4: Run tests + clippy**

Run: `cargo test -p core-api submit::alpaca` → PASS (2 tests).
Run: `cargo clippy -p core-api --all-targets -- -D warnings` → clean.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/submit/alpaca.rs services/core-api/src/submit/mod.rs
git commit -m "feat: RateGate-paced Alpaca trading REST client (phase 2, slice D)"
```

---

### Task 10: `submit/http.rs` — axum handlers wiring risk → submit

**Files:**
- Create: `services/core-api/src/submit/http.rs`
- Modify: `services/core-api/src/submit/mod.rs` (add `pub mod http;` + `pub use http::{router, SubmitState};`)

**Interfaces:**
- Consumes: everything above — `order::{build_alpaca_order,new_client_order_id}`, `context::{build_context,parse_latest_quote}`, `alpaca::TradingClient`, `db::*`, `reject::*`, `close::closeable_qty`, `risk::validate::evaluate`, `bus::Producer`, `Registry`, `common::time::now_unix_ns`.
- Produces: `pub struct SubmitState { pub pool: sqlx::PgPool, pub client: Arc<TradingClient>, pub producer: Arc<Producer>, pub registry: Arc<Registry>, pub limits: RiskLimits, pub max_quote_age_ns: i64 }` (derives Clone) and `pub fn router(state: SubmitState) -> axum::Router`.
- Routes: `POST /orders`, `POST /positions/{instrument_id}/close`.

- [ ] **Step 1: Write the implementation**

Create `services/core-api/src/submit/http.rs`:

```rust
//! The order-intake HTTP surface: the write side of the one order path. Each
//! handler sources a MarketContext (inline Alpaca REST), runs the pure risk
//! engine, and only on Accept places the order (paced). Rejections are recorded
//! to the audit table AND fanned out on oms.rejections.v1. Auth is stubbed here
//! — slice F adds MFA/CSRF in front of these routes.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use rust_decimal::Decimal;
use serde_json::json;

use bus::Producer;
use contracts::registry::{AssetClass, Registry};

use crate::risk::context::{MarketContext, RiskLimits};
use crate::risk::decision::Decision;
use crate::risk::request::OrderRequest;
use crate::risk::validate::evaluate;
use crate::submit::{alpaca::TradingClient, close, context, db, order, reject};

#[derive(Clone)]
pub struct SubmitState {
    pub pool: sqlx::PgPool,
    pub client: Arc<TradingClient>,
    pub producer: Arc<Producer>,
    pub registry: Arc<Registry>,
    pub limits: RiskLimits,
    pub max_quote_age_ns: i64,
}

pub fn router(state: SubmitState) -> Router {
    Router::new()
        .route("/orders", post(place))
        .route("/positions/{instrument_id}/close", post(close_position))
        .with_state(state)
}

async fn place(State(st): State<SubmitState>, Json(req): Json<OrderRequest>) -> axum::response::Response {
    submit_order(&st, req, None).await
}

async fn close_position(
    State(st): State<SubmitState>,
    Path(instrument_id): Path<String>,
) -> axum::response::Response {
    let ledger = match db::net_position(&st.pool, &instrument_id).await {
        Ok(n) => n,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("net_position: {e}")),
    };
    let Some(inst) = st.registry.get(&instrument_id) else {
        return err(StatusCode::NOT_FOUND, format!("unknown instrument {instrument_id}"));
    };
    let asset_class = inst.asset_class;
    let Some(alpaca_symbol) = inst.venues.get("alpaca").map(|v| v.symbol.clone()) else {
        return err(StatusCode::NOT_FOUND, format!("no alpaca venue for {instrument_id}"));
    };
    let avail = match st.client.position_qty_available(&alpaca_symbol).await {
        Ok(a) => a,
        Err(e) => return err(StatusCode::BAD_GATEWAY, format!("position: {e}")),
    };
    let sell_qty = close::closeable_qty(ledger, avail);
    if sell_qty <= Decimal::ZERO {
        return err(StatusCode::CONFLICT, "nothing closeable".into());
    }
    let tif = if asset_class == AssetClass::Crypto { "gtc" } else { "day" };
    let close_req = OrderRequest {
        instrument_id: instrument_id.clone(),
        side: "sell".into(),
        order_type: "market".into(),
        qty: Some(sell_qty.to_string()),
        time_in_force: tif.into(),
        ..Default::default()
    };
    submit_order(&st, close_req, None).await
}

/// Shared place path: write-ahead → context → risk → submit.
async fn submit_order(
    st: &SubmitState,
    req: OrderRequest,
    supplied_id: Option<String>,
) -> axum::response::Response {
    let client_order_id = supplied_id.unwrap_or_else(order::new_client_order_id);

    match db::write_ahead(&st.pool, &client_order_id, &req).await {
        Ok(db::WriteAhead::Inserted) => {}
        Ok(db::WriteAhead::Duplicate(prior)) => {
            return (
                StatusCode::OK,
                Json(json!({ "client_order_id": prior.client_order_id, "status": prior.status,
                             "broker_order_id": prior.broker_order_id, "duplicate": true })),
            ).into_response();
        }
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("write_ahead: {e}")),
    }

    let ctx = build_market_context(st, &req).await;
    let now_ns = common::time::now_unix_ns();

    match evaluate(&req, &ctx, &st.registry) {
        Decision::Accept => {}
        Decision::Reject(violations) => {
            let codes: Vec<&str> = violations.iter().map(|v| reject::code_str(v.code)).collect();
            let messages = json!(violations.iter().map(|v| v.message.clone()).collect::<Vec<_>>());
            let _ = db::record_rejection(&st.pool, &client_order_id, &req, &codes, &messages, now_ns).await;
            let ev = reject::build_rejection_event(&client_order_id, &req, &violations, now_ns);
            if let Err(e) = st.producer.send(&ev).await {
                tracing::warn!(error = %e, "failed to fan out rejection");
            }
            let _ = db::mark_status(&st.pool, &client_order_id, "rejected", 422).await;
            metrics::counter!("submit_rejections_total").increment(1);
            let body = json!({ "client_order_id": client_order_id, "status": "rejected",
                "violations": violations.iter().map(|v| json!({"code": reject::code_str(v.code), "message": v.message})).collect::<Vec<_>>() });
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
        }
    }

    let mut body = match order::build_alpaca_order(&req, &st.registry) {
        Ok(b) => b,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("map: {e}")),
    };
    body.as_object_mut().unwrap().insert("client_order_id".into(), json!(client_order_id));

    match st.client.place_order(&body).await {
        Ok(placed) => {
            let _ = db::mark_submitted(&st.pool, &client_order_id, &placed.broker_order_id, 202).await;
            metrics::counter!("submit_orders_total").increment(1);
            (
                StatusCode::ACCEPTED,
                Json(json!({ "client_order_id": client_order_id, "broker_order_id": placed.broker_order_id, "status": "submitted" })),
            ).into_response()
        }
        Err(e) => {
            let _ = db::mark_status(&st.pool, &client_order_id, "failed", 502).await;
            metrics::counter!("submit_vendor_errors_total").increment(1);
            err(StatusCode::BAD_GATEWAY, format!("place_order: {e}"))
        }
    }
}

/// Build the MarketContext from inline REST. A quote-fetch error degrades to
/// no-quote (risk still enforces size caps); it must never block the order.
async fn build_market_context(st: &SubmitState, req: &OrderRequest) -> MarketContext {
    let inst = st.registry.get(&req.instrument_id);
    let asset_class = inst.map(|i| i.asset_class).unwrap_or(AssetClass::UsEquity);
    let alpaca_symbol = inst.and_then(|i| i.venues.get("alpaca").map(|v| v.symbol.clone()));

    let quote = match &alpaca_symbol {
        Some(sym) => match st.client.latest_quote(sym, asset_class).await {
            Ok(Some(body)) => context::parse_latest_quote(&body),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(error = %e, "latest_quote failed; degrading to no-quote");
                None
            }
        },
        None => None,
    };
    let clock_open = if asset_class == AssetClass::Crypto {
        Some(true)
    } else {
        st.client.clock_open().await.unwrap_or(None)
    };
    context::build_context(
        quote,
        asset_class,
        clock_open,
        common::time::now_unix_ns(),
        st.limits.clone(),
        st.max_quote_age_ns,
    )
}

fn err(code: StatusCode, msg: String) -> axum::response::Response {
    (code, Json(json!({ "error": msg }))).into_response()
}
```

Add `pub mod http;` and `pub use http::{router, SubmitState};` to `submit/mod.rs`.

- [ ] **Step 2: Compile + clippy**

Run: `cargo clippy -p core-api --all-targets -- -D warnings` → clean. (No unit test here — exercised by the live smoke in Task 12.)

- [ ] **Step 3: Commit**

```bash
git add services/core-api/src/submit/http.rs services/core-api/src/submit/mod.rs
git commit -m "feat: order-intake + close HTTP handlers (risk-gated submission) (phase 2, slice D)"
```

---

### Task 11: Wire the router into `main.rs`, env-gated by `SUBMIT_ENABLED`

**Files:**
- Create: `services/core-api/src/submit/config.rs`
- Modify: `services/core-api/src/submit/mod.rs` (add `pub mod config;`)
- Modify: `services/core-api/src/main.rs`

**Interfaces:**
- Produces: `SubmitConfig::from_env() -> anyhow::Result<Option<SubmitConfig>>` (Ok(None) when `SUBMIT_ENABLED` != true); fields `trading_base, data_base, key, secret, min_interval, max_notional, max_qty, max_quote_age_ns`.

- [ ] **Step 1: Write `submit/config.rs`**

```rust
//! Submission-arm configuration. Env-gated: the write path is OFF unless
//! `SUBMIT_ENABLED=true`, so a restarted service never auto-arms broker writes
//! (mirrors feed-handlers `BROKER_STREAM_ENABLED`). No secrets in code.

use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use rust_decimal::Decimal;

pub struct SubmitConfig {
    pub trading_base: String,
    pub data_base: String,
    pub key: String,
    pub secret: String,
    pub min_interval: Duration,
    pub max_notional: Decimal,
    pub max_qty: Option<Decimal>,
    pub max_quote_age_ns: i64,
}

impl SubmitConfig {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !common::config::env_parse("SUBMIT_ENABLED", false) {
            return Ok(None);
        }
        let max_qty = std::env::var("SUBMIT_MAX_QTY")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| Decimal::from_str(&s))
            .transpose()
            .context("SUBMIT_MAX_QTY not a decimal")?;
        Ok(Some(Self {
            trading_base: common::config::env_or("ALPACA_TRADING_REST_URL", "https://paper-api.alpaca.markets"),
            data_base: common::config::env_or("ALPACA_DATA_REST_URL", "https://data.alpaca.markets"),
            key: std::env::var("ALPACA_KEY_ID").context("ALPACA_KEY_ID not set")?,
            secret: std::env::var("ALPACA_SECRET_KEY").context("ALPACA_SECRET_KEY not set")?,
            min_interval: Duration::from_millis(common::config::env_parse("REST_MIN_INTERVAL_MS", 300u64)),
            max_notional: Decimal::from_str(&common::config::env_or("SUBMIT_MAX_NOTIONAL", "25000"))
                .context("SUBMIT_MAX_NOTIONAL not a decimal")?,
            max_qty,
            max_quote_age_ns: common::config::env_parse("SUBMIT_MAX_QUOTE_AGE_NS", 5_000_000_000i64),
        }))
    }
}
```

Add `pub mod config;` to `submit/mod.rs`.

- [ ] **Step 2: Rewrite `main.rs` to build state + merge the router**

Replace `services/core-api/src/main.rs` with:

```rust
//! Modular monolith: OMS (B), risk engine (C), submission arm (D). The ONLY
//! path to the broker; client-side rate pacing; broker-side brackets. Phase 2.

use std::sync::Arc;

use core_api::oms;
use core_api::risk::context::RiskLimits;
use core_api::submit::{self, alpaca::TradingClient, config::SubmitConfig, SubmitState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    let pg = oms::db::PgConfig::from_env();
    let pool = match oms::db::connect(&pg).await {
        Ok(pool) => match oms::db::run_migrations(&pool).await {
            Ok(()) => Some(pool),
            Err(err) => {
                tracing::error!(error = %err, "migrations failed; OMS + submission disabled");
                None
            }
        },
        Err(err) => {
            tracing::error!(error = %err, "postgres connect failed; OMS + submission disabled (health only)");
            None
        }
    };

    // OMS consume loop (B).
    if let Some(pool) = pool.clone() {
        let brokers = brokers.clone();
        tokio::spawn(async move {
            if let Err(err) = oms::consume::run(brokers, pool).await {
                tracing::error!(error = %err, "OMS consume loop exited");
            }
        });
    }

    // Submission arm (D) — only when enabled, creds present, and DB up.
    let extra = match (pool, SubmitConfig::from_env()?) {
        (Some(pool), Some(cfg)) => {
            let registry = Arc::new(contracts::registry::Registry::load_default()?);
            let client = Arc::new(TradingClient::new(
                cfg.trading_base, cfg.data_base, cfg.key, cfg.secret, cfg.min_interval,
            ));
            let producer = Arc::new(bus::Producer::connect(&brokers)?);
            let state = SubmitState {
                pool,
                client,
                producer,
                registry,
                limits: RiskLimits { max_notional: cfg.max_notional, max_qty: cfg.max_qty },
                max_quote_age_ns: cfg.max_quote_age_ns,
            };
            tracing::info!("submission arm ENABLED");
            submit::router(state)
        }
        _ => {
            tracing::info!("submission arm disabled");
            axum::Router::new()
        }
    };

    common::run_service("core-api", extra).await
}
```

(`common::run_service` calls `telemetry::init()` internally, so the previous standalone `telemetry::init()` is dropped here — matching feed-handlers/consolidator.)

- [ ] **Step 3: Compile + clippy + unit run**

Run: `cargo clippy -p core-api --all-targets -- -D warnings` → clean.
Run: `cargo test -p core-api` → all unit tests pass (submit_db_it stays skipped without `--ignored`).

- [ ] **Step 4: Commit**

```bash
git add services/core-api/src/main.rs services/core-api/src/submit/config.rs services/core-api/src/submit/mod.rs
git commit -m "feat: mount submission router in core-api, env-gated SUBMIT_ENABLED (phase 2, slice D)"
```

---

### Task 12: Full gate, live paper smoke, PLAN.md + memory

**Files:**
- Modify: `PLAN.md` (check the slice-D box)
- Modify: memory `phase-2-progress.md`

- [ ] **Step 1: Full offline gate**

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/check_proto_additive.py
python3 scripts/validate_contracts.py
```
Expected: all green.

- [ ] **Step 2: Live paper smoke (real orders — careful; clean up after)**

Bring up Redpanda + Postgres (throwaway recipe), run `feed-handlers` (`BROKER_STREAM_ENABLED=true`) and `core-api` (`SUBMIT_ENABLED=true`) with `.env` creds (MCP creds are 401 — use `.env`). Then:

a. **Resting crypto limit** (well below market so it rests, not fills):
```bash
curl -sS -X POST localhost:8080/orders -H 'content-type: application/json' \
  -d '{"instrument_id":"BTC-USD.X","side":"buy","order_type":"limit","qty":"0.001","limit_price":"20000","time_in_force":"gtc"}'
```
Expected: `202 { client_order_id, broker_order_id, status:"submitted" }`. Confirm a `broker.order_updates.v1` message + an `orders.OrderEvent` on `oms.order_events.v1` (protoc-verified, as in A/B), and an `order_submissions` row `status='submitted'`.

b. **Oversized order → 422 + DLQ**:
```bash
curl -sS -X POST localhost:8080/orders -H 'content-type: application/json' \
  -d '{"instrument_id":"BTC-USD.X","side":"buy","order_type":"market","notional":"999999999","time_in_force":"gtc"}'
```
Expected: `422` with `exceeds_notional`; a row in `order_rejections`; a `RejectionEvent` on `oms.rejections.v1`.

c. **Close** (after a small crypto buy fills):
```bash
curl -sS -X POST localhost:8080/positions/BTC-USD.X/close
```
Expected: `202` selling `min(ledger, qty_available)`; the close order appears on the bus.

d. **Clean up**: cancel the resting order + flatten the paper position (via `.env` REST or the Alpaca dashboard). Record smoke results (client_order_ids, event bytes) in the PR description.

- [ ] **Step 3: Update PLAN.md**

In the Phase 2 seeds block, change the D line to checked:
```markdown
> - [x] **D — submission arm**: order-intake HTTP (`POST /orders`,
>   `POST /positions/{id}/close`) → risk (C) → paced Alpaca submit; crypto GTC;
>   protective close `min(ledger, qty_available)`; rejection DLQ (table +
>   `oms.rejections.v1`); write-ahead intent ledger. Branch `phase-2-submission`.
```

- [ ] **Step 4: Commit + update memory**

```bash
git add PLAN.md
git commit -m "docs: mark phase 2 slice D (submission arm) done in PLAN.md"
```
Update `memory/phase-2-progress.md`: mark D done, note the live-smoke result, next = E (reconciliation).

- [ ] **Step 5: Push + open PR (stacked on `phase-2-risk`) + rust-reviewer**

```bash
git push -u origin phase-2-submission
gh pr create --base phase-2-risk --head phase-2-submission \
  --title "Phase 2 slice D: submission arm" --body "<summary + smoke results>"
```
Then dispatch the rust-reviewer agent over the diff; address all HIGH/CRITICAL findings before considering the slice done.

---

## Self-Review

**Spec coverage:**
- Inline Alpaca REST context → Tasks 7 (parse), 9 (fetch), 10 (assemble). ✓
- Place + close ops → Task 10. ✓
- RateGate pacing → Task 9 (`pace()` before every call). ✓
- Crypto GTC / always-open / slashed symbol → Tasks 4, 7, 9. ✓
- Rejection DLQ (table + topic) → Tasks 1, 2, 6, 8, 10. ✓
- Write-ahead intent ledger + idempotency → Tasks 3, 8, 10. ✓
- `min(ledger, qty_available)`, ledger from `oms_orders` → Tasks 5, 8, 10. ✓
- Money-never-float, vendor-error surfacing, env-gating → Tasks 4/7/9 (decimal), 10 (502), 11 (SUBMIT_ENABLED). ✓
- Testing (unit / DB-gated / live smoke) + full gate → Tasks 4–9 unit, 8 DB, 12 smoke+gate. ✓

**Placeholder scan:** no TBD/TODO/"add error handling"; every code step carries complete code. ✓

**Type consistency:** `build_alpaca_order`/`new_client_order_id` (T4) → T10; `closeable_qty` (T5) → T10; `code_str`/`build_rejection_event` (T6) → T10; `parse_latest_quote`/`parse_clock_open`/`build_context` (T7) → T9/T10; `TradingClient` methods (T9) → T10; `db::{write_ahead,mark_submitted,mark_status,record_rejection,net_position}` + `WriteAhead`/`SubmissionRow` (T8) → T10; `SubmitState`/`router` (T10) → T11; `SubmitConfig::from_env` (T11) → `main.rs`. All names align. ✓
