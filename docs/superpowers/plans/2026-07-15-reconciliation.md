# Phase 2 Slice E — Reconciliation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the order-reconciliation job: a periodic Alpaca-REST-truth sweep in `core-api` that emits `RECONCILE`-tagged `BrokerOrderUpdate` synthetics onto `broker.order_updates.v1` (B projects them) and resolves stale `pending` rows in D's `order_submissions`.

**Architecture:** A new pure `reconcile/` module in `core-api` plus one new REST method on D's `TradingClient`. Each sweep fetches `GET /v2/orders?status=all&after=<lookback>`, converts each real order into a `BrokerOrderUpdate` (`source=RECONCILE`, content-addressed `recon:` idempotency key) and produces it — B's existing `oms::consume` projects + dedups. The same fetched list resolves `pending` submission rows to `submitted`/`failed`. Reconcile is spawned as a third env-gated `tokio::spawn` beside B and D, sharing one `Arc<TradingClient>` (one `RateGate`) with D so broker pacing stays global.

**Tech Stack:** Rust, tokio, reqwest (rustls), sqlx (Postgres), rdkafka via `bus`, prost (`contracts::proto::broker`), rust_decimal, serde/serde_json (`raw_value`), chrono (in `marketdata`), metrics.

## Global Constraints

- **Money is never a float.** Decimal strings on the wire; parse via `marketdata::decimal::money_string` (RawValue in → canonical string out); never f64. (CLAUDE.md §4)
- **One interpreter.** E never writes `oms_orders` directly; it emits `BrokerOrderUpdate` and B's `oms::db::process` does all projection. (CLAUDE.md §8, spec)
- **RECONCILE synthetics tagged apart from STREAM.** `source = Source::Reconcile as i32`; idempotency key prefixed `recon:` (never collides with A's `stream:`). (spec)
- **Content-addressed idempotency key** on the broker order's own `updated_at` (not poll time), so re-polling an unchanged order dedups: `recon:<order_ref>:<event>:<updated_at_ns>`. (spec)
- **Global broker pacing.** All outbound broker REST paced by one shared `RateGate` (D's `TradingClient`). (LESSONS; spec §4)
- **No proto change.** `Source::RECONCILE = 2` already exists; `check_proto_additive` passes trivially. Do not mutate any published schema/topic/fixture in place. (CLAUDE.md, spec §5)
- **Env-gated, off by default.** `RECONCILE_ENABLED` (bool, default false) — a restart never auto-arms. (spec, mirrors `SUBMIT_ENABLED`)
- **No secrets in code.** Alpaca creds via `ALPACA_*` env only. (CLAUDE.md)
- **Golden fixtures are REAL captured payloads, never hand-written.** The reconcile golden fixture is a real `GET /v2/orders` response captured from the paper account. (LESSONS §1)
- **Errors:** `thiserror` in library code, `anyhow` at binary edges. `clippy -D warnings` + `cargo fmt --all --check` are the gate — run both before every commit.
- **Conventional commits, NO attribution/Co-Authored-By trailer.** One small commit per step/task.
- **Never `git add -A`/`git add .`** — stage explicit paths only (tracked `.env.example` may hold real secrets).

---

## File Structure

- `crates/marketdata/src/time.rs` *(modify)* — add `unix_ns_to_rfc3339` (symmetric inverse of the existing `rfc3339_to_unix_ns`).
- `services/core-api/src/submit/alpaca.rs` *(modify)* — add `orders_query` (pure) + `list_orders` REST method.
- `services/core-api/src/submit/db.rs` *(modify)* — add `PendingRow` + `pending_submissions` query.
- `services/core-api/src/reconcile/mod.rs` *(create)* — module exports.
- `services/core-api/src/reconcile/convert.rs` *(create)* — `AlpacaOrder`, `rest_status_to_event`, `rest_order_to_update` (pure; the heart).
- `services/core-api/src/reconcile/pending.rs` *(create)* — `PendingResolution`, `resolve_pending` (pure).
- `services/core-api/src/reconcile/config.rs` *(create)* — `ReconcileConfig::from_env`.
- `services/core-api/src/reconcile/sweep.rs` *(create)* — `ReconcileDeps`, `SweepStats`, `reconcile_once`, `run`, watermark filter.
- `services/core-api/src/lib.rs` *(modify)* — `pub mod reconcile;`.
- `services/core-api/src/main.rs` *(modify)* — shared `Arc<TradingClient>` refactor + env-gated reconcile spawn.
- `services/core-api/tests/reconcile_golden.rs` *(create)* — offline golden over a real captured `GET /v2/orders` fixture.
- `services/core-api/tests/fixtures/alpaca_orders.json` *(create, real capture)* + `services/core-api/tests/fixtures/expected_reconcile.json` (frozen) + `services/core-api/tests/fixtures/RECONCILE_PROVENANCE.md`.
- `services/core-api/tests/reconcile_it.rs` *(create)* — gated real-Postgres E→B integration test.
- `services/core-api/tests/submit_db_it.rs` *(modify)* — add a gated `pending_submissions` test.

---

### Task 1: `unix_ns_to_rfc3339` + `TradingClient::list_orders`

**Files:**
- Modify: `crates/marketdata/src/time.rs`
- Modify: `services/core-api/src/submit/alpaca.rs`

**Interfaces:**
- Consumes: `common::rate::RateGate`, existing `TradingClient` auth/pace helpers.
- Produces:
  - `marketdata::time::unix_ns_to_rfc3339(ns: i64) -> String`
  - `core_api::submit::alpaca::orders_query(after_ns: i64, limit: u32) -> Vec<(&'static str, String)>` (pure)
  - `TradingClient::list_orders(&self, after_ns: i64, limit: u32) -> Result<Vec<Box<serde_json::value::RawValue>>, VendorError>`

- [ ] **Step 1: Write the failing test for `unix_ns_to_rfc3339`** — append to the `tests` mod in `crates/marketdata/src/time.rs`:

```rust
    #[test]
    fn unix_ns_to_rfc3339_round_trips_through_rfc3339_to_unix_ns() {
        let ns = 1_704_187_800_123_456_789;
        let s = unix_ns_to_rfc3339(ns);
        assert_eq!(rfc3339_to_unix_ns(&s).unwrap(), ns);
    }
```

- [ ] **Step 2: Run it, verify it fails**

Run: `cargo test -p marketdata unix_ns_to_rfc3339_round_trips`
Expected: FAIL — `cannot find function unix_ns_to_rfc3339`.

- [ ] **Step 3: Implement `unix_ns_to_rfc3339`** in `crates/marketdata/src/time.rs` (after `rfc3339_to_unix_ns`):

```rust
/// Inverse of [`rfc3339_to_unix_ns`]: Unix nanoseconds → RFC3339-Z with
/// nanosecond precision. Used to build the Alpaca `after=` query bound.
pub fn unix_ns_to_rfc3339(ns: i64) -> String {
    use chrono::{DateTime, SecondsFormat, Utc};
    DateTime::<Utc>::from_timestamp_nanos(ns).to_rfc3339_opts(SecondsFormat::Nanos, true)
}
```

- [ ] **Step 4: Run it, verify it passes**

Run: `cargo test -p marketdata unix_ns_to_rfc3339_round_trips`
Expected: PASS.

- [ ] **Step 5: Write the failing test for `orders_query`** — add to the `tests` mod in `services/core-api/src/submit/alpaca.rs`:

```rust
    #[test]
    fn orders_query_requests_all_statuses_ascending() {
        let q = orders_query(1_704_187_800_000_000_000, 500);
        assert!(q.contains(&("status", "all".to_string())));
        assert!(q.contains(&("direction", "asc".to_string())));
        assert!(q.contains(&("limit", "500".to_string())));
        assert!(q.iter().any(|(k, v)| *k == "after" && v.starts_with("2024-01-02T09:30:00")));
    }
```

- [ ] **Step 6: Run it, verify it fails**

Run: `cargo test -p core-api orders_query_requests_all_statuses`
Expected: FAIL — `cannot find function orders_query`.

- [ ] **Step 7: Implement `orders_query` + `list_orders`** in `services/core-api/src/submit/alpaca.rs`. Add `use serde_json::value::RawValue;` to the imports. Add the pure helper above the `impl` block:

```rust
/// Query pairs for `GET /v2/orders`: all statuses, ascending, bounded by
/// `after` (RFC3339-Z from `after_ns`). Pure, so the bound formatting is
/// unit-tested without a network call.
pub fn orders_query(after_ns: i64, limit: u32) -> Vec<(&'static str, String)> {
    vec![
        ("status", "all".to_string()),
        ("direction", "asc".to_string()),
        ("limit", limit.to_string()),
        ("after", marketdata::time::unix_ns_to_rfc3339(after_ns)),
    ]
}
```

Add the method inside `impl TradingClient` (after `place_order`):

```rust
    /// Recent broker orders (all statuses) since `after_ns`, newest-window first.
    /// Returns raw JSON order objects so the low-level client stays ignorant of
    /// reconcile types; `reconcile::convert` parses each. RateGate-paced.
    pub async fn list_orders(
        &self,
        after_ns: i64,
        limit: u32,
    ) -> Result<Vec<Box<RawValue>>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self
            .auth(self.client.get(&url))
            .query(&orders_query(after_ns, limit))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
    }
```

- [ ] **Step 8: Run it, verify it passes**

Run: `cargo test -p core-api orders_query_requests_all_statuses && cargo test -p marketdata unix_ns_to_rfc3339_round_trips`
Expected: PASS both.

- [ ] **Step 9: Lint + commit**

Run: `cargo fmt --all --check && cargo clippy -p marketdata -p core-api --all-targets -- -D warnings`
Expected: clean.

```bash
git add crates/marketdata/src/time.rs services/core-api/src/submit/alpaca.rs
git commit -m "feat: TradingClient.list_orders + unix_ns_to_rfc3339 (phase 2, slice E)"
```

---

### Task 2: `pending_submissions` query

**Files:**
- Modify: `services/core-api/src/submit/db.rs`
- Test: `services/core-api/tests/submit_db_it.rs` (gated, real Postgres)

**Interfaces:**
- Produces:
  - `core_api::submit::db::PendingRow { pub client_order_id: String, pub ts_submitted: i64 }`
  - `core_api::submit::db::pending_submissions(pool: &PgPool) -> Result<Vec<PendingRow>, sqlx::Error>`

- [ ] **Step 1: Write the failing gated test** — append to `services/core-api/tests/submit_db_it.rs`:

```rust
#[tokio::test]
#[ignore]
async fn pending_submissions_returns_only_pending_rows() {
    let pool = pool().await;
    db::write_ahead(&pool, "capy-pending", &req()).await.unwrap();
    db::write_ahead(&pool, "capy-done", &req()).await.unwrap();
    db::mark_submitted(&pool, "capy-done", "b-1", 200).await.unwrap();
    let rows = db::pending_submissions(&pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client_order_id, "capy-pending");
    assert!(rows[0].ts_submitted > 0);
}
```

- [ ] **Step 2: Run it, verify it fails to compile**

Run: `cargo test -p core-api --test submit_db_it -- --ignored pending_submissions_returns_only_pending`
Expected: FAIL — `no function or associated item named pending_submissions`.

- [ ] **Step 3: Implement `PendingRow` + `pending_submissions`** in `services/core-api/src/submit/db.rs` (after `net_position`):

```rust
/// One `pending` intent row awaiting broker confirmation (reconcile, slice E).
pub struct PendingRow {
    pub client_order_id: String,
    pub ts_submitted: i64,
}

/// All submission rows still `pending` — a write-ahead that never reached
/// `mark_submitted` (crash-after-submit). Reconcile resolves each against
/// broker truth to `submitted` or `failed`.
pub async fn pending_submissions(pool: &PgPool) -> Result<Vec<PendingRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT client_order_id, ts_submitted FROM order_submissions WHERE status = 'pending'",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| PendingRow {
            client_order_id: r.get("client_order_id"),
            ts_submitted: r.get("ts_submitted"),
        })
        .collect())
}
```

- [ ] **Step 4: Verify it compiles (offline)**

Run: `cargo test -p core-api --test submit_db_it --no-run`
Expected: compiles clean. (The `#[ignore]` test runs against Postgres in Task 9's environment.)

- [ ] **Step 5: Lint + commit**

Run: `cargo fmt --all --check && cargo clippy -p core-api --all-targets -- -D warnings`
Expected: clean.

```bash
git add services/core-api/src/submit/db.rs services/core-api/tests/submit_db_it.rs
git commit -m "feat: pending_submissions query for reconcile sweep (phase 2, slice E)"
```

---

### Task 3: `reconcile/convert.rs` — REST order → `BrokerOrderUpdate` (the heart)

**Files:**
- Create: `services/core-api/src/reconcile/mod.rs`
- Create: `services/core-api/src/reconcile/convert.rs`
- Modify: `services/core-api/src/lib.rs`

**Interfaces:**
- Consumes: `contracts::proto::broker::{BrokerOrderUpdate, Source}`, `contracts::registry::Registry`, `marketdata::decimal::money_string`, `marketdata::time::rfc3339_to_unix_ns`.
- Produces:
  - `reconcile::convert::rest_status_to_event(status: &str) -> Option<&'static str>`
  - `reconcile::convert::rest_order_to_update(raw: &str, registry: &Registry, ts_recv_ns: i64) -> Result<Option<BrokerOrderUpdate>, serde_json::Error>`

- [ ] **Step 1: Create the module files.** `services/core-api/src/reconcile/mod.rs`:

```rust
//! Slice E — order reconciliation. Fetches broker REST truth and emits
//! `RECONCILE`-tagged `BrokerOrderUpdate` synthetics onto
//! `broker.order_updates.v1`; B's OMS projects + dedups them. Never writes
//! `oms_orders` directly (one interpreter).

pub mod convert;
```

Add to `services/core-api/src/lib.rs` after `pub mod oms;`:

```rust
pub mod reconcile;
```

- [ ] **Step 2: Write the failing tests** — `services/core-api/src/reconcile/convert.rs`, `tests` mod (write these FIRST, above an empty impl):

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use contracts::proto::broker::Source;
    use contracts::registry::Registry;

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    #[test]
    fn maps_known_statuses_and_skips_transient() {
        assert_eq!(rest_status_to_event("filled"), Some("fill"));
        assert_eq!(rest_status_to_event("partially_filled"), Some("partial_fill"));
        assert_eq!(rest_status_to_event("new"), Some("accepted"));
        assert_eq!(rest_status_to_event("accepted"), Some("accepted"));
        assert_eq!(rest_status_to_event("canceled"), Some("canceled"));
        assert_eq!(rest_status_to_event("rejected"), Some("rejected"));
        assert_eq!(rest_status_to_event("expired"), Some("expired"));
        assert_eq!(rest_status_to_event("pending_new"), Some("pending_new"));
        assert_eq!(rest_status_to_event("done_for_day"), None);
        assert_eq!(rest_status_to_event("pending_cancel"), None);
    }

    const FILLED_CRYPTO: &str = r#"{
        "id":"b-btc-1","client_order_id":"capy-1","symbol":"BTCUSD",
        "side":"buy","order_type":"market","order_class":"simple",
        "qty":"0.001","filled_qty":"0.001","filled_avg_price":"64000.5",
        "status":"filled","updated_at":"2026-07-15T10:00:00.5Z"
    }"#;

    #[test]
    fn filled_crypto_becomes_reconcile_update_with_content_addressed_key() {
        let u = rest_order_to_update(FILLED_CRYPTO, &registry(), 42)
            .unwrap()
            .expect("mapped status");
        assert_eq!(u.source, Source::Reconcile as i32);
        assert_eq!(u.event, "fill");
        assert_eq!(u.instrument_id, "BTC-USD.X"); // slashless resolves via registry
        assert_eq!(u.venue_symbol, "BTCUSD");
        assert_eq!(u.filled_qty, "0.001");
        assert_eq!(u.filled_avg_price, "64000.5");
        // key = recon:<client_order_id>:<event>:<updated_at_ns>, not poll time
        let updated_ns = marketdata::time::rfc3339_to_unix_ns("2026-07-15T10:00:00.5Z").unwrap();
        assert_eq!(u.idempotency_key, format!("recon:capy-1:fill:{updated_ns}"));
        assert_eq!(u.ts_event_ns, updated_ns);
    }

    #[test]
    fn re_converting_the_same_order_yields_an_identical_key() {
        let a = rest_order_to_update(FILLED_CRYPTO, &registry(), 1).unwrap().unwrap();
        let b = rest_order_to_update(FILLED_CRYPTO, &registry(), 999).unwrap().unwrap();
        assert_eq!(a.idempotency_key, b.idempotency_key); // ts_recv differs, key stable
    }

    #[test]
    fn unmapped_status_is_skipped() {
        let raw = r#"{"id":"x","client_order_id":"c","symbol":"AAPL","status":"done_for_day","updated_at":"2026-07-15T10:00:00Z"}"#;
        assert!(rest_order_to_update(raw, &registry(), 1).unwrap().is_none());
    }

    #[test]
    fn unknown_symbol_yields_empty_instrument_but_preserves_venue_symbol() {
        let raw = r#"{"id":"x","client_order_id":"c","symbol":"ZZZZ","status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert_eq!(u.instrument_id, "");
        assert_eq!(u.venue_symbol, "ZZZZ");
    }

    #[test]
    fn absent_money_fields_degrade_to_empty() {
        let raw = r#"{"id":"x","client_order_id":"c","symbol":"AAPL","status":"accepted","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert_eq!(u.filled_qty, "");
        assert_eq!(u.limit_px, "");
    }

    #[test]
    fn falls_back_to_broker_id_when_client_order_id_absent() {
        let raw = r#"{"id":"b-9","client_order_id":"","symbol":"AAPL","status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
        let u = rest_order_to_update(raw, &registry(), 1).unwrap().unwrap();
        assert!(u.idempotency_key.starts_with("recon:b-9:fill:"));
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(rest_order_to_update("{not json", &registry(), 1).is_err());
    }
}
```

- [ ] **Step 3: Run tests, verify they fail**

Run: `cargo test -p core-api reconcile::convert`
Expected: FAIL — `rest_status_to_event`/`rest_order_to_update` not found.

- [ ] **Step 4: Implement `convert.rs`** (above the `tests` mod):

```rust
//! Pure conversion of an Alpaca REST order object into a `RECONCILE`-tagged
//! `BrokerOrderUpdate`, mirroring slice A's decoder output field-for-field
//! (same `money_string` / registry / rfc3339 primitives) but sourced from a
//! REST order (a status, not an event) with a `recon:` content-addressed key.

use serde::Deserialize;
use serde_json::value::RawValue;

use contracts::proto::broker::{BrokerOrderUpdate, Source};
use contracts::registry::Registry;
use marketdata::decimal::money_string;
use marketdata::time::rfc3339_to_unix_ns;

const VENUE: &str = "alpaca";

/// The Alpaca REST order object. Lenient (ignores unknown fields) — vendor JSON
/// is untrusted intermediate data, not our strict strategy spec. Money/qty are
/// captured as `RawValue` so they pass through `money_string`, never f64.
#[derive(Deserialize)]
struct AlpacaOrder {
    #[serde(default)]
    id: String,
    #[serde(default)]
    client_order_id: String,
    #[serde(default)]
    symbol: String,
    #[serde(default)]
    side: Option<String>,
    #[serde(default)]
    order_type: Option<String>,
    #[serde(default, rename = "type")]
    type_field: Option<String>,
    #[serde(default)]
    order_class: Option<String>,
    #[serde(default)]
    qty: Option<Box<RawValue>>,
    #[serde(default)]
    filled_qty: Option<Box<RawValue>>,
    #[serde(default)]
    filled_avg_price: Option<Box<RawValue>>,
    #[serde(default)]
    limit_price: Option<Box<RawValue>>,
    #[serde(default)]
    stop_price: Option<Box<RawValue>>,
    #[serde(default)]
    position_qty: Option<Box<RawValue>>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    updated_at: Option<String>,
}

/// Map an Alpaca REST order `status` onto the event vocabulary B's
/// `status_for_event` consumes. Transient/ambiguous statuses return `None` and
/// are skipped this sweep (they settle into a mapped status later). This is E's
/// only interpretation — projection stays entirely in B.
pub fn rest_status_to_event(status: &str) -> Option<&'static str> {
    match status {
        "pending_new" => Some("pending_new"),
        "new" | "accepted" | "held" => Some("accepted"),
        "replaced" => Some("replaced"),
        "partially_filled" => Some("partial_fill"),
        "filled" => Some("fill"),
        "canceled" => Some("canceled"),
        "rejected" | "suspended" => Some("rejected"),
        "expired" => Some("expired"),
        _ => None,
    }
}

/// Parse a raw REST order object and convert it to a `RECONCILE`
/// `BrokerOrderUpdate`. `Ok(None)` when the status is unmapped; `Err` when the
/// JSON is malformed (caller counts + skips). `raw` is preserved verbatim.
pub fn rest_order_to_update(
    raw: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Result<Option<BrokerOrderUpdate>, serde_json::Error> {
    let order: AlpacaOrder = serde_json::from_str(raw)?;
    Ok(build(&order, raw, registry, ts_recv_ns))
}

fn build(
    order: &AlpacaOrder,
    raw: &str,
    registry: &Registry,
    ts_recv_ns: i64,
) -> Option<BrokerOrderUpdate> {
    let event = rest_status_to_event(&order.status)?;

    let venue_symbol = order.symbol.clone();
    let instrument_id = if venue_symbol.is_empty() {
        String::new()
    } else {
        registry
            .resolve(VENUE, &venue_symbol)
            .map(|id| id.to_string())
            .unwrap_or_default()
    };

    // Content-addressed on the broker's own `updated_at`, never poll time, so
    // re-polling an unchanged order yields an identical key (B dedups).
    let ts_event_ns = order
        .updated_at
        .as_deref()
        .and_then(|t| rfc3339_to_unix_ns(t).ok())
        .unwrap_or(ts_recv_ns);

    let order_ref = if !order.client_order_id.is_empty() {
        order.client_order_id.as_str()
    } else if !order.id.is_empty() {
        order.id.as_str()
    } else {
        "unknown"
    };
    let idempotency_key = format!("recon:{order_ref}:{event}:{ts_event_ns}");

    Some(BrokerOrderUpdate {
        event: event.to_string(),
        idempotency_key,
        source: Source::Reconcile as i32,
        broker_order_id: order.id.clone(),
        client_order_id: order.client_order_id.clone(),
        instrument_id,
        venue_symbol,
        side: normalize_token(order.side.as_deref()),
        order_type: normalize_token(order.order_type.as_deref().or(order.type_field.as_deref())),
        order_class: normalize_token(order.order_class.as_deref()),
        qty: money_or_empty(order.qty.as_deref()),
        filled_qty: money_or_empty(order.filled_qty.as_deref()),
        filled_avg_price: money_or_empty(order.filled_avg_price.as_deref()),
        limit_px: money_or_empty(order.limit_price.as_deref()),
        stop_px: money_or_empty(order.stop_price.as_deref()),
        position_qty: money_or_empty(order.position_qty.as_deref()),
        execution_id: String::new(),
        ts_event_ns,
        ts_recv_ns,
        raw: raw.to_string(),
        event_id: String::new(),
        exec_price: String::new(),
        exec_qty: String::new(),
    })
}

/// Canonical decimal string for a raw money/qty scalar, or `""` when absent or
/// unparseable — identical degrade behavior to slice A's decoder.
fn money_or_empty(raw: Option<&RawValue>) -> String {
    raw.and_then(|r| money_string(r).ok()).unwrap_or_default()
}

/// Lower-case an optional enum-ish token, or `""` when absent. No narrowing.
fn normalize_token(value: Option<&str>) -> String {
    value.map(|s| s.to_ascii_lowercase()).unwrap_or_default()
}
```

- [ ] **Step 5: Run tests, verify they pass**

Run: `cargo test -p core-api reconcile::convert`
Expected: PASS (all 8).

- [ ] **Step 6: Lint + commit**

Run: `cargo fmt --all --check && cargo clippy -p core-api --all-targets -- -D warnings`
Expected: clean.

```bash
git add services/core-api/src/reconcile/mod.rs services/core-api/src/reconcile/convert.rs services/core-api/src/lib.rs
git commit -m "feat: reconcile::convert REST order -> RECONCILE BrokerOrderUpdate (phase 2, slice E)"
```

---

### Task 4: `reconcile/pending.rs` — resolve stale pending rows (pure)

**Files:**
- Create: `services/core-api/src/reconcile/pending.rs`
- Modify: `services/core-api/src/reconcile/mod.rs`

**Interfaces:**
- Produces:
  - `reconcile::pending::PendingResolution { Submitted, Failed, Leave }` (derives `Debug, PartialEq, Eq`)
  - `reconcile::pending::resolve_pending(client_order_id: &str, ts_submitted: i64, broker_client_ids: &std::collections::HashSet<String>, grace_ns: i64, now_ns: i64) -> PendingResolution`

- [ ] **Step 1: Add module** to `services/core-api/src/reconcile/mod.rs`:

```rust
pub mod pending;
```

- [ ] **Step 2: Write the failing tests** — `services/core-api/src/reconcile/pending.rs`, `tests` mod:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn ids(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn present_at_broker_is_submitted() {
        let at = ids(&["capy-1"]);
        assert_eq!(
            resolve_pending("capy-1", 0, &at, 30, 1_000),
            PendingResolution::Submitted
        );
    }

    #[test]
    fn absent_and_older_than_grace_is_failed() {
        let at = ids(&[]);
        // now - ts_submitted = 100 >= grace 30
        assert_eq!(
            resolve_pending("capy-1", 0, &at, 30, 100),
            PendingResolution::Failed
        );
    }

    #[test]
    fn absent_but_younger_than_grace_is_left() {
        let at = ids(&[]);
        // now - ts_submitted = 10 < grace 30
        assert_eq!(
            resolve_pending("capy-1", 0, &at, 30, 10),
            PendingResolution::Leave
        );
    }

    #[test]
    fn exactly_at_grace_boundary_is_failed() {
        let at = ids(&[]);
        assert_eq!(
            resolve_pending("capy-1", 0, &at, 30, 30),
            PendingResolution::Failed
        );
    }
}
```

- [ ] **Step 3: Run tests, verify they fail**

Run: `cargo test -p core-api reconcile::pending`
Expected: FAIL — not found.

- [ ] **Step 4: Implement `pending.rs`** (above the `tests` mod):

```rust
//! Resolve stale `pending` submission rows (D's write-ahead) against broker
//! truth: present at the broker ⇒ the submit landed; absent past a grace window
//! ⇒ it never landed. Pure — the sweep supplies broker facts + the clock.

use std::collections::HashSet;

/// What to do with one `pending` `order_submissions` row this sweep.
#[derive(Debug, PartialEq, Eq)]
pub enum PendingResolution {
    /// The order exists at the broker → mark `submitted`.
    Submitted,
    /// Absent and older than the grace window → the submit never landed; `failed`.
    Failed,
    /// Absent but still young → leave it; the broker may still be acking.
    Leave,
}

/// Decide a pending row's fate. `broker_client_ids` are the `client_order_id`s
/// present in this sweep's broker fetch; `grace_ns`/`now_ns`/`ts_submitted` are
/// nanoseconds.
pub fn resolve_pending(
    client_order_id: &str,
    ts_submitted: i64,
    broker_client_ids: &HashSet<String>,
    grace_ns: i64,
    now_ns: i64,
) -> PendingResolution {
    if broker_client_ids.contains(client_order_id) {
        PendingResolution::Submitted
    } else if now_ns - ts_submitted >= grace_ns {
        PendingResolution::Failed
    } else {
        PendingResolution::Leave
    }
}
```

- [ ] **Step 5: Run tests, verify they pass**

Run: `cargo test -p core-api reconcile::pending`
Expected: PASS (all 4).

- [ ] **Step 6: Lint + commit**

Run: `cargo fmt --all --check && cargo clippy -p core-api --all-targets -- -D warnings`
Expected: clean.

```bash
git add services/core-api/src/reconcile/pending.rs services/core-api/src/reconcile/mod.rs
git commit -m "feat: reconcile::pending resolve_pending (phase 2, slice E)"
```

---

### Task 5: `reconcile/config.rs` — env-gated config

**Files:**
- Create: `services/core-api/src/reconcile/config.rs`
- Modify: `services/core-api/src/reconcile/mod.rs`

**Interfaces:**
- Consumes: `common::config::env_parse`.
- Produces:
  - `reconcile::config::ReconcileConfig { interval: Duration, lookback: Duration, pending_grace_ns: i64 }`
  - `ReconcileConfig::from_env() -> anyhow::Result<Option<Self>>` (`None` when `RECONCILE_ENABLED` is not true)

- [ ] **Step 1: Add module** to `services/core-api/src/reconcile/mod.rs`:

```rust
pub mod config;
```

- [ ] **Step 2: Write the failing test** — `services/core-api/src/reconcile/config.rs`, `tests` mod:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_by_default_returns_none() {
        // RECONCILE_ENABLED unset in the test env → None.
        std::env::remove_var("RECONCILE_ENABLED");
        assert!(ReconcileConfig::from_env().unwrap().is_none());
    }

    #[test]
    fn defaults_are_sane() {
        let c = ReconcileConfig {
            interval: std::time::Duration::from_secs(60),
            lookback: std::time::Duration::from_secs(86_400),
            pending_grace_ns: 30 * 1_000_000_000,
        };
        assert_eq!(c.interval.as_secs(), 60);
        assert_eq!(c.lookback.as_secs(), 86_400);
        assert_eq!(c.pending_grace_ns, 30_000_000_000);
    }
}
```

- [ ] **Step 3: Run tests, verify they fail**

Run: `cargo test -p core-api reconcile::config`
Expected: FAIL — `ReconcileConfig` not found.

- [ ] **Step 4: Implement `config.rs`** (above the `tests` mod):

```rust
//! Reconcile-job configuration. Env-gated: off unless `RECONCILE_ENABLED=true`,
//! so a restart never auto-arms the sweep (mirrors `SubmitConfig`). Alpaca creds
//! and pacing come from the shared `TradingClient` built in `main.rs`, not here.

use std::time::Duration;

pub struct ReconcileConfig {
    /// Delay between sweeps.
    pub interval: Duration,
    /// How far back each sweep fetches broker orders (`after`).
    pub lookback: Duration,
    /// A `pending` row absent from the broker for at least this long is `failed`.
    pub pending_grace_ns: i64,
}

impl ReconcileConfig {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if !common::config::env_parse("RECONCILE_ENABLED", false) {
            return Ok(None);
        }
        let grace_secs: i64 = common::config::env_parse("RECONCILE_PENDING_GRACE_SECS", 30i64);
        Ok(Some(Self {
            interval: Duration::from_secs(common::config::env_parse(
                "RECONCILE_INTERVAL_SECS",
                60u64,
            )),
            lookback: Duration::from_secs(common::config::env_parse(
                "RECONCILE_LOOKBACK_SECS",
                86_400u64,
            )),
            pending_grace_ns: grace_secs.saturating_mul(1_000_000_000),
        }))
    }
}
```

- [ ] **Step 5: Run tests, verify they pass**

Run: `cargo test -p core-api reconcile::config`
Expected: PASS.

- [ ] **Step 6: Lint + commit**

Run: `cargo fmt --all --check && cargo clippy -p core-api --all-targets -- -D warnings`
Expected: clean.

```bash
git add services/core-api/src/reconcile/config.rs services/core-api/src/reconcile/mod.rs
git commit -m "feat: reconcile::config env-gated ReconcileConfig (phase 2, slice E)"
```

---

### Task 6: `reconcile/sweep.rs` — orchestration + periodic loop

**Files:**
- Create: `services/core-api/src/reconcile/sweep.rs`
- Modify: `services/core-api/src/reconcile/mod.rs`

**Interfaces:**
- Consumes: `TradingClient::list_orders`, `reconcile::convert::rest_order_to_update`, `reconcile::pending::{resolve_pending, PendingResolution}`, `submit::db::{pending_submissions, mark_submitted, mark_status}`, `bus::Producer::send`, `contracts::registry::Registry`, `common::time::now_unix_ns`.
- Produces:
  - `reconcile::sweep::ReconcileDeps { pool: PgPool, client: Arc<TradingClient>, producer: Arc<bus::Producer>, registry: Arc<Registry>, lookback: Duration, pending_grace_ns: i64 }`
  - `reconcile::sweep::SweepStats { orders_seen, updates_emitted, pending_submitted, pending_failed }` (derives `Debug, Default, PartialEq, Eq`)
  - `reconcile::sweep::keep_update(update_ns: i64, watermark: i64) -> bool` (pure watermark filter)
  - `reconcile::sweep::reconcile_once(deps: &ReconcileDeps, watermark: &mut i64) -> anyhow::Result<SweepStats>`
  - `reconcile::sweep::run(deps: ReconcileDeps, interval: Duration)` (never returns)

**Note on the pending→broker map:** `reconcile_once` builds a `HashMap<String, String>` of `client_order_id → broker_order_id` from the fetched orders. `resolve_pending` uses a derived key-set (`HashSet<String>`); on `Submitted` it looks up the broker id from the map to call `mark_submitted`.

- [ ] **Step 1: Add module** to `services/core-api/src/reconcile/mod.rs`:

```rust
pub mod sweep;
```

- [ ] **Step 2: Write the failing unit test for the watermark filter** — `services/core-api/src/reconcile/sweep.rs`, `tests` mod (the DB-touching orchestration is covered by Task 9's integration test; here we unit-test the one pure helper):

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_updates_newer_than_watermark_only() {
        assert!(keep_update(100, 50));
        assert!(!keep_update(50, 50)); // equal → already seen
        assert!(!keep_update(10, 50));
    }
}
```

- [ ] **Step 3: Run it, verify it fails**

Run: `cargo test -p core-api reconcile::sweep`
Expected: FAIL — `keep_update` not found.

- [ ] **Step 4: Implement `sweep.rs`** (above the `tests` mod):

```rust
//! The reconcile sweep: fetch broker order truth, emit `RECONCILE` synthetics
//! for changed orders (B projects + dedups), and resolve stale `pending`
//! submission rows. Every failure is contained so the periodic loop never dies.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;

use contracts::registry::Registry;

use crate::reconcile::convert::rest_order_to_update;
use crate::reconcile::pending::{resolve_pending, PendingResolution};
use crate::submit::alpaca::TradingClient;
use crate::submit::db as sdb;

/// Max orders fetched per sweep. At manual-trading volume a single page always
/// suffices; a full page is logged (pagination is a documented follow-up).
const LIMIT: u32 = 500;

pub struct ReconcileDeps {
    pub pool: PgPool,
    pub client: Arc<TradingClient>,
    pub producer: Arc<bus::Producer>,
    pub registry: Arc<Registry>,
    pub lookback: Duration,
    pub pending_grace_ns: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SweepStats {
    pub orders_seen: u64,
    pub updates_emitted: u64,
    pub pending_submitted: u64,
    pub pending_failed: u64,
}

/// Keep (emit) an order only if its `updated_at` is strictly newer than the
/// in-memory high-water mark seen this process lifetime. A fresh process starts
/// at 0 and re-emits the full lookback; B dedups either way — this only trims
/// redundant bus traffic within a run.
pub fn keep_update(update_ns: i64, watermark: i64) -> bool {
    update_ns > watermark
}

/// One reconcile pass. Never returns `Err` for per-order problems (those are
/// counted + skipped); only a total-fetch failure propagates so the loop can
/// back off and retry.
pub async fn reconcile_once(
    deps: &ReconcileDeps,
    watermark: &mut i64,
) -> anyhow::Result<SweepStats> {
    let now_ns = common::time::now_unix_ns();
    let after_ns = now_ns - deps.lookback.as_nanos() as i64;

    let orders = deps.client.list_orders(after_ns, LIMIT).await?;
    if orders.len() as u32 == LIMIT {
        metrics::counter!("reconcile_page_truncated_total").increment(1);
        tracing::warn!(limit = LIMIT, "reconcile fetch hit the page limit");
    }

    let mut stats = SweepStats::default();
    let mut broker_ids: HashMap<String, String> = HashMap::new();
    let mut max_seen = *watermark;

    for raw in &orders {
        stats.orders_seen += 1;
        let update = match rest_order_to_update(raw.get(), &deps.registry, now_ns) {
            Ok(Some(u)) => u,
            Ok(None) => {
                metrics::counter!("reconcile_skipped_status_total").increment(1);
                continue;
            }
            Err(err) => {
                metrics::counter!("reconcile_malformed_total").increment(1);
                tracing::warn!(error = %err, "skipping malformed reconcile order");
                continue;
            }
        };

        // Record the client→broker id mapping for the pending sweep regardless of
        // whether we emit (a pending row may match an already-watermarked order).
        if !update.client_order_id.is_empty() {
            broker_ids.insert(update.client_order_id.clone(), update.broker_order_id.clone());
        }
        if update.instrument_id.is_empty() {
            metrics::counter!("reconcile_unknown_instrument_total").increment(1);
        }

        if !keep_update(update.ts_event_ns, *watermark) {
            continue;
        }
        max_seen = max_seen.max(update.ts_event_ns);

        match deps.producer.send(&update).await {
            Ok(()) => {
                stats.updates_emitted += 1;
                metrics::counter!("reconcile_updates_emitted").increment(1);
            }
            Err(err) => {
                metrics::counter!("reconcile_produce_errors_total").increment(1);
                tracing::warn!(error = %err, "reconcile produce failed");
            }
        }
    }
    *watermark = max_seen;

    // Stale-pending sweep against the same fetched truth.
    let present: HashSet<String> = broker_ids.keys().cloned().collect();
    match sdb::pending_submissions(&deps.pool).await {
        Ok(rows) => {
            for row in rows {
                match resolve_pending(
                    &row.client_order_id,
                    row.ts_submitted,
                    &present,
                    deps.pending_grace_ns,
                    now_ns,
                ) {
                    PendingResolution::Submitted => {
                        let broker_id = broker_ids
                            .get(&row.client_order_id)
                            .cloned()
                            .unwrap_or_default();
                        if let Err(err) =
                            sdb::mark_submitted(&deps.pool, &row.client_order_id, &broker_id, 200)
                                .await
                        {
                            tracing::error!(error = %err, "reconcile mark_submitted failed");
                        } else {
                            stats.pending_submitted += 1;
                            metrics::counter!("reconcile_pending_resolved", "outcome" => "submitted")
                                .increment(1);
                        }
                    }
                    PendingResolution::Failed => {
                        if let Err(err) =
                            sdb::mark_status(&deps.pool, &row.client_order_id, "failed", 0).await
                        {
                            tracing::error!(error = %err, "reconcile mark_status(failed) failed");
                        } else {
                            stats.pending_failed += 1;
                            metrics::counter!("reconcile_pending_resolved", "outcome" => "failed")
                                .increment(1);
                        }
                    }
                    PendingResolution::Leave => {}
                }
            }
        }
        Err(err) => tracing::error!(error = %err, "reconcile pending_submissions query failed"),
    }

    metrics::counter!("reconcile_sweeps_total").increment(1);
    metrics::counter!("reconcile_orders_seen").increment(stats.orders_seen);
    Ok(stats)
}

/// Periodic reconcile loop: sweep, then sleep. A failed sweep is logged and
/// retried next interval — the loop never dies. Runs one sweep immediately on
/// start (catches gaps accrued while the process was down).
pub async fn run(deps: ReconcileDeps, interval: Duration) {
    let mut watermark: i64 = 0;
    loop {
        match reconcile_once(&deps, &mut watermark).await {
            Ok(stats) => tracing::info!(?stats, "reconcile sweep complete"),
            Err(err) => {
                metrics::counter!("reconcile_fetch_errors_total").increment(1);
                tracing::error!(error = %err, "reconcile sweep failed; retrying next interval");
            }
        }
        tokio::time::sleep(interval).await;
    }
}
```

- [ ] **Step 5: Run the unit test, verify it passes; verify the crate compiles**

Run: `cargo test -p core-api reconcile::sweep && cargo build -p core-api`
Expected: PASS + clean build. (Confirm `metrics` is a `core-api` dependency; it is already used by `submit`. Match the exact `metrics` macro form already used in `services/core-api/src/submit/` — if this repo's `metrics` version uses `increment_counter!(...)` instead of `counter!(...).increment(...)`, use whichever form the existing `submit` code uses.)

- [ ] **Step 6: Lint + commit**

Run: `cargo fmt --all --check && cargo clippy -p core-api --all-targets -- -D warnings`
Expected: clean.

```bash
git add services/core-api/src/reconcile/sweep.rs services/core-api/src/reconcile/mod.rs
git commit -m "feat: reconcile::sweep reconcile_once + periodic run loop (phase 2, slice E)"
```

---

### Task 7: Wire reconcile into `main.rs` (shared `TradingClient`)

**Files:**
- Modify: `services/core-api/src/main.rs`

**Interfaces:**
- Consumes: `reconcile::config::ReconcileConfig`, `reconcile::sweep::{ReconcileDeps, run}`, existing `SubmitConfig`, `TradingClient`, `Registry`, `bus::Producer`.

**Goal of this refactor:** build ONE `Arc<TradingClient>` shared by D (submit) and E (reconcile) so the `RateGate` (broker pacing) is global; spawn E when `RECONCILE_ENABLED` and the pool is up. Both arms remain independently gated.

- [ ] **Step 1: Rewrite `main.rs`** to the following (preserves D's behavior when reconcile is off; boots E independently when submit is off):

```rust
//! Modular monolith: OMS (B), risk engine (C), submission arm (D),
//! reconciliation (E). The ONLY path to the broker; one shared client-side
//! `RateGate` paces every outbound broker call. Phase 2.

use std::sync::Arc;
use std::time::Duration;

use core_api::oms;
use core_api::reconcile::config::ReconcileConfig;
use core_api::reconcile::sweep::{self, ReconcileDeps};
use core_api::risk::context::RiskLimits;
use core_api::submit::{self, alpaca::TradingClient, config::SubmitConfig, SubmitState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    let pg = oms::db::PgConfig::from_env();
    let pool = match oms::db::connect(&pg).await {
        Ok(pool) => match oms::db::run_migrations(&pool).await {
            Ok(()) => Some(pool),
            Err(err) => {
                tracing::error!(error = %err, "migrations failed; OMS + submission + reconcile disabled");
                None
            }
        },
        Err(err) => {
            tracing::error!(error = %err, "postgres connect failed; OMS + submission + reconcile disabled (health only)");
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

    let submit_cfg = SubmitConfig::from_env()?;
    let reconcile_cfg = ReconcileConfig::from_env()?;

    // One shared broker client (one RateGate) for D and E, built when either arm
    // is enabled and the DB is up. Creds come from SubmitConfig's env (the single
    // source of ALPACA_* + pacing); reconcile reuses it so pacing stays global.
    let extra = match pool {
        Some(pool) if submit_cfg.is_some() || reconcile_cfg.is_some() => {
            let registry = Arc::new(contracts::registry::Registry::load_default()?);
            let producer = Arc::new(bus::Producer::connect(&brokers)?);
            let client = build_client(&submit_cfg);

            // Reconciliation (E).
            if let Some(rc) = reconcile_cfg {
                let deps = ReconcileDeps {
                    pool: pool.clone(),
                    client: client.clone(),
                    producer: producer.clone(),
                    registry: registry.clone(),
                    lookback: rc.lookback,
                    pending_grace_ns: rc.pending_grace_ns,
                };
                let interval = rc.interval;
                tracing::info!("reconciliation ENABLED");
                tokio::spawn(async move { sweep::run(deps, interval).await });
            } else {
                tracing::info!("reconciliation disabled");
            }

            // Submission arm (D).
            match submit_cfg {
                Some(cfg) => {
                    let state = SubmitState {
                        pool,
                        client,
                        producer,
                        registry,
                        limits: RiskLimits {
                            max_notional: cfg.max_notional,
                            max_qty: cfg.max_qty,
                        },
                        max_quote_age_ns: cfg.max_quote_age_ns,
                    };
                    tracing::info!("submission arm ENABLED");
                    submit::router(state)
                }
                None => {
                    tracing::info!("submission arm disabled");
                    axum::Router::new()
                }
            }
        }
        _ => {
            tracing::info!("submission arm + reconciliation disabled");
            axum::Router::new()
        }
    };

    common::run_service("core-api", extra).await
}

/// Build the shared broker client from Alpaca env. When the submission arm is
/// configured its parsed creds/bases/pacing are used; otherwise reconcile-only
/// mode reads the same env directly with matching defaults.
fn build_client(submit_cfg: &Option<SubmitConfig>) -> Arc<TradingClient> {
    match submit_cfg {
        Some(cfg) => Arc::new(TradingClient::new(
            cfg.trading_base.clone(),
            cfg.data_base.clone(),
            cfg.key.clone(),
            cfg.secret.clone(),
            cfg.min_interval,
        )),
        None => Arc::new(TradingClient::new(
            common::config::env_or("ALPACA_TRADING_REST_URL", "https://paper-api.alpaca.markets"),
            common::config::env_or("ALPACA_DATA_REST_URL", "https://data.alpaca.markets"),
            std::env::var("ALPACA_KEY_ID").expect("ALPACA_KEY_ID not set (reconcile enabled)"),
            std::env::var("ALPACA_SECRET_KEY").expect("ALPACA_SECRET_KEY not set (reconcile enabled)"),
            Duration::from_millis(common::config::env_parse("REST_MIN_INTERVAL_MS", 300u64)),
        )),
    }
}
```

> **Implementer note:** `SubmitConfig`'s fields (`trading_base`, `data_base`, `key`, `secret`, `min_interval`) are `pub` (see `services/core-api/src/submit/config.rs`) — `build_client` borrows them by clone so `cfg` remains usable for `SubmitState`. If any field is not `pub`, make it `pub` (additive, no behavior change). The `reconcile-only` `expect` is acceptable at the binary edge (matches `SubmitConfig`'s `.context(...)?` intent that missing creds are a hard misconfiguration).

- [ ] **Step 2: Build + verify wiring compiles**

Run: `cargo build -p core-api`
Expected: clean build.

- [ ] **Step 3: Lint + commit**

Run: `cargo fmt --all --check && cargo clippy -p core-api --all-targets -- -D warnings`
Expected: clean.

```bash
git add services/core-api/src/main.rs
git commit -m "feat: wire reconcile spawn + shared TradingClient in core-api main (phase 2, slice E)"
```

---

### Task 8: Golden test over a REAL captured `GET /v2/orders`

**Files:**
- Create: `services/core-api/tests/fixtures/alpaca_orders.json` (REAL capture)
- Create: `services/core-api/tests/fixtures/RECONCILE_PROVENANCE.md`
- Create: `services/core-api/tests/fixtures/expected_reconcile.json` (frozen, generated)
- Create: `services/core-api/tests/reconcile_golden.rs`

**Interfaces:**
- Consumes: `core_api::reconcile::convert::rest_order_to_update`, `contracts::registry::Registry`, `contracts::proto::broker::BrokerOrderUpdate`.

- [ ] **Step 1: Capture a REAL `GET /v2/orders` response** from the paper account (this places NO orders — the paper account already holds real orders from slice D's smoke). Source creds from `.env` (never echo them):

```bash
set -a; source .env; set +a
curl -s -H "APCA-API-KEY-ID: $ALPACA_KEY_ID" -H "APCA-API-SECRET-KEY: $ALPACA_SECRET_KEY" \
  "https://paper-api.alpaca.markets/v2/orders?status=all&limit=50&direction=asc" \
  -o services/core-api/tests/fixtures/alpaca_orders.json
python3 -c "import json;print(len(json.load(open('services/core-api/tests/fixtures/alpaca_orders.json'))),'orders')"
```

Expected: a JSON array of ≥1 real order objects. If the account has no orders (fresh account), place one throwaway paper order first via raw REST, let it settle, then re-capture. **Do not hand-write the fixture** (LESSONS §1).

- [ ] **Step 2: Write `RECONCILE_PROVENANCE.md`** describing the capture:

```markdown
# Reconcile golden fixture — provenance

`alpaca_orders.json` — a REAL `GET /v2/orders?status=all&limit=50&direction=asc`
response captured live from the Alpaca **paper** account on 2026-07-15 via raw
REST (creds from `.env`, never committed). These are genuine order objects left
by slice D's live smoke (crypto market buys, equity limit+cancel, rejections).

`expected_reconcile.json` — the frozen `BrokerOrderUpdate` batch that
`reconcile::convert::rest_order_to_update` produces from the above, generated
with `GOLDEN_RECONCILE=1`. Mutation-tested to fail on decoder drift. Never
hand-edit; regenerate after a legitimate convert change.
```

- [ ] **Step 3: Write the golden test** — `services/core-api/tests/reconcile_golden.rs` (mirror `oms_golden.rs`'s serializable-mirror pattern; prost types have no `Serialize`):

```rust
//! Offline reconcile golden: convert a REAL captured `GET /v2/orders` response
//! through `reconcile::convert::rest_order_to_update` and assert the produced
//! `BrokerOrderUpdate` batch byte-matches a frozen golden. Ties real broker REST
//! truth to the RECONCILE synthetics it must produce. Fully offline, in CI.
//!
//! Regenerate after a legitimate convert change:
//! `GOLDEN_RECONCILE=1 cargo test -p core-api --test reconcile_golden`

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use contracts::proto::broker::BrokerOrderUpdate;
use contracts::registry::Registry;
use core_api::reconcile::convert::rest_order_to_update;

/// Serializable mirror of `BrokerOrderUpdate` (prost types have no `Serialize`).
/// `raw`/`ts_recv_ns` are omitted — non-deterministic across captures.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct UpdateView {
    event: String,
    idempotency_key: String,
    source: i32,
    broker_order_id: String,
    client_order_id: String,
    instrument_id: String,
    venue_symbol: String,
    side: String,
    order_type: String,
    order_class: String,
    qty: String,
    filled_qty: String,
    filled_avg_price: String,
    limit_px: String,
    stop_px: String,
    ts_event_ns: i64,
}

impl From<BrokerOrderUpdate> for UpdateView {
    fn from(u: BrokerOrderUpdate) -> Self {
        Self {
            event: u.event,
            idempotency_key: u.idempotency_key,
            source: u.source,
            broker_order_id: u.broker_order_id,
            client_order_id: u.client_order_id,
            instrument_id: u.instrument_id,
            venue_symbol: u.venue_symbol,
            side: u.side,
            order_type: u.order_type,
            order_class: u.order_class,
            qty: u.qty,
            filled_qty: u.filled_qty,
            filled_avg_price: u.filled_avg_price,
            limit_px: u.limit_px,
            stop_px: u.stop_px,
            ts_event_ns: u.ts_event_ns,
        }
    }
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn convert_all() -> Vec<UpdateView> {
    let registry = Registry::load_default().expect("load registry");
    let raw = fs::read_to_string(fixture("alpaca_orders.json")).expect("read fixture");
    let orders: Vec<Box<RawValue>> = serde_json::from_str(&raw).expect("parse orders array");
    orders
        .iter()
        .filter_map(|o| rest_order_to_update(o.get(), &registry, 0).expect("convert order"))
        .map(UpdateView::from)
        .collect()
}

#[test]
fn real_orders_convert_to_the_expected_reconcile_updates() {
    let views = convert_all();
    assert!(!views.is_empty(), "no reconcile updates produced from the fixture");
    // Every produced update is a RECONCILE synthetic with a recon: key.
    use contracts::proto::broker::Source;
    assert!(views.iter().all(|v| v.source == Source::Reconcile as i32));
    assert!(views.iter().all(|v| v.idempotency_key.starts_with("recon:")));

    let actual = serde_json::to_string_pretty(&views).expect("serialize");
    let golden = fixture("expected_reconcile.json");
    if std::env::var_os("GOLDEN_RECONCILE").is_some() {
        fs::write(&golden, format!("{actual}\n")).expect("write golden");
        return;
    }
    let expected = fs::read_to_string(&golden).unwrap_or_else(|err| {
        panic!("reading golden {}: {err}; regenerate with GOLDEN_RECONCILE=1", golden.display())
    });
    assert_eq!(
        actual.trim_end(),
        expected.trim_end(),
        "golden mismatch; if convert legitimately changed, regenerate with GOLDEN_RECONCILE=1"
    );
}
```

- [ ] **Step 4: Generate the golden, then verify it passes read-only**

Run:
```bash
GOLDEN_RECONCILE=1 cargo test -p core-api --test reconcile_golden
cargo test -p core-api --test reconcile_golden
```
Expected: first writes `expected_reconcile.json`; second PASSES.

- [ ] **Step 5: Mutation-check the golden can fail.** Temporarily change `recon:` to `xecon:` in `convert.rs`, run `cargo test -p core-api --test reconcile_golden`, confirm it FAILS, then revert.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/tests/reconcile_golden.rs services/core-api/tests/fixtures/alpaca_orders.json services/core-api/tests/fixtures/expected_reconcile.json services/core-api/tests/fixtures/RECONCILE_PROVENANCE.md
git commit -m "test: reconcile golden over real captured GET /v2/orders (phase 2, slice E)"
```

---

### Task 9: DB integration test — E→B gap recovery + pending resolution

**Files:**
- Create: `services/core-api/tests/reconcile_it.rs` (gated `#[ignore]`, real Postgres)

**Interfaces:**
- Consumes: `core_api::reconcile::convert::rest_order_to_update`, `core_api::reconcile::pending::{resolve_pending, PendingResolution}`, `core_api::oms::db::{process, Processed}`, `core_api::submit::db`, `contracts::registry::Registry`.

This test exercises E→B integration WITHOUT live REST: it feeds a real-shaped order through the exact production path — `rest_order_to_update` → `oms::db::process` — and runs the pending sweep against the DB.

- [ ] **Step 1: Write the gated test** — `services/core-api/tests/reconcile_it.rs`:

```rust
//! Postgres-gated reconcile integration: proves E's synthetics project through
//! B and pending rows resolve. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test reconcile_it -- --ignored`.

use std::collections::HashSet;

use contracts::registry::Registry;
use core_api::oms::db::{process, Processed};
use core_api::reconcile::convert::rest_order_to_update;
use core_api::reconcile::pending::{resolve_pending, PendingResolution};
use core_api::risk::request::OrderRequest;
use core_api::submit::db as sdb;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE order_submissions, order_rejections, oms_orders, oms_order_events")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
#[ignore]
async fn reconcile_synthetic_projects_a_lost_fill_into_oms_orders() {
    let pool = pool().await;
    let registry = Registry::load_default().unwrap();

    // A real-shaped filled crypto order the stream "lost" (no oms_orders row yet).
    let raw = r#"{"id":"b-1","client_order_id":"capy-lost","symbol":"BTCUSD",
        "side":"buy","order_type":"market","order_class":"simple",
        "qty":"0.001","filled_qty":"0.001","filled_avg_price":"64000",
        "status":"filled","updated_at":"2026-07-15T10:00:00Z"}"#;
    let update = rest_order_to_update(raw, &registry, 1).unwrap().unwrap();

    // Project via B's real path.
    let out = process(&pool, &update).await.unwrap();
    assert!(matches!(out, Processed::Emit(_)), "first reconcile should emit");

    // Re-processing the identical synthetic dedups (content-addressed key).
    let dup = process(&pool, &update).await.unwrap();
    assert!(matches!(dup, Processed::Duplicate), "second should dedup");

    // oms_orders now reflects the fill.
    let net = sdb::net_position(&pool, "BTC-USD.X").await.unwrap();
    assert_eq!(net.to_string(), "0.001");
}

fn req() -> OrderRequest {
    OrderRequest {
        instrument_id: "BTC-USD.X".into(),
        side: "buy".into(),
        order_type: "market".into(),
        qty: Some("0.001".into()),
        time_in_force: "gtc".into(),
        ..Default::default()
    }
}

#[tokio::test]
#[ignore]
async fn pending_sweep_marks_present_submitted_and_absent_failed() {
    let pool = pool().await;

    // Two pending rows: one present at broker, one not.
    sdb::write_ahead(&pool, "capy-present", &req()).await.unwrap();
    sdb::write_ahead(&pool, "capy-absent", &req()).await.unwrap();

    let present: HashSet<String> = ["capy-present".to_string()].into_iter().collect();
    let rows = sdb::pending_submissions(&pool).await.unwrap();
    assert_eq!(rows.len(), 2);

    // grace 0, now large → absent resolves Failed immediately.
    for row in rows {
        match resolve_pending(&row.client_order_id, row.ts_submitted, &present, 0, i64::MAX) {
            PendingResolution::Submitted => {
                sdb::mark_submitted(&pool, &row.client_order_id, "b-present", 200).await.unwrap();
            }
            PendingResolution::Failed => {
                sdb::mark_status(&pool, &row.client_order_id, "failed", 0).await.unwrap();
            }
            PendingResolution::Leave => {}
        }
    }

    let present_status: String = sqlx::query_scalar(
        "SELECT status FROM order_submissions WHERE client_order_id='capy-present'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let absent_status: String = sqlx::query_scalar(
        "SELECT status FROM order_submissions WHERE client_order_id='capy-absent'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(present_status, "submitted");
    assert_eq!(absent_status, "failed");
}
```

- [ ] **Step 2: Verify it compiles offline**

Run: `cargo test -p core-api --test reconcile_it --no-run`
Expected: compiles clean.

- [ ] **Step 3: Run against a throwaway Postgres**

```bash
docker run -d --rm --name capy-recon-pg -e POSTGRES_USER=trading -e POSTGRES_PASSWORD=trading -e POSTGRES_DB=trading -p 55432:5432 postgres:16
sleep 3
SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading cargo test -p core-api --test reconcile_it -- --ignored
docker stop capy-recon-pg
```
Expected: both tests PASS. (`oms_order_events` must be in the TRUNCATE list — B's ledger.)

- [ ] **Step 4: Lint + commit**

Run: `cargo fmt --all --check && cargo clippy -p core-api --all-targets -- -D warnings`
Expected: clean.

```bash
git add services/core-api/tests/reconcile_it.rs
git commit -m "test: reconcile DB integration — lost-fill recovery + pending sweep (phase 2, slice E)"
```

---

### Task 10: Full gate, live paper smoke, docs, PR

**Files:**
- Modify: `PLAN.md`
- Modify: `memory/phase-2-progress.md` (via the memory workflow)

- [ ] **Step 1: Full offline gate**

Run:
```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/validate_contracts.py
```
Also run the proto-additive check the CI uses (the `just` target or `scripts/` equivalent) — it passes trivially, since slice E makes NO proto change. Expected: all green. Fix anything red before proceeding.

- [ ] **Step 2: Live paper smoke.** Bring up a throwaway Redpanda + Postgres, run feed-handlers (broker stream) + core-api with `RECONCILE_ENABLED=true` (short interval, short grace) using `.env` creds. Then:
  1. Place a real paper order (e.g. small crypto market buy) via raw REST; let it fill.
  2. Simulate a lost stream event: `DELETE FROM oms_orders WHERE ...` the filled order's row (or run with the broker stream disabled so the row never exists).
  3. Wait one reconcile interval; assert the fill re-projects into `oms_orders` (query it) AND a RECONCILE-source update appears on `broker.order_updates.v1` (protoc-decode: `source: 2`).
  4. Pending sweep: `INSERT` a `pending` `order_submissions` row whose `client_order_id` matches the real broker order → next sweep marks it `submitted`; `INSERT` a bogus `pending` row with an old `ts_submitted` → next sweep marks it `failed`.
  5. Clean up: cancel/flatten any open paper order/position; tear down all containers.

  Record exact observations (counts, statuses, decoded `source`). If a bug surfaces, fix it with a dedicated commit and note it (mirrors slice D's smoke-bug fixes).

- [ ] **Step 3: Update `PLAN.md`** — check the slice E box in the phase-2 decomposition and record the smoke result:

```markdown
> - [x] **E — reconciliation**: periodic Alpaca-REST-truth sweep in core-api →
>   RECONCILE-tagged BrokerOrderUpdate synthetics on broker.order_updates.v1
>   (B projects + dedups; content-addressed recon: keys) + stale-pending
>   resolution (order_submissions → submitted/failed). Shared TradingClient
>   (global RateGate) with D; env-gated RECONCILE_ENABLED. Pure convert/pending
>   unit-tested; real-capture golden; DB integration test; full offline gate +
>   live paper smoke PASSED (lost-fill recovered; pending resolved).
>   Branch `phase-2-reconcile` (stacked on D), PR #16.
```

Also update the `- [ ] E–H: not started.` line to `- [ ] F–H: not started.`.

- [ ] **Step 4: Commit docs**

```bash
git add PLAN.md
git commit -m "docs: mark phase 2 slice E (reconciliation) done + smoke result in PLAN.md"
```

- [ ] **Step 5: Update memory** (`memory/phase-2-progress.md`) to SLICE E DONE + smoke result + NEXT = slice F (auth), following the memory file format. Do not `git add` memory (it's outside the repo tree).

- [ ] **Step 6: Push + open PR #16**

```bash
git push -u origin phase-2-reconcile
gh pr create --base phase-2-submission --head phase-2-reconcile \
  --title "Phase 2 slice E: reconciliation" \
  --body "<comprehensive summary: purpose, the RECONCILE-synthetic + content-addressed key design, shared-RateGate refactor, stale-pending resolution, no-proto-change, test plan (unit + golden + DB integration), live smoke results>"
```

Expected: PR opened, stacked on `phase-2-submission`. Post a smoke-results comment with the exact observations.

---

## Self-Review

**Spec coverage:**
- Broad-window REST fetch → Task 1 (`list_orders`) + Task 6 (`reconcile_once`). ✓
- REST-status→B-event mapping → Task 3 (`rest_status_to_event`). ✓
- REST order → RECONCILE `BrokerOrderUpdate`, content-addressed key → Task 3. ✓
- Emit onto `broker.order_updates.v1`, B projects/dedups → Task 6 + Task 9 (integration). ✓
- Stale-pending resolution → Task 2 (`pending_submissions`), Task 4 (`resolve_pending`), Task 6 (sweep), Task 9 (integration). ✓
- Shared `Arc<TradingClient>` / global pacing → Task 7. ✓
- Env-gated spawn → Task 5 + Task 7. ✓
- No proto change → confirmed (Task 10 gate). ✓
- Golden over real capture → Task 8. ✓
- Error handling contained (metrics + skip) → Task 6. ✓
- Live smoke: lost-fill recovery + pending resolution → Task 10. ✓
- Watermark optimization → Task 6 (`keep_update`). ✓

**Placeholder scan:** No TBD/TODO; every code step shows full code; every command has expected output. ✓

**Type consistency:** `rest_order_to_update(raw: &str, registry, ts_recv_ns) -> Result<Option<BrokerOrderUpdate>, serde_json::Error>` used identically in Tasks 3/6/8/9. `resolve_pending(client_order_id, ts_submitted, &HashSet, grace_ns, now_ns) -> PendingResolution` identical in Tasks 4/6/9. `list_orders(after_ns, limit) -> Vec<Box<RawValue>>` identical in Tasks 1/6. `ReconcileDeps`/`SweepStats`/`keep_update` consistent in Tasks 6/7. `pending_submissions -> Vec<PendingRow>` consistent in Tasks 2/6/9. ✓
