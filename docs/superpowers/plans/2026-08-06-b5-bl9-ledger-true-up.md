# B5-BL9 Ledger True-Up Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Correct `net_position` for the crypto fee Alpaca shaves in kind, using the broker's own `CFEE` activity record as the source of truth, and make that fee land as a real cost in FIFO attribution.

**Architecture:** A new `position_adjustments` table, keyed by the broker's stable activity id, records signed quantity corrections ingested from `GET /v2/account/activities?activity_types=CFEE`. The two functions in `submit/db.rs` that derive `net_position` fold that table into their sum, which corrects all five consumers atomically. `leaderboard::fetch_fills` unions the same rows in as `FillSource::FeeInKind` fills priced at zero, so the fee realizes as a cost against whoever opened the lot. A residual check compares the corrected ledger against broker positions and logs any remaining divergence loudly.

**Tech Stack:** Rust, tokio, sqlx, Postgres, `rust_decimal`, `reqwest`, `serde`, `tracing`, `metrics`.

**Spec:** `docs/superpowers/specs/2026-08-06-b5-bl9-ledger-true-up-design.md`

## Global Constraints

- **Money is never a float.** `rust_decimal::Decimal` in code, decimal strings on the wire. Never `f64`.
- **One order path.** This work never places an order. It records corrections and reports divergence; it never auto-corrects an unexplained gap.
- **Reconcile never writes `oms_orders` directly** (`reconcile/mod.rs`). Writing `position_adjustments` is fine — it is a different table and not the order ledger.
- **Instrument ids come only from `contracts/registry/instruments.yaml`.** Alpaca activity `symbol` is **slashless** (`BTCUSD`); resolve through `Registry`, never by string surgery.
- **Errors:** `thiserror` in library crates, `anyhow` only at binary edges. Existing `Result<_, sqlx::Error>` signatures in `submit/db.rs` must not change shape.
- **Lint gate:** `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` must both pass.
- **Do not check `cargo fmt` through a pipe.** `cargo fmt --all --check | tail` reports the exit code of `tail`, not of fmt. Run it bare.
- **Never mutate a published schema, topic payload, or golden fixture in place.**
- **Migrations are append-only.** New file `0012_...sql`; never edit `0001`–`0011`.
- **Conventional commits**, one small commit per task.

---

## File Structure

| File | Responsibility |
|---|---|
| `services/core-api/migrations/0012_position_adjustments.sql` | Create the table. New file. |
| `services/core-api/src/submit/adjustments.rs` | **New.** The `PositionAdjustment` type, its `kind` discriminator, insert and read helpers. One responsibility: persistence of adjustments. |
| `services/core-api/src/submit/alpaca.rs` | Add `list_activities`. Modify only. |
| `services/core-api/src/reconcile/activities.rs` | **New.** Pure CFEE-row → `PositionAdjustment` conversion. No I/O, so it is unit-testable without a broker or a database. |
| `services/core-api/src/reconcile/sweep.rs` | Wire the ingestion pass and the residual check into the existing loop. Modify only. |
| `services/core-api/src/submit/db.rs` | Fold adjustments into the two net-position queries. Modify only. |
| `services/core-api/src/leaderboard/fifo.rs` | Add `FillSource::FeeInKind`. Modify only. |
| `services/core-api/src/leaderboard.rs` | Union adjustments into `fetch_fills`. Modify only. |
| `services/core-api/tests/adjustments_db_it.rs` | **New.** Real-Postgres tests for the table and the net-position change. |

Conversion is deliberately split from I/O (`reconcile/activities.rs` vs `sweep.rs`) for the reason the repo keeps re-learning: the interesting logic — which CFEE leg to keep, how the symbol resolves, what the sign means — is exactly the part that is invisible to an integration test that happens to pass.

---

### Task 1: The `position_adjustments` table and its persistence module

**Files:**
- Create: `services/core-api/migrations/0012_position_adjustments.sql`
- Create: `services/core-api/src/submit/adjustments.rs`
- Modify: `services/core-api/src/submit/mod.rs`
- Test: `services/core-api/tests/adjustments_db_it.rs`

**Interfaces:**
- Consumes: nothing (first task).
- Produces:
  - `pub const KIND_CRYPTO_FEE_IN_KIND: i16 = 1;`
  - `pub struct PositionAdjustment { pub broker_activity_id: String, pub instrument_id: String, pub qty_delta: Decimal, pub price: Decimal, pub kind: i16, pub ts_ns: i64 }`
  - `pub async fn insert_adjustment(pool: &PgPool, a: &PositionAdjustment) -> Result<bool, sqlx::Error>` — `Ok(true)` if inserted, `Ok(false)` if the id already existed.
  - `pub async fn adjustments_for(pool: &PgPool, instrument_id: &str) -> Result<Vec<PositionAdjustment>, sqlx::Error>`

- [ ] **Step 1: Write the migration**

Create `services/core-api/migrations/0012_position_adjustments.sql`:

```sql
-- B5-BL9: our ledger diverges from broker truth on every fee-shaved crypto
-- fill, and the difference never clears.
--
-- Alpaca charges the crypto taker fee IN KIND on the buy: the order reports one
-- filled_qty and a smaller quantity actually becomes available. Measured
-- against paper 2026-08-06 -- buy 0.0002 / sell 0.0001995, buy 0.000306621 /
-- sell 0.000305854, buy 0.0005 / sell 0.00049875: exactly 0.25%, every time.
-- Both legs land in oms_orders at their broker-reported filled_qty, so a
-- complete round trip leaves +0.0000005 behind permanently. net_position is
-- derived from those rows, and it feeds order sizing, the panic sweep and the
-- risk gate.
--
-- The correction is NOT inferred. Alpaca emits it as a first-class CFEE
-- activity carrying the signed in-kind quantity, the fill price, the (slashless)
-- symbol and a stable id. So fee dust is identified BY NAME, not by magnitude
-- -- there is no tolerance gate, and therefore nothing can hide under one.
-- Whatever still diverges after every CFEE row is applied is a genuine
-- ledger-vs-broker disagreement, which is the case worth being loud about.
--
-- broker_activity_id is the PRIMARY KEY on purpose. Alpaca activity ids are
-- stable across pagination and re-reads, so re-ingestion is a no-op by
-- CONSTRAINT rather than by care. This repo has shipped idempotency that
-- depended on care and it has not gone well.
--
-- kind is a discriminator from the start so a later adjustment source (a manual
-- correction, another venue's fee model) is distinguishable without a migration.
CREATE TABLE IF NOT EXISTS position_adjustments (
    broker_activity_id TEXT        PRIMARY KEY,
    instrument_id      TEXT        NOT NULL,
    qty_delta          NUMERIC     NOT NULL,
    price              NUMERIC     NOT NULL,
    kind               SMALLINT    NOT NULL,
    ts_ns              BIGINT      NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS position_adjustments_instrument_idx
    ON position_adjustments (instrument_id);
```

- [ ] **Step 2: Write the failing DB test**

Create `services/core-api/tests/adjustments_db_it.rs`. Follow the existing harness in `services/core-api/tests/submit_db_it.rs` — read it first and reuse its pool/setup helper verbatim rather than inventing a second one.

```rust
mod common_db; // reuse the same helper submit_db_it.rs uses

use core_api::submit::adjustments::{
    adjustments_for, insert_adjustment, PositionAdjustment, KIND_CRYPTO_FEE_IN_KIND,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn sample(id: &str) -> PositionAdjustment {
    PositionAdjustment {
        broker_activity_id: id.to_string(),
        instrument_id: "BTC-USD.X".to_string(),
        qty_delta: d("-0.0000005"),
        price: d("63994.48"),
        kind: KIND_CRYPTO_FEE_IN_KIND,
        ts_ns: 1_785_903_690_064_828_000,
    }
}

#[tokio::test]
async fn insert_is_idempotent_on_broker_activity_id() {
    let pool = common_db::pool().await;
    common_db::truncate(&pool, "position_adjustments").await;

    let a = sample("20260805000000000::d317e6f6");
    assert!(insert_adjustment(&pool, &a).await.unwrap(), "first insert writes");
    assert!(
        !insert_adjustment(&pool, &a).await.unwrap(),
        "re-ingesting the same activity id must be a no-op, not a duplicate row"
    );

    let rows = adjustments_for(&pool, "BTC-USD.X").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].qty_delta, d("-0.0000005"));
    assert_eq!(rows[0].price, d("63994.48"));
    assert_eq!(rows[0].kind, KIND_CRYPTO_FEE_IN_KIND);
}

#[tokio::test]
async fn adjustments_are_scoped_to_their_instrument() {
    let pool = common_db::pool().await;
    common_db::truncate(&pool, "position_adjustments").await;

    insert_adjustment(&pool, &sample("a1")).await.unwrap();
    let mut eth = sample("a2");
    eth.instrument_id = "ETH-USD.X".to_string();
    insert_adjustment(&pool, &eth).await.unwrap();

    assert_eq!(adjustments_for(&pool, "BTC-USD.X").await.unwrap().len(), 1);
    assert_eq!(adjustments_for(&pool, "ETH-USD.X").await.unwrap().len(), 1);
    assert_eq!(adjustments_for(&pool, "SOL-USD.X").await.unwrap().len(), 0);
}
```

- [ ] **Step 3: Run the test to verify it fails**

Run: `cargo test -p core-api --test adjustments_db_it`
Expected: FAIL to compile — `core_api::submit::adjustments` does not exist.

- [ ] **Step 4: Write the module**

Create `services/core-api/src/submit/adjustments.rs`:

```rust
//! Position adjustments: signed quantity corrections that reconcile our ledger
//! to broker truth.
//!
//! `net_position` is derived from `oms_orders`' broker-reported `filled_qty`.
//! Alpaca shaves its crypto taker fee IN KIND on the buy, so the reported fill
//! is larger than what becomes available and the difference accrues forever.
//! Alpaca also reports that shave explicitly, as a `CFEE` activity — so this
//! table records a correction the broker NAMED, never one we inferred from a
//! magnitude threshold.
//!
//! Kept out of `oms_orders` deliberately: that table is the record of what the
//! broker said filled, and an adjustment is visibly not an order.

use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

/// Alpaca's in-kind crypto transaction fee (`CFEE`, "Coin Pair Transaction Fee
/// (Non USD)"). Discriminator values are persisted — never renumber one.
pub const KIND_CRYPTO_FEE_IN_KIND: i16 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionAdjustment {
    /// Alpaca's activity id. The primary key: stable across pagination and
    /// re-reads, which is what makes re-ingestion idempotent by construction.
    pub broker_activity_id: String,
    pub instrument_id: String,
    /// Signed, in the instrument's own units. Negative reduces the position.
    pub qty_delta: Decimal,
    /// The fill price the fee was assessed against. Recorded for the audit
    /// trail; FIFO deliberately does NOT price the correction at this value
    /// (see `leaderboard::fetch_fills`).
    pub price: Decimal,
    pub kind: i16,
    pub ts_ns: i64,
}

/// Insert one adjustment. `Ok(false)` means this activity id was already
/// recorded — the normal, expected outcome of a re-read, not an error.
pub async fn insert_adjustment(
    pool: &PgPool,
    a: &PositionAdjustment,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO position_adjustments
             (broker_activity_id, instrument_id, qty_delta, price, kind, ts_ns)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (broker_activity_id) DO NOTHING",
    )
    .bind(&a.broker_activity_id)
    .bind(&a.instrument_id)
    .bind(a.qty_delta)
    .bind(a.price)
    .bind(a.kind)
    .bind(a.ts_ns)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Every adjustment for one instrument, oldest first.
pub async fn adjustments_for(
    pool: &PgPool,
    instrument_id: &str,
) -> Result<Vec<PositionAdjustment>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT broker_activity_id, instrument_id, qty_delta, price, kind, ts_ns
         FROM position_adjustments
         WHERE instrument_id = $1
         ORDER BY ts_ns, broker_activity_id",
    )
    .bind(instrument_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| PositionAdjustment {
            broker_activity_id: r.get("broker_activity_id"),
            instrument_id: r.get("instrument_id"),
            qty_delta: r.get("qty_delta"),
            price: r.get("price"),
            kind: r.get("kind"),
            ts_ns: r.get("ts_ns"),
        })
        .collect())
}
```

Add `pub mod adjustments;` to `services/core-api/src/submit/mod.rs` alongside the existing module declarations.

- [ ] **Step 5: Run the test to verify it passes**

Run: `cargo test -p core-api --test adjustments_db_it`
Expected: PASS, 2 tests.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/migrations/0012_position_adjustments.sql \
        services/core-api/src/submit/adjustments.rs \
        services/core-api/src/submit/mod.rs \
        services/core-api/tests/adjustments_db_it.rs
git commit -m "feat(core-api): record position adjustments keyed by broker activity id (B5-BL9)"
```

---

### Task 2: Parse CFEE activities into adjustments (pure)

**Files:**
- Create: `services/core-api/src/reconcile/activities.rs`
- Modify: `services/core-api/src/reconcile/mod.rs`

**Interfaces:**
- Consumes: `PositionAdjustment`, `KIND_CRYPTO_FEE_IN_KIND` from Task 1.
- Produces: `pub fn cfee_to_adjustment(raw: &serde_json::value::RawValue, registry: &Registry) -> Result<Option<PositionAdjustment>, String>` — `Ok(None)` means "correctly skipped" (cash leg, zero qty); `Err` means "malformed or unresolvable, count and log it". Also `pub fn activity_id(raw: &str) -> Option<String>`.

- [ ] **Step 1: Write the failing tests**

Create `services/core-api/src/reconcile/activities.rs` with the test module only for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn reg() -> Registry {
        Registry::load_default().expect("registry loads")
    }

    fn raw(s: &str) -> Box<serde_json::value::RawValue> {
        serde_json::value::RawValue::from_string(s.to_string()).unwrap()
    }

    /// The in-kind leg: this is the whole point. Note the SLASHLESS symbol.
    #[test]
    fn in_kind_leg_becomes_a_negative_adjustment_with_the_canonical_id() {
        let j = r#"{"id":"20260805000000000::d317e6f6","activity_type":"CFEE",
            "description":"Coin Pair Transaction Fee (Non USD)","symbol":"BTCUSD",
            "qty":"-0.0000005","price":"63994.48","net_amount":"0",
            "created_at":"2026-08-05T04:21:30.064828Z"}"#;
        let a = cfee_to_adjustment(&raw(j), &reg()).unwrap().expect("kept");
        assert_eq!(a.broker_activity_id, "20260805000000000::d317e6f6");
        assert_eq!(a.instrument_id, "BTC-USD.X", "slashless must resolve via registry");
        assert_eq!(a.qty_delta, Decimal::from_str("-0.0000005").unwrap());
        assert_eq!(a.price, Decimal::from_str("63994.48").unwrap());
        assert_eq!(a.kind, KIND_CRYPTO_FEE_IN_KIND);
        // created_at, not the referenced fill's time: the fee posts HOURS after
        // its fill (measured 2026-08-06: fill 01:05:53Z, fee 04:21:30Z), and
        // ordering the correction after the buy is what guarantees FIFO has a
        // lot to consume instead of opening a phantom short at price zero.
        assert_eq!(a.ts_ns, 1_785_903_690_064_828_000);
    }

    /// The cash leg carries no symbol and is NOT a position correction. It is a
    /// real cost, but un-attributable to an instrument from the activity alone
    /// -- scoped out and filed, not silently folded in here.
    #[test]
    fn cash_leg_is_skipped() {
        let j = r#"{"id":"x1","activity_type":"CFEE","net_amount":"-0.04",
            "description":"Coin Pair Transaction Fee (USD)",
            "created_at":"2026-08-05T04:21:40.195119Z"}"#;
        assert!(cfee_to_adjustment(&raw(j), &reg()).unwrap().is_none());
    }

    #[test]
    fn zero_qty_is_skipped() {
        let j = r#"{"id":"x2","activity_type":"CFEE","symbol":"BTCUSD","qty":"0",
            "price":"1","created_at":"2026-08-05T04:21:40.195119Z"}"#;
        assert!(cfee_to_adjustment(&raw(j), &reg()).unwrap().is_none());
    }

    /// Never guess. A wrong instrument_id would silently corrupt a DIFFERENT
    /// instrument's position, which is worse than skipping.
    #[test]
    fn unresolvable_symbol_is_an_error_not_a_guess() {
        let j = r#"{"id":"x3","activity_type":"CFEE","symbol":"DOGEUSD",
            "qty":"-0.1","price":"1","created_at":"2026-08-05T04:21:40.195119Z"}"#;
        let err = cfee_to_adjustment(&raw(j), &reg()).unwrap_err();
        assert!(err.contains("DOGEUSD"), "the error must name the symbol: {err}");
    }

    #[test]
    fn a_positive_qty_is_carried_through_signed() {
        let j = r#"{"id":"x4","activity_type":"CFEE","symbol":"BTCUSD",
            "qty":"0.0000005","price":"63994.48",
            "created_at":"2026-08-05T04:21:30.064828Z"}"#;
        let a = cfee_to_adjustment(&raw(j), &reg()).unwrap().expect("kept");
        assert!(a.qty_delta > Decimal::ZERO, "sign must be preserved, not abs()'d");
    }

    /// Pagination must advance across rows that are correctly SKIPPED, or a
    /// page of cash-leg rows wedges the walk forever.
    #[test]
    fn activity_id_reads_the_id_of_a_skipped_row() {
        let j = r#"{"id":"x1","activity_type":"CFEE","net_amount":"-0.04"}"#;
        assert_eq!(activity_id(j).as_deref(), Some("x1"));
    }
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p core-api reconcile::activities`
Expected: FAIL to compile — `cfee_to_adjustment` not defined.

- [ ] **Step 3: Write the implementation**

Prepend to `services/core-api/src/reconcile/activities.rs`:

```rust
//! CFEE activity -> `PositionAdjustment`. Pure: no I/O, no clock, no database.
//!
//! Split from the sweep because this is where the decisions live — which leg to
//! keep, how the slashless symbol resolves, what the sign means — and those are
//! exactly the decisions an integration test can pass right over.

use rust_decimal::Decimal;
use serde::Deserialize;
use std::str::FromStr;

use contracts::registry::Registry;

use crate::submit::adjustments::{PositionAdjustment, KIND_CRYPTO_FEE_IN_KIND};

/// Lenient by design: vendor JSON is untrusted intermediate data, not our
/// strict strategy spec, so unknown fields are ignored rather than rejected.
#[derive(Debug, Deserialize)]
struct CfeeRow {
    id: String,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default)]
    qty: Option<String>,
    #[serde(default)]
    price: Option<String>,
    created_at: String,
}

/// The raw `id` of an activity row, for pagination. Separate from
/// `cfee_to_adjustment` because pagination must advance even across rows that
/// are correctly skipped -- otherwise a page of cash-leg rows wedges the walk.
pub fn activity_id(raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct IdOnly {
        id: String,
    }
    serde_json::from_str::<IdOnly>(raw).ok().map(|r| r.id)
}

/// `Ok(None)` = correctly skipped. `Err` = malformed or unresolvable; the
/// caller counts and logs it rather than dropping it silently.
pub fn cfee_to_adjustment(
    raw: &serde_json::value::RawValue,
    registry: &Registry,
) -> Result<Option<PositionAdjustment>, String> {
    let row: CfeeRow =
        serde_json::from_str(raw.get()).map_err(|e| format!("cfee parse: {e}"))?;

    // The cash-denominated leg carries no symbol and no qty. It is a real cost,
    // but it cannot be attributed to an instrument -- let alone a strategy --
    // from the activity record alone. Out of scope, filed separately.
    let (Some(symbol), Some(qty_s)) = (row.symbol.as_deref(), row.qty.as_deref()) else {
        return Ok(None);
    };

    let qty_delta = Decimal::from_str(qty_s)
        .map_err(|e| format!("cfee {} qty {qty_s:?}: {e}", row.id))?;
    if qty_delta.is_zero() {
        return Ok(None);
    }

    // Slashless (`BTCUSD`) -- the order-stream form. The registry resolves both
    // it and the slashed data form to one canonical id.
    let instrument_id = registry
        .resolve_venue_symbol("alpaca", symbol)
        .ok_or_else(|| format!("cfee {}: unresolvable symbol {symbol:?}", row.id))?
        .to_string();

    let price = Decimal::from_str(row.price.as_deref().unwrap_or("0"))
        .map_err(|e| format!("cfee {} price: {e}", row.id))?;

    let ts_ns = common::time::rfc3339_to_unix_ns(&row.created_at)
        .map_err(|e| format!("cfee {} created_at {:?}: {e}", row.id, row.created_at))?;

    Ok(Some(PositionAdjustment {
        broker_activity_id: row.id,
        instrument_id,
        qty_delta,
        price,
        kind: KIND_CRYPTO_FEE_IN_KIND,
        ts_ns,
    }))
}
```

Add `pub mod activities;` to `services/core-api/src/reconcile/mod.rs`.

**Before implementing, verify two helper names against the tree and adapt if they differ** — do not invent them:
- `Registry::resolve_venue_symbol` — check the real name in `crates/contracts/src/registry.rs:114` (the doc comment there describes resolving slashed *or* slashless). `reconcile/convert.rs` already calls it; copy that call site exactly.
- `common::time::rfc3339_to_unix_ns` — check `crates/common/src/time.rs`. If no such helper exists, add one there with a unit test rather than parsing inline, since `convert.rs` needs the same conversion.

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test -p core-api reconcile::activities`
Expected: PASS, 6 tests.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/reconcile/activities.rs services/core-api/src/reconcile/mod.rs
git commit -m "feat(core-api): parse Alpaca CFEE activities into position adjustments (B5-BL9)"
```

---

### Task 3: Fetch activities from Alpaca and ingest them in the reconcile loop

**Files:**
- Modify: `services/core-api/src/submit/alpaca.rs`
- Modify: `services/core-api/src/reconcile/sweep.rs`

**Interfaces:**
- Consumes: `cfee_to_adjustment` and `activity_id` (Task 2), `insert_adjustment` (Task 1).
- Produces:
  - `TradingClient::list_activities(&self, activity_type: &str, after_rfc3339: &str, page_token: Option<&str>) -> Result<Vec<Box<RawValue>>, VendorError>`
  - `pub async fn ingest_adjustments(deps: &ReconcileDeps) -> AdjustmentStats`
  - `pub struct AdjustmentStats { pub seen: u64, pub inserted: u64, pub skipped: u64, pub errors: u64 }`

- [ ] **Step 1: Add the client method**

In `services/core-api/src/submit/alpaca.rs`, beside `list_orders`, add. Note `page_size=100` — **the API rejects larger values**, and the rejection arrives as a JSON *object* where a list is expected, which deserializes into a confusing error rather than an obvious one (observed 2026-08-06).

```rust
    /// One page of account activities. `page_size` is capped at 100 by the
    /// vendor; asking for more returns an error object where a list is
    /// expected, so the cap is hard-coded rather than a parameter.
    pub async fn list_activities(
        &self,
        activity_type: &str,
        after_rfc3339: &str,
        page_token: Option<&str>,
    ) -> Result<Vec<Box<RawValue>>, VendorError> {
        self.pace().await;
        let url = format!(
            "{}/v2/account/activities",
            self.trading_base.trim_end_matches('/')
        );
        let mut q: Vec<(String, String)> = vec![
            ("activity_types".to_string(), activity_type.to_string()),
            ("after".to_string(), after_rfc3339.to_string()),
            ("page_size".to_string(), "100".to_string()),
        ];
        if let Some(t) = page_token {
            q.push(("page_token".to_string(), t.to_string()));
        }
        let resp = self.auth(self.client.get(&url)).query(&q).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        serde_json::from_str(&text).map_err(|e| VendorError::Parse(e.to_string()))
    }
```

- [ ] **Step 2: Write the ingestion pass**

In `services/core-api/src/reconcile/sweep.rs`, add:

```rust
/// Max activity pages per sweep. At single-operator volume one or two pages
/// always suffice; hitting the cap is logged, never silently truncated -- a
/// bounded sweep that looks identical to a complete one is the exact ambiguity
/// that hid a real bug on 2026-08-04.
const ACTIVITY_PAGE_CAP: u32 = 20;

/// One page's worth, per the vendor cap in `list_activities`.
const ACTIVITY_PAGE_SIZE: usize = 100;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AdjustmentStats {
    pub seen: u64,
    pub inserted: u64,
    pub skipped: u64,
    pub errors: u64,
}

/// Ingest CFEE activities into `position_adjustments`. Never returns `Err`:
/// a fetch failure is counted and logged so the loop retries next interval.
pub async fn ingest_adjustments(deps: &ReconcileDeps) -> AdjustmentStats {
    let mut stats = AdjustmentStats::default();
    let after = match common::time::unix_ns_to_rfc3339(
        common::time::now_unix_ns() - deps.lookback.as_nanos() as i64,
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "adjustment ingest: lookback conversion failed");
            stats.errors += 1;
            return stats;
        }
    };

    let mut page_token: Option<String> = None;
    for _ in 0..ACTIVITY_PAGE_CAP {
        let rows = match deps
            .client
            .list_activities("CFEE", &after, page_token.as_deref())
            .await
        {
            Ok(r) => r,
            Err(e) => {
                metrics::counter!("adjustment_fetch_errors_total").increment(1);
                tracing::error!(error = %e, "adjustment ingest: fetch failed; retrying next interval");
                stats.errors += 1;
                return stats;
            }
        };
        if rows.is_empty() {
            return stats;
        }

        let mut last_id: Option<String> = None;
        for raw in &rows {
            stats.seen += 1;
            if let Some(id) = crate::reconcile::activities::activity_id(raw.get()) {
                last_id = Some(id);
            }
            match crate::reconcile::activities::cfee_to_adjustment(raw, &deps.registry) {
                Ok(None) => stats.skipped += 1,
                Ok(Some(a)) => {
                    match crate::submit::adjustments::insert_adjustment(&deps.pool, &a).await {
                        Ok(true) => {
                            stats.inserted += 1;
                            tracing::info!(
                                instrument_id = %a.instrument_id,
                                qty_delta = %a.qty_delta,
                                activity_id = %a.broker_activity_id,
                                "recorded in-kind fee adjustment"
                            );
                        }
                        Ok(false) => stats.skipped += 1, // already ingested
                        Err(e) => {
                            stats.errors += 1;
                            tracing::error!(error = %e, activity_id = %a.broker_activity_id,
                                "adjustment insert failed");
                        }
                    }
                }
                Err(e) => {
                    stats.errors += 1;
                    metrics::counter!("adjustment_parse_errors_total").increment(1);
                    tracing::warn!(error = %e, "skipping unusable CFEE activity");
                }
            }
        }

        if rows.len() < ACTIVITY_PAGE_SIZE {
            return stats;
        }
        page_token = last_id;
        if page_token.is_none() {
            tracing::warn!("adjustment ingest: no page token available; stopping early");
            return stats;
        }
    }
    tracing::warn!(cap = ACTIVITY_PAGE_CAP, "adjustment ingest hit the page cap");
    stats
}
```

**Verify `common::time::unix_ns_to_rfc3339` exists** in `crates/common/src/time.rs`; if not, add it there with a unit test.

- [ ] **Step 3: Wire it into the loop**

In `sweep.rs::run`, after the `sweep_unprotected` call and before the sleep:

```rust
        // Independent of the reconcile fetch above, for the same reason the
        // protective sweep is: this repairs the LEDGER's arithmetic, and
        // skipping it because an unrelated broker call failed would leave
        // net_position wrong at exactly the moment it is being relied on.
        let adj = ingest_adjustments(&deps).await;
        if adj.seen > 0 {
            tracing::info!(?adj, "adjustment ingest complete");
        }
```

- [ ] **Step 4: Verify it builds and the suite is green**

Run: `cargo clippy -p core-api --all-targets -- -D warnings`
Expected: clean.
Run: `cargo test -p core-api`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/submit/alpaca.rs \
        services/core-api/src/reconcile/sweep.rs
git commit -m "feat(core-api): ingest CFEE activities on the reconcile loop (B5-BL9)"
```

---

### Task 4: Fold adjustments into `net_position` and `net_positions`

This is the task that actually fixes the reported defect. All five consumers — panic sweep enumeration, flatten-all, the positions wire view, close sizing, the risk shortability gate — read through these two functions and nothing else computes the sum.

**Files:**
- Modify: `services/core-api/src/submit/db.rs:148-194`
- Test: `services/core-api/tests/adjustments_db_it.rs`

**Interfaces:**
- Consumes: the `position_adjustments` table (Task 1).
- Produces: no signature change. `net_position` and `net_positions` keep `Result<_, sqlx::Error>`; only the value changes.

- [ ] **Step 1: Write the failing tests**

Append to `services/core-api/tests/adjustments_db_it.rs`:

```rust
use core_api::submit::db as sdb;

/// The B5-BL9 symptom, end to end: a complete fee-shaved crypto round trip
/// must leave the book EXACTLY flat, not dusty.
#[tokio::test]
async fn a_fee_shaved_round_trip_nets_to_exactly_zero() {
    let pool = common_db::pool().await;
    common_db::truncate(&pool, "oms_orders").await;
    common_db::truncate(&pool, "position_adjustments").await;

    // Reported fills, exactly as the broker stated them.
    common_db::insert_filled(&pool, "o-buy", "BTC-USD.X", 1, d("0.0002"), d("63994.48")).await;
    common_db::insert_filled(&pool, "o-sell", "BTC-USD.X", 2, d("0.0001995"), d("63921.60")).await;

    // Without the adjustment the ledger keeps 0.0000005 forever.
    assert_eq!(
        sdb::net_position(&pool, "BTC-USD.X").await.unwrap(),
        d("0.0000005"),
        "precondition: the dust is real"
    );

    insert_adjustment(&pool, &sample("cfee-1")).await.unwrap();

    assert_eq!(
        sdb::net_position(&pool, "BTC-USD.X").await.unwrap(),
        Decimal::ZERO,
        "the in-kind fee must clear the dust exactly"
    );
}

/// The panic-screen symptom that opened B5-BL9: a dust-only instrument must
/// stop being enumerated as something that needs closing.
#[tokio::test]
async fn a_dust_only_instrument_drops_out_of_the_enumeration() {
    let pool = common_db::pool().await;
    common_db::truncate(&pool, "oms_orders").await;
    common_db::truncate(&pool, "position_adjustments").await;

    common_db::insert_filled(&pool, "o-buy", "BTC-USD.X", 1, d("0.0002"), d("63994.48")).await;
    common_db::insert_filled(&pool, "o-sell", "BTC-USD.X", 2, d("0.0001995"), d("63921.60")).await;
    insert_adjustment(&pool, &sample("cfee-1")).await.unwrap();

    let nets = sdb::net_positions(&pool).await.unwrap();
    assert!(
        !nets.iter().any(|(id, _)| id == "BTC-USD.X"),
        "a flat instrument must not be enumerated: {nets:?}"
    );
}

/// A real position must still enumerate — the correction must not be able to
/// hide one. This is the guard against over-correcting.
#[tokio::test]
async fn a_real_position_still_enumerates_despite_an_adjustment() {
    let pool = common_db::pool().await;
    common_db::truncate(&pool, "oms_orders").await;
    common_db::truncate(&pool, "position_adjustments").await;

    common_db::insert_filled(&pool, "o-buy", "BTC-USD.X", 1, d("0.5"), d("63994.48")).await;
    insert_adjustment(&pool, &sample("cfee-1")).await.unwrap();

    let nets = sdb::net_positions(&pool).await.unwrap();
    let (_, net) = nets.iter().find(|(id, _)| id == "BTC-USD.X").expect("still listed");
    assert_eq!(*net, d("0.4999995"));
}
```

Add an `insert_filled` helper to the shared `common_db` module if `submit_db_it.rs` does not already expose an equivalent — read it first and reuse rather than duplicate.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p core-api --test adjustments_db_it`
Expected: FAIL — `net_position` returns `0.0000005`, not `0`.

- [ ] **Step 3: Change the two queries**

In `services/core-api/src/submit/db.rs`, replace the body of `net_position`:

```rust
pub async fn net_position(pool: &PgPool, instrument_id: &str) -> Result<Decimal, sqlx::Error> {
    // Adjustments are folded into the SAME statement, not issued as a second
    // query. A second query would introduce a failure mode where the order sum
    // succeeds and the adjustment sum does not, and the tempting fallback --
    // treat adjustments as zero -- is precisely the silent wrong number this
    // whole change exists to remove.
    let row = sqlx::query(
        "SELECT COALESCE((SELECT SUM(CASE WHEN side=1 THEN filled_qty
                                          WHEN side=2 THEN -filled_qty ELSE 0 END)
                          FROM oms_orders WHERE instrument_id=$1), 0)
              + COALESCE((SELECT SUM(qty_delta)
                          FROM position_adjustments WHERE instrument_id=$1), 0)
                AS net",
    )
    .bind(instrument_id)
    .fetch_one(pool)
    .await?;
    Ok(row.get::<Decimal, _>("net"))
}
```

And `net_positions`. The `HAVING` filter must apply to the **combined** value, which is what makes a dust-only instrument disappear from the sweep:

```rust
pub async fn net_positions(pool: &PgPool) -> Result<Vec<(String, Decimal)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT instrument_id, SUM(delta) AS net FROM (
             SELECT instrument_id,
                    CASE WHEN side=1 THEN filled_qty
                         WHEN side=2 THEN -filled_qty ELSE 0 END AS delta
             FROM oms_orders
             UNION ALL
             SELECT instrument_id, qty_delta AS delta
             FROM position_adjustments
         ) t
         GROUP BY instrument_id
         HAVING SUM(delta) <> 0
         ORDER BY instrument_id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get::<String, _>("instrument_id"),
                r.get::<Decimal, _>("net"),
            )
        })
        .collect())
}
```

Update the doc comment on `net_positions` — it currently says "Every instrument with a non-zero net filled position"; it is now "non-zero net **corrected** position", and the `ORDER BY` determinism rationale stays as written.

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p core-api --test adjustments_db_it`
Expected: PASS, 5 tests.
Run: `cargo test -p core-api --test submit_db_it`
Expected: PASS — the pre-existing net-position tests must be unaffected when no adjustments exist.

- [ ] **Step 5: Mutation-check the change**

This repo has shipped a test that asserted a bug as intent, and a leaderboard seam whose mutation left 357 tests green. Prove these tests can fail:

1. Delete the adjustment term from `net_position` → `a_fee_shaved_round_trip_nets_to_exactly_zero` must go RED.
2. Move `net_positions`' `HAVING` back onto the orders-only sum → `a_dust_only_instrument_drops_out_of_the_enumeration` must go RED.

Revert each mutation after confirming RED. Record in the commit message that both were confirmed. If either mutation stays green, the test is not testing what it claims and must be fixed before proceeding.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/submit/db.rs services/core-api/tests/adjustments_db_it.rs
git commit -m "fix(core-api): net_position corrects for in-kind crypto fees (B5-BL9)"
```

---

### Task 5: Realize the fee as a cost in FIFO attribution

**Files:**
- Modify: `services/core-api/src/leaderboard/fifo.rs:50-74`
- Modify: `services/core-api/src/leaderboard.rs:169+`
- Test: `services/core-api/src/leaderboard/fifo.rs` (unit), `services/core-api/tests/leaderboard_db_it.rs` (integration)

**Interfaces:**
- Consumes: `position_adjustments` (Task 1).
- Produces: `FillSource::FeeInKind(String)`.

- [ ] **Step 1: Write the failing unit tests**

In `services/core-api/src/leaderboard/fifo.rs`'s test module:

```rust
    /// The fee is a REAL cost. A fill priced at zero realizes a loss equal to
    /// the dust's cost basis, and FIFO's "P&L accrues to whoever OPENED the
    /// lot" rule puts it on the opening strategy with no special case.
    #[test]
    fn an_in_kind_fee_realizes_a_cost_against_the_opener() {
        let k = StrategyKey { id: "btc-reversion-v1".into(), version: Some(1) };
        let fills = vec![
            Fill {
                ts_ns: 1_000,
                source: FillSource::Order("o-buy".into()),
                instrument_id: "BTC-USD.X".into(),
                side: Side::Buy,
                qty: d("0.0002"),
                price: d("64000"),
                strategy: Some(k.clone()),
            },
            Fill {
                ts_ns: 2_000,
                source: FillSource::Order("o-sell".into()),
                instrument_id: "BTC-USD.X".into(),
                side: Side::Sell,
                qty: d("0.0001995"),
                price: d("64000"),
                strategy: Some(k.clone()),
            },
            Fill {
                ts_ns: 3_000,
                source: FillSource::FeeInKind("cfee-1".into()),
                instrument_id: "BTC-USD.X".into(),
                side: Side::Sell,
                qty: d("0.0000005"),
                price: Decimal::ZERO,
                strategy: Some(k.clone()),
            },
        ];
        let pnl = realized_pnl_by_strategy(&fills);
        // Round trip at a flat price realizes nothing; the only P&L is the fee:
        // 0.0000005 * 64000 = 0.032, as a loss.
        assert_eq!(*pnl.get(&k).unwrap(), d("-0.032"));
    }

    /// `is_synthetic`'s contract is "moved no money and touched no broker".
    /// A fee-in-kind fill did BOTH, so it is not synthetic -- unlike Handover,
    /// which is a paper entry. Conflating them would silently exclude a real
    /// cost from anything that later counts trades.
    #[test]
    fn a_fee_in_kind_source_is_not_synthetic() {
        assert!(!FillSource::FeeInKind("cfee-1".into()).is_synthetic());
        assert!(FillSource::Handover(1).is_synthetic());
    }

    #[test]
    fn fee_in_kind_sort_key_is_deterministic_and_distinct() {
        let a = FillSource::FeeInKind("cfee-1".into()).sort_key();
        assert_eq!(a, "feeinkind:cfee-1");
        assert_ne!(a, FillSource::Order("cfee-1".into()).sort_key());
    }
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p core-api leaderboard::fifo`
Expected: FAIL to compile — no `FeeInKind` variant.

- [ ] **Step 3: Extend `FillSource`**

In `fifo.rs`:

```rust
pub enum FillSource {
    Order(String),
    Handover(i64),
    /// An in-kind broker fee (`position_adjustments`). NOT synthetic: it moved
    /// real money and the broker really took it. Carries the activity id.
    FeeInKind(String),
}
```

In `sort_key`, add `FillSource::FeeInKind(id) => format!("feeinkind:{id}")`.

`is_synthetic` stays `matches!(self, FillSource::Handover(_))` — which now means `FeeInKind` correctly returns `false`. Extend its doc comment to say so explicitly, so a future "tidy this up" edit does not sweep the new variant in.

- [ ] **Step 4: Union adjustments into `fetch_fills`**

In `services/core-api/src/leaderboard.rs`, after the handover block and before the final sort/return:

```rust
    // B5-BL9: Alpaca shaves its crypto taker fee IN KIND, so the ledger's
    // reported fills overstate what we actually received. `position_adjustments`
    // carries the broker's own record of that shave; folding it in here is what
    // stops crypto strategy P&L being overstated by ~0.25% per side.
    //
    // Priced at ZERO, not at the CFEE's `price`. Zero proceeds means closing the
    // dust realizes a loss equal to its cost basis -- which IS the fee. Pricing
    // it at the fill price would close the lot at breakeven and make the cost
    // vanish, which looks right and reports nothing.
    //
    // Ordered by the fee's POSTING time (`ts_ns` from `created_at`), which the
    // broker sets hours after the fill it references. That ordering is load
    // bearing: it guarantees the opening buy is already a lot by the time this
    // consumes it, so the correction can never open a phantom short at price 0.
    let adjustment_rows = sqlx::query(
        "SELECT a.broker_activity_id, a.instrument_id, a.qty_delta, a.ts_ns, \
                sub.strategy_id AS strategy_id, sub.strategy_version AS strategy_version \
         FROM position_adjustments a \
         LEFT JOIN LATERAL ( \
             SELECT s.strategy_id, s.strategy_version \
             FROM oms_orders o \
             JOIN order_submissions s ON o.order_id = s.client_order_id \
             WHERE o.instrument_id = a.instrument_id AND o.ts_ns <= a.ts_ns \
             ORDER BY o.ts_ns DESC \
             LIMIT 1 \
         ) sub ON TRUE \
         ORDER BY a.ts_ns, a.broker_activity_id",
    )
    .fetch_all(pool)
    .await?;

    for r in &adjustment_rows {
        let qty_delta: Decimal = r.get("qty_delta");
        if qty_delta.is_zero() {
            continue;
        }
        let side = if qty_delta < Decimal::ZERO {
            fifo::Side::Sell
        } else {
            fifo::Side::Buy
        };
        fills.push(fifo::Fill {
            ts_ns: r.get("ts_ns"),
            source: fifo::FillSource::FeeInKind(r.get("broker_activity_id")),
            instrument_id: r.get("instrument_id"),
            side,
            qty: qty_delta.abs(),
            price: Decimal::ZERO,
            strategy: r
                .get::<Option<String>, _>("strategy_id")
                .map(|id| fifo::StrategyKey {
                    id,
                    version: r.get::<Option<i32>, _>("strategy_version"),
                }),
        });
    }
```

The `strategy` on this fill only matters if it were to OPEN a lot, which the ordering guarantee above prevents; realized P&L accrues to the lot's opener regardless. It is populated anyway so the fill is not anonymous if that guarantee is ever broken.

- [ ] **Step 5: Run to verify they pass**

Run: `cargo test -p core-api leaderboard`
Expected: PASS.

- [ ] **Step 6: Add the DB integration test**

In `services/core-api/tests/leaderboard_db_it.rs`, add a test that inserts a fee-shaved round trip plus its adjustment and asserts `realized_pnl_by_strategy` reports the fee as a negative for the opening strategy. Follow the file's existing setup helpers.

- [ ] **Step 7: Mutation-check the price choice**

Change `price: Decimal::ZERO` to `price: r.get("price")` (add `a.price` to the SELECT for the mutation) and confirm `an_in_kind_fee_realizes_a_cost_against_the_opener` and the new DB test both go RED. If they stay green the tests do not pin the thing that matters. Revert after confirming.

- [ ] **Step 8: Commit**

```bash
git add services/core-api/src/leaderboard/fifo.rs services/core-api/src/leaderboard.rs \
        services/core-api/tests/leaderboard_db_it.rs
git commit -m "feat(core-api): realize in-kind crypto fees as a cost in FIFO attribution (B5-BL9)"
```

---

### Task 6: Report residual divergence loudly

**Files:**
- Modify: `services/core-api/src/reconcile/sweep.rs`

**Interfaces:**
- Consumes: `net_positions` (Task 4), `TradingClient::list_positions` (existing).
- Produces: `pub async fn report_divergence(deps: &ReconcileDeps) -> DivergenceStats`, `pub struct DivergenceStats { pub compared: u64, pub diverged: u64, pub errors: u64 }`, `pub fn divergences(...) -> Vec<(String, Decimal, Decimal)>`

- [ ] **Step 1: Write the pure comparison and its tests**

The comparison is pure and must be testable without a broker. Add to `sweep.rs`:

```rust
/// Ledger-vs-broker comparison over the UNION of both sides. Pure so the
/// interesting case -- an instrument the broker holds that our ledger has never
/// heard of -- is testable without a broker.
///
/// No tolerance. CFEE rows explain fee dust exactly, so a residual is by
/// construction a real disagreement; a threshold here would give one somewhere
/// to hide, which is what B5-BL9 was about.
pub fn divergences(
    ledger: &[(String, Decimal)],
    broker: &[(String, Decimal)],
) -> Vec<(String, Decimal, Decimal)> {
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    ids.extend(ledger.iter().map(|(i, _)| i.as_str()));
    ids.extend(broker.iter().map(|(i, _)| i.as_str()));
    ids.into_iter()
        .filter_map(|id| {
            let l = ledger.iter().find(|(i, _)| i == id).map(|(_, q)| *q).unwrap_or(Decimal::ZERO);
            let b = broker.iter().find(|(i, _)| i == id).map(|(_, q)| *q).unwrap_or(Decimal::ZERO);
            (l != b).then(|| (id.to_string(), l, b))
        })
        .collect()
}
```

Tests (add `fn d(s: &str) -> Decimal` to the test module if it lacks one):

```rust
    #[test]
    fn an_agreeing_book_reports_nothing() {
        let l = vec![("BTC-USD.X".to_string(), d("0.5"))];
        let b = vec![("BTC-USD.X".to_string(), d("0.5"))];
        assert!(divergences(&l, &b).is_empty());
    }

    #[test]
    fn a_broker_position_absent_from_the_ledger_is_reported() {
        let b = vec![("BTC-USD.X".to_string(), d("0.5"))];
        let out = divergences(&[], &b);
        assert_eq!(out, vec![("BTC-USD.X".to_string(), Decimal::ZERO, d("0.5"))]);
    }

    #[test]
    fn a_ledger_position_absent_from_the_broker_is_reported() {
        let l = vec![("BTC-USD.X".to_string(), d("0.5"))];
        let out = divergences(&l, &[]);
        assert_eq!(out, vec![("BTC-USD.X".to_string(), d("0.5"), Decimal::ZERO)]);
    }

    /// No tolerance gate: even a one-satoshi residual is reported, because
    /// after CFEE correction there is no such thing as expected dust.
    #[test]
    fn a_tiny_residual_is_still_reported() {
        let l = vec![("BTC-USD.X".to_string(), d("0.50000001"))];
        let b = vec![("BTC-USD.X".to_string(), d("0.5"))];
        assert_eq!(divergences(&l, &b).len(), 1);
    }
```

- [ ] **Step 2: Run to verify they fail, then implement**

Run: `cargo test -p core-api reconcile::sweep`
Expected: FAIL to compile, then PASS after adding `divergences` and `use std::collections::BTreeSet;`.

- [ ] **Step 3: Wire the reporting pass**

```rust
/// Compare the corrected ledger against broker truth and log any residual.
/// Reports only -- never auto-corrects. Correcting an UNEXPLAINED divergence
/// would be inventing a fill, which is the one thing this design must not do.
pub async fn report_divergence(deps: &ReconcileDeps) -> DivergenceStats {
    let mut stats = DivergenceStats::default();

    let ledger = match sdb::net_positions(&deps.pool).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "divergence check: ledger read failed");
            stats.errors += 1;
            return stats;
        }
    };
    let raw = match deps.client.list_positions().await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "divergence check: broker read failed");
            stats.errors += 1;
            return stats;
        }
    };

    let mut broker: Vec<(String, Decimal)> = Vec::new();
    for p in &raw {
        let Some(id) = deps.registry.resolve_venue_symbol("alpaca", &p.symbol) else {
            tracing::warn!(symbol = %p.symbol, "divergence check: unresolvable broker symbol");
            stats.errors += 1;
            continue;
        };
        match Decimal::from_str(&p.qty) {
            Ok(q) => broker.push((id.to_string(), q)),
            Err(e) => {
                tracing::warn!(error = %e, symbol = %p.symbol, "divergence check: unparsable qty");
                stats.errors += 1;
            }
        }
    }

    let found = divergences(&ledger, &broker);
    stats.compared = ledger.len().max(broker.len()) as u64;
    stats.diverged = found.len() as u64;
    for (id, l, b) in found {
        metrics::counter!("ledger_broker_divergence_total").increment(1);
        tracing::warn!(
            instrument_id = %id, ledger = %l, broker = %b,
            "ledger disagrees with broker truth after fee correction"
        );
    }
    stats
}
```

Add `#[derive(Debug, Default, PartialEq, Eq)] pub struct DivergenceStats { pub compared: u64, pub diverged: u64, pub errors: u64 }` and `use std::str::FromStr;`.

Call it in `run` immediately after `ingest_adjustments`, so it reads a ledger that already includes this pass's corrections:

```rust
        let div = report_divergence(&deps).await;
        if div.diverged > 0 || div.errors > 0 {
            tracing::warn!(?div, "ledger/broker divergence check");
        }
```

- [ ] **Step 4: Verify**

Run: `cargo test -p core-api` and `cargo clippy -p core-api --all-targets -- -D warnings`
Expected: PASS, clean.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/reconcile/sweep.rs
git commit -m "feat(core-api): report residual ledger/broker divergence with no tolerance gate (B5-BL9)"
```

---

### Task 7: Workspace gate

- [ ] **Step 1: Full test suite**

Run: `cargo test --workspace`
Expected: PASS.

- [ ] **Step 2: Format check — run it BARE**

Run: `cargo fmt --all --check`
Do **not** pipe it. `cargo fmt --all --check | tail && echo clean` reports `tail`'s exit code and has let a fmt-dirty commit reach main once.

- [ ] **Step 3: Clippy**

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 4: Contracts**

Run: `just contracts`
Expected: PASS.

---

### Task 8: Live paper verification — mandatory, not optional

`net_position` feeds order sizing and FIFO reads the same rows. This is a money-path change. A green workspace, clean clippy and a green WASM build are **not** evidence — all three passed while every authed route crashed on cold load for two entire slices, and four defects in the crypto protective-stop work were invisible to 380 green tests and found only live.

Standing authorization covers the **paper** account. Do not ask; run it. Crypto trades 24/7, so market hours do not gate this.

- [ ] **Step 1: Stand up the rig**

Plain `docker run` Postgres + `cargo run -p core-api`. Never k3d/Tilt/Compose for this. Set `RECONCILE_ENABLED=true` and a short reconcile interval so the ingest pass fires promptly. Confirm migrations through `0012` applied.

- [ ] **Step 2: Record the starting state**

Confirm the account is flat (0 positions, 0 open orders) and capture `net_positions()` before doing anything.

- [ ] **Step 3: Do a small BTC round trip**

Buy a small notional `BTC-USD.X`, let it fill, then close it. Capture the reported `filled_qty` of both legs from `oms_orders`.

- [ ] **Step 4: Wait for the CFEE to post and confirm the correction**

The fee posts **hours** after the fill (measured: fill `01:05:53Z`, fee `04:21:30Z`), so the correction is not immediate. Verify in order:

1. Before the CFEE posts: `net_position("BTC-USD.X")` shows the dust, and the divergence check logs a residual. **This is correct behaviour, not a bug** — the ledger genuinely disagrees with the broker until the broker tells us why.
2. After ingest: a `position_adjustments` row exists with the broker's activity id, `net_position` is exactly `0`, `net_positions()` no longer lists the instrument, and the divergence check reports nothing.
3. The leaderboard shows the fee as a negative realized P&L against the strategy that opened the lot.

- [ ] **Step 5: Confirm idempotency against the real broker**

Let at least two more reconcile intervals elapse over the same lookback window. Confirm `SELECT count(*) FROM position_adjustments` is unchanged — re-reading the same activities must insert nothing.

- [ ] **Step 6: Leave the account flat and say so**

Confirm 0 positions and 0 open orders, and state it explicitly in the write-up.

- [ ] **Step 7: Write the verification record**

Create `docs/verification/2026-08-06-b5-bl9-ledger-true-up.md` with the actual observed numbers — reported fills, the CFEE row, before/after `net_position`, the leaderboard delta, and the flat-account confirmation. Record anything that did not behave as this plan predicted; that gap is the most valuable thing the run produces.

- [ ] **Step 8: Commit**

```bash
git add docs/verification/2026-08-06-b5-bl9-ledger-true-up.md
git commit -m "docs: live paper verification of the B5-BL9 ledger true-up"
```

---

### Task 9: Update the backlog truthfully

**Files:**
- Modify: `docs/BACKLOG.md`

- [ ] **Step 1: Close the B5-BL9 ledger-true-up half**

Rewrite the `NOT STARTED — the ledger true-up` section as FIXED, pointing at the verification record. Record the finding that changed the approach: the classification problem the entry described was largely dissolved by the broker's own CFEE record, so no magnitude bound was needed. Update the `Open` table row at line 19 — B5-BL9 leaves the open list only once both halves are done.

- [ ] **Step 2: File the out-of-scope cash fees as their own entry**

Add a new entry for the cash-denominated CFEE leg (`"Coin Pair Transaction Fee (USD)"`, `net_amount`, **no symbol**) and the equity `FEE` rows (`TAF`, `CAT`, `REG`). State plainly: these are real costs the leaderboard does not see, they cannot be attributed to an instrument or strategy from the activity record alone, and matching by timestamp would be guessing. Add it to the `Open` table.

This must not ride inside the B5-BL9 entry. The entry's own header exists because a live gap once sat inside an entry marked `FIXED` and went uncounted in a status audit.

- [ ] **Step 3: Fix the stale duplicate `R-BL9`**

`docs/BACKLOG.md` carries two `R-BL9` entries: line 183 marks it `FIXED` (crypto protective stops, verified live 2026-08-04) while line ~1036 still reads as open, undone work. Mark the second `FIXED` and point it at the resolution table. It already cost one session's opening confusion.

- [ ] **Step 4: Commit**

```bash
git add docs/BACKLOG.md
git commit -m "docs: close the B5-BL9 ledger true-up, file cash-fee attribution, fix the stale R-BL9 duplicate"
```

---

## Self-Review

**Spec coverage:**

| Spec section | Task |
|---|---|
| `position_adjustments` migration | 1 |
| Ingestion — `reconcile::adjustments` | 2 (pure conversion), 3 (fetch + wiring) |
| `net_position` / `net_positions` | 4 |
| FIFO attribution | 5 |
| Residual-divergence detection | 6 |
| Error handling (fold into one statement, skip-never-guess, report-never-correct) | 4 step 3, 2 step 3, 6 step 3 |
| Testing (unit / DB / mutation / live paper) | 1, 2, 4, 5, 6 (tests); 4 step 5 and 5 step 7 (mutation); 8 (live) |
| Out of scope — cash CFEE leg filed | 9 step 2 |
| Also to fix — stale duplicate `R-BL9` | 9 step 3 |

No spec requirement is unassigned.

**Type consistency:** `PositionAdjustment`'s field names are identical in Tasks 1, 2, 3 and 5. `KIND_CRYPTO_FEE_IN_KIND` is `i16` throughout, matching the `SMALLINT` column. `FillSource::FeeInKind(String)` carries the activity id in both the enum definition and `fetch_fills`. `cfee_to_adjustment` returns `Result<Option<_>, String>` in its definition, its tests and its caller. `activity_id` is defined in Task 2 and consumed in Task 3.

**Known risks flagged in-plan rather than hidden:**
- Three helper names (`Registry::resolve_venue_symbol`, `common::time::rfc3339_to_unix_ns`, `common::time::unix_ns_to_rfc3339`) are used before being confirmed to exist. Tasks 2 and 3 say explicitly to verify each against the tree and add the missing ones with tests rather than invent a call.
- Activity pagination by trailing `id` mirrors the walk that worked during measurement, but was exercised there over ~282 rows. The page cap is logged when hit, never silently truncated.
- `common_db` test helpers are assumed reusable from `submit_db_it.rs`; Tasks 1 and 4 say to read that file and reuse rather than duplicate.
