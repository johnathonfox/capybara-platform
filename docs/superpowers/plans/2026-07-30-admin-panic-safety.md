# SP3 Finding I9 — `/admin/panic` Safety Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stop `/admin/panic` from stripping every position's broker-held protection before it starts closing anything — sequence the sweep per instrument (cancel that instrument's orders, close that instrument, move on), report honestly which instruments ended up unprotected, and refuse a double-click.

**Architecture:** Five tasks, pure logic before handler wiring. Task 1 extracts the per-instrument cancel machinery that already exists inside `POST /positions/{id}/cancel-orders` into a shared `submit::cancel_scope` module — including the pure symbol helper whose test pins the slashed-vs-slashless trap that would otherwise make this whole fix a silent no-op. Task 2 adds the pure report fold and the new `unprotected` field plus the status rule. Task 3 builds the sequenced sweep over those pieces. Task 4 rewires the handler. Task 5 adds the server-side idempotency guard and corrects the docs that currently describe the broken behavior.

**Tech Stack:** Rust — axum, tokio (`tokio::sync::Mutex`), sqlx, `rust_decimal`, serde/serde_json, `tracing`, `metrics`. No new dependency. core-api only.

**Spec:** `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md` — finding **I9** (lines 110-114) and the **Branch 5** section (lines 219-224) that it blocks. All source citations below were verified against HEAD `40cb675` on `main`.

## Settled decisions — do not re-open

These six were decided before this plan was written. They are recorded here so no task re-litigates them.

1. **Per-instrument atomic sequencing.** For each position with a non-zero ledger
   net: cancel **only that instrument's** resting orders, then close **that**
   position, then move to the next. Today `panic_handler`
   (`services/core-api/src/admin/http.rs:48-62`) is two sequential calls —
   `cancel::cancel_all(&st.submit.client)` then `flatten::flatten_all(&st.submit)`
   — and `cancel::cancel_all` (`admin/cancel.rs:50-62`) calls
   `client.cancel_all_orders()`, Alpaca's **account-wide** `DELETE /v2/orders`
   (`submit/alpaca.rs:227`). That kills every open order, **including the
   broker-held bracket/OCO legs that are the only protection every bot position
   has** (CLAUDE.md principle #6: "Every bot position is guarded by bracket/OCO
   orders held at Alpaca. Never in-memory 'mental stops.'"). Between those two
   lines every position in the account is naked, and `flatten_all`
   (`admin/flatten.rs:154-174`) then walks instruments **sequentially**, so the
   naked window is the entire flatten. Per-instrument sequencing shrinks it from
   "every position, for the whole flatten" to "one position, for one round trip",
   and a partial failure leaves every *other* position still protected.

2. **Do NOT flatten before cancelling.** The obvious-looking inversion is wrong.
   A resting protective stop-sell and a fresh market-sell for the same position
   can **both** fill: the flatten takes the position to zero and the stop then
   sells again, into a short. Cancel-first *per instrument* is correct;
   cancel-first *account-wide* is the bug. The spec's Branch 5 line
   ("flatten-before-cancel or re-arm protection") offered it as one option; it is
   rejected here for that reason.

3. **Do NOT use Alpaca's `DELETE /v2/positions?cancel_orders=true`.** It would do
   cancel-and-close atomically broker-side, which is genuinely attractive, and it
   is still wrong: it bypasses OMS → risk entirely, violating CLAUDE.md principle
   #2 (**one order path** — every order, human or bot, flows gateway → OMS → risk
   engine → Alpaca), and it leaves the Postgres ledger blind to closes it never
   saw. `flatten_one` (`admin/flatten.rs:119-149`) routes its emergency close
   through `crate::submit::http::submit_order`, i.e. D's write-ahead → risk →
   paced-Alpaca path. **Keep doing that.** No new broker route is added by this
   plan; the only broker calls it adds are cancels, and a cancel creates no order
   (see `admin/cancel.rs:1-4` and `submit/alpaca.rs:224-226`, which already record
   that reasoning).

4. **Do NOT re-arm protection on failure.** Reconstructing each position's
   original stop geometry and placing replacement brackets mid-panic adds moving
   parts at exactly the moment fewer are wanted, and it needs state
   (`admin/flatten.rs` has none) that would have to be reconstructed from order
   history under time pressure. Per-instrument sequencing makes it unnecessary:
   an instrument whose close fails is the *only* instrument left exposed, and
   decision 5 names it out loud.

5. **Report honestly, with an exact status code and an exact field name.**
   `Summary` (`admin/http.rs:31-36`) returns `StatusCode::OK` even when `errors`
   is non-empty. That is deliberate per the comment at `admin/http.rs:28-30`
   ("`200` even on partial failure, since in a panic the operator must see
   exactly what happened rather than an opaque 500") — and it makes "partial
   disaster" and "success" indistinguishable to any client that checks
   `response.ok`. **The decision:**
   - `Summary` gains one field, **`unprotected: Vec<String>`** — the instrument
     ids whose protective orders were cancelled but whose close did **not**
     succeed. Always present; `[]` when nothing is unprotected. Plain instrument
     ids, not objects: the *reason* is already in `errors[]` keyed on the same
     `instrument_id`, and the one fact an operator needs in the next ten seconds
     is *which symbols are naked*.
   - `/admin/panic` returns **`500 Internal Server Error`** when `errors` is
     non-empty, and `200 OK` otherwise. **The full detailed body is kept in both
     cases** — this is not the "opaque 500" the original comment rejected; it is
     the same body with a status a client cannot misread as success.
     `207 Multi-Status` was considered and rejected: it is a 2xx, so
     `response.ok` is `true` and `status.is_success()` passes, which is precisely
     the failure mode being fixed.
   - The status change and the non-empty `unprotected` array are **scoped to
     `/admin/panic`**. `/admin/orders/cancel-all` and
     `/admin/positions/flatten-all` keep returning 200 and always report
     `unprotected: []`: cancel-all leaving orders cancelled *is* what the
     operator asked for, and a failed flatten-all cancels nothing, so it strips
     no protection.

6. **Add a server-side idempotency guard on `/admin/panic`.** Two clicks a couple
   of seconds apart double-close today: the first sweep's closes are submitted
   but not yet filled-and-reconciled, so `db::net_positions`
   (`submit/db.rs:149-158`, `HAVING ... <> 0`) still reports the same non-zero
   nets and the second sweep submits a second full set of closes — taking a
   flattened long straight into a short.
   **CORRECTED 2026-07-30 — this describes what actually shipped, not the
   cooldown design originally planned in Task 5 below; that section is kept
   for its history but its "do not re-open" force is superseded by this
   paragraph.** Task 4 detached the sweep with `tokio::spawn` specifically so
   a client timeout cannot abort it mid-instrument, and that detachment
   changes the threat model a guard has to defend against: a cooldown lock
   held across the sweep's own `.await` would make a second, concurrent
   caller *block* on the mutex for the sweep's full duration (1.5–2 minutes,
   originally; now up to the recomputed TTL worst case) and only then be
   refused — and the real hazard is not two clicks a couple of seconds apart,
   it is an operator retrying after a proxy 504 while the *first* sweep is
   still running, unseen, on the server. What was built in
   `admin::panic_guard` is a **non-blocking in-flight guard**: a
   `std::sync::Mutex<Option<i64>>` holding the *start* timestamp of a sweep
   currently running (`None` means idle), never held across an `.await`, plus
   a TTL backstop (`PANIC_GUARD_TTL_NS`) for the one case Drop cannot cover —
   a task lost without ever running its destructors. A refused call runs
   **nothing**, is refused **immediately** rather than queued, and returns
   `409 Conflict` with `"code": "panic_in_progress"` (not `"panic_cooldown"`).
   Read `admin::panic_guard`'s module doc for the full reasoning behind this
   divergence. **In-memory, no migration** — see Global Constraints and
   Risks.

## Global Constraints

Every task's requirements implicitly include this section.

- **Money is never a float** (CLAUDE.md principle #4). Every quantity is a
  `rust_decimal::Decimal` in code and a decimal string on the wire. Nothing in
  this plan parses, formats, or compares a size as `f64`. `net_qty` flows from
  `db::net_positions` as `Decimal` and reaches the wire via
  `qty.to_string()` — the `Decimal`'s own rendering, scale preserved, never
  rounded.
- **One order path** (CLAUDE.md principle #2). Every close still flows through
  `crate::submit::http::submit_order` — write-ahead → risk → paced Alpaca —
  exactly as `flatten_one` already does. **No new route to the broker.** The only
  broker calls this plan adds are `list_open_orders_for_symbol` and
  `cancel_order_by_id`, which create no orders.
- **Broker-side protection is the only protection** (CLAUDE.md principle #6).
  Any code path that cancels a bracket/OCO leg owns the obligation to close that
  position or say it did not.
- **Never leave a position unprotected without saying so.** Any path that cancels
  protection must either complete the close or report that instrument in
  `unprotected`. Over-reporting is the correct bias: an instrument whose close
  failed is reported unprotected even if its cancel step found zero orders to
  cancel (it was already unprotected, and saying so is still true and useful).
- **Additive only.** No proto change, no topic rename, no SQL migration, no
  mutation of a published schema or an existing golden fixture. `Summary` gains
  one always-present field; nothing outside `services/core-api/src/admin/`
  consumes that type (verified: no reference in `web/`, `services/web-ui/`, or
  elsewhere in core-api).
- **core-api only — no UI.** Branch 5's panic screen is a separate slice that
  this plan unblocks. `services/web-ui/` and `web/` are not touched.
- **The paced client is shared and per-instrument cancel costs more calls.**
  `AdminState` holds the same `SubmitState` the D submit routes use, so every
  broker call in a panic goes through **one** `Arc<TradingClient>` and **one**
  `RateGate` (`admin/http.rs:20-26`, `submit/alpaca.rs:178-196`; paper is roughly
  200 req/min). Today a panic costs 1 account-wide DELETE + (1 position read + 1
  place) per instrument. After this change it costs (1 open-orders list + N
  cancels + 1 position read + 1 place) per instrument. **That is the right
  trade** — a slower panic that leaves at most one position exposed beats a fast
  one that exposes all of them — but it is a real latency change, so
  `panic_all` logs per-instrument progress at `info` (Task 3) and an operator
  watching a spinner can see it working in the core-api log.
- **Verification gates, run BARE.** `cargo test --workspace`,
  `cargo fmt --all --check`, and
  `cargo clippy --workspace --all-targets -- -D warnings`. **Check the bare exit
  code.** Never pipe any of them to `tail`, `head`, or `echo` — the pipe's exit
  status masks the command's, and a fmt-dirty commit has reached `main` in this
  repo exactly that way.
- **Stage explicit paths only — never `git add -A` or `git add .`** (tracked
  `.env.example` holds real secrets).
- **No secrets in code, logs, or manifests.** Nothing added here logs a
  credential, a cookie, or a request body. Broker error strings reaching the
  response body are already the established shape in this module
  (`admin/flatten.rs:106-111`) and stay behind `require_auth` + `require_admin`.
- Conventional commits, one commit per task.

---

### Task 1: Extract the per-instrument cancel core into `submit/cancel_scope.rs`

**The machinery this fix needs already exists** — it is inlined in
`cancel_orders_for_instrument` (`services/core-api/src/submit/http.rs:232-279`),
the handler behind `POST /positions/{instrument_id}/cancel-orders`. It resolves
the instrument, calls `st.client.list_open_orders_for_symbol(&symbol)`, filters
with the pure `ids_to_cancel_for_symbol`, and calls
`st.client.cancel_order_by_id(id)` per id counting `canceled` / `failed`. The
panic path needs exactly that. Copying it would give this repo two
implementations that drift; this task extracts it so there is one.

**THE SYMBOL TRAP — get this wrong and the entire fix silently does nothing.**

`cancel_orders_for_instrument` cancels against `alpaca_venue.symbol`, the
**slashed**, submission-time symbol — its own comment says so
(`submit/http.rs:248-250`: *"The slashed submission-time symbol (matches
`order.rs::build_alpaca_order`), NOT the slashless `order_stream_symbol` used for
position lookups"*). `flatten_one` (`admin/flatten.rs:131`) uses
`crate::submit::http::position_lookup_symbol(alpaca_venue)`, the **slashless**
symbol, for its position lookup. For crypto these are **different strings**:
`position_lookup_symbol` returns `venue.order_stream_symbol` when present
(`submit/http.rs:546-551`), and the registry gives `BTC-USD.X` a `symbol` of
`BTC/USD` and an `order_stream_symbol` of `BTCUSD` — pinned by the existing test
`crypto_position_lookup_uses_slashless_stream_symbol`
(`submit/http.rs:558-564`). This is the LESSONS crypto slashless-symbol rule.

A cancel issued against the **slashless** symbol matches no open orders, returns
an empty list, cancels nothing, and reports **success**. The bracket legs stay
live, the flatten then sells into them, and the endpoint says everything worked.
The pure helper `cancel_scope_symbol` exists so that "which symbol does a cancel
use" is a named, tested decision rather than a field access an implementer can
get wrong, and its test asserts the two symbols are **not equal** for crypto.

Behavior of the existing route is unchanged by this task. That is the point: it
is a pure extraction, reviewable on its own.

**Files:**
- Create: `services/core-api/src/submit/cancel_scope.rs`
- Modify: `services/core-api/src/submit/mod.rs` (declare `pub mod cancel_scope;`)
- Modify: `services/core-api/src/submit/http.rs` (remove `OpenOrderRef` +
  `ids_to_cancel_for_symbol` and their two tests; rewrite
  `cancel_orders_for_instrument` to call the new module)
- Modify: `services/core-api/src/submit/alpaca.rs:395` (doc comment pointing at
  the moved function)
- Test: `services/core-api/src/submit/cancel_scope.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `contracts::registry::Venue`,
  `crate::submit::alpaca::{TradingClient, VendorError}`,
  `crate::submit::http::position_lookup_symbol` (test only).
- Produces, used by Task 3:
  - `crate::submit::cancel_scope::cancel_scope_symbol(venue: &contracts::registry::Venue) -> String`
  - `crate::submit::cancel_scope::CancelTally { canceled: usize, failed: usize }`
    — derives `Debug, Clone, Copy, Default, PartialEq, Eq, Serialize`
  - `crate::submit::cancel_scope::ids_to_cancel_for_symbol(raw_orders: &[Box<serde_json::value::RawValue>], target_symbol: &str) -> Vec<String>`
    (`pub(crate)`, moved verbatim)
  - `crate::submit::cancel_scope::cancel_open_orders_for_symbol(client: &TradingClient, symbol: &str, instrument_id: &str) -> Result<(CancelTally, Vec<String>), VendorError>`
    — the `Vec<String>` is the broker order ids that were **actually** cancelled.

- [ ] **Step 1: Write the failing tests**

Create `services/core-api/src/submit/cancel_scope.rs` containing only the test
module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::http::position_lookup_symbol;
    use contracts::registry::Registry;

    #[test]
    fn a_cancel_uses_the_slashed_submission_symbol_not_the_position_symbol() {
        // THE SYMBOL TRAP. A cancel issued against the SLASHLESS symbol
        // (BTCUSD) matches no open orders at Alpaca, cancels nothing, and
        // reports success -- leaving the bracket legs live while the flatten
        // sells into them. The two strings must stay distinguishable, and this
        // module must always pick the slashed one.
        let reg = Registry::load_default().unwrap();
        let v = reg.get("BTC-USD.X").unwrap().venues.get("alpaca").unwrap();
        assert_eq!(cancel_scope_symbol(v), "BTC/USD");
        assert_eq!(position_lookup_symbol(v), "BTCUSD");
        assert_ne!(
            cancel_scope_symbol(v),
            position_lookup_symbol(v),
            "crypto cancel and position symbols must differ -- if they ever \
             converge, re-read this module's doc before deleting this test"
        );
    }

    #[test]
    fn an_equity_cancel_symbol_is_the_plain_symbol() {
        let reg = Registry::load_default().unwrap();
        let v = reg.get("AAPL.US").unwrap().venues.get("alpaca").unwrap();
        assert_eq!(cancel_scope_symbol(v), "AAPL");
        // For equities the two happen to coincide; that coincidence is exactly
        // why the crypto case above is the one that catches the bug.
        assert_eq!(position_lookup_symbol(v), "AAPL");
    }

    #[test]
    fn ids_to_cancel_for_symbol_returns_only_the_target_symbols_order_ids() {
        let raw: Vec<Box<serde_json::value::RawValue>> = vec![
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-aapl-1","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap(),
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-msft-1","symbol":"MSFT","status":"new"}"#.to_string(),
            )
            .unwrap(),
        ];
        let ids = ids_to_cancel_for_symbol(&raw, "AAPL");
        assert_eq!(ids, vec!["order-aapl-1".to_string()]);
    }

    #[test]
    fn ids_to_cancel_for_symbol_skips_a_malformed_element_not_the_batch() {
        // Valid JSON (a bare string), but not an order object -- RawValue::from_string
        // requires syntactically valid JSON, so the malformed fixture must be
        // semantically wrong (not deserializable into OpenOrderRef) rather than
        // syntactically invalid JSON.
        let raw: Vec<Box<serde_json::value::RawValue>> = vec![
            serde_json::value::RawValue::from_string("\"not an object\"".to_string()).unwrap(),
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-aapl-1","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap(),
        ];
        let ids = ids_to_cancel_for_symbol(&raw, "AAPL");
        assert_eq!(ids, vec!["order-aapl-1".to_string()]);
    }

    #[test]
    fn ids_to_cancel_for_symbol_ignores_an_element_with_an_empty_id() {
        // A cancel keyed on "" would hit DELETE /v2/orders/ -- the account-wide
        // endpoint -- which is the exact blast radius this module exists to
        // avoid. The filter must drop it.
        let raw: Vec<Box<serde_json::value::RawValue>> =
            vec![serde_json::value::RawValue::from_string(
                r#"{"id":"","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap()];
        assert!(ids_to_cancel_for_symbol(&raw, "AAPL").is_empty());
    }

    #[test]
    fn an_empty_tally_is_the_default() {
        assert_eq!(
            CancelTally::default(),
            CancelTally {
                canceled: 0,
                failed: 0
            }
        );
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p core-api submit::cancel_scope`
Expected: FAIL — `error[E0433]: failed to resolve: could not find 'cancel_scope' in 'submit'`; the module is not declared and neither `cancel_scope_symbol`, `ids_to_cancel_for_symbol`, nor `CancelTally` exists there.

- [ ] **Step 3: Write the module**

Prepend to `services/core-api/src/submit/cancel_scope.rs`:

```rust
//! Symbol-scoped (per-instrument) order cancellation — the ONE implementation,
//! shared by `POST /positions/{instrument_id}/cancel-orders`
//! (`submit::http::cancel_orders_for_instrument`) and the admin panic sweep
//! (`admin::panic`).
//!
//! Cancellation is not on the order path: a cancel creates no order, so
//! CLAUDE.md principle #2 does not apply and these calls go direct to the
//! broker. They are still `RateGate`-paced like every other broker call, via
//! the one shared `TradingClient`.
//!
//! # The symbol trap
//!
//! **A cancel is issued against the SLASHED, submission-time venue symbol**
//! (`Venue::symbol`, e.g. `BTC/USD`) — the same string
//! `submit::order::build_alpaca_order` submits with. It is **not** the
//! slashless `order_stream_symbol` (`BTCUSD`) that
//! `submit::http::position_lookup_symbol` returns for position lookups. The two
//! differ for every crypto instrument (the LESSONS crypto slashless-symbol
//! rule), and they coincide for equities, which is why only a crypto test
//! catches a mix-up.
//!
//! Getting this wrong fails **silently and dangerously**: Alpaca returns an
//! empty open-orders list for the wrong symbol, this module cancels nothing,
//! reports success, and the caller proceeds believing the instrument's
//! protective bracket legs are gone when they are still resting. In the panic
//! sweep that means a market close racing a live stop — both can fill, and the
//! position ends up short. [`cancel_scope_symbol`] exists so the choice is a
//! named, tested decision rather than a field access.
//!
//! # Never account-wide
//!
//! `TradingClient::cancel_all_orders` (`DELETE /v2/orders`) cancels **every**
//! open order in the account, including the broker-held bracket/OCO legs that
//! are the only protection every bot position has (CLAUDE.md principle #6). It
//! has exactly one legitimate caller — `admin::cancel`, the explicit
//! `/admin/orders/cancel-all` button. Nothing that intends to touch one
//! instrument may use it.

use contracts::registry::Venue;
use serde::{Deserialize, Serialize};

use super::alpaca::{TradingClient, VendorError};

/// The venue symbol a CANCEL must be issued against: the **slashed**,
/// submission-time symbol. See this module's doc for why this is a named
/// function and not `venue.symbol.clone()` at each call site.
pub fn cancel_scope_symbol(venue: &Venue) -> String {
    venue.symbol.clone()
}

/// Per-instrument cancel counts. `failed` is non-zero when the broker refused
/// one or more individual cancels; the sweep continues regardless, because a
/// single un-cancellable order must not stop the other cancels from happening.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CancelTally {
    pub canceled: usize,
    pub failed: usize,
}

/// Minimal shape of a raw `GET /v2/orders` element: just enough to re-check
/// the symbol and read the id. Vendor JSON is untrusted intermediate data.
#[derive(Deserialize)]
struct OpenOrderRef {
    #[serde(default)]
    id: String,
    #[serde(default)]
    symbol: String,
}

/// Filter raw `GET /v2/orders` objects to just the ids belonging to
/// `target_symbol` — re-validates the vendor's own query-level symbol filter
/// rather than trusting it alone. A malformed element is skipped, never fails
/// the batch. An empty `id` is dropped: `DELETE /v2/orders/` with an empty id
/// is the account-wide endpoint, which is the exact blast radius this module
/// exists to avoid.
pub(crate) fn ids_to_cancel_for_symbol(
    raw_orders: &[Box<serde_json::value::RawValue>],
    target_symbol: &str,
) -> Vec<String> {
    raw_orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<OpenOrderRef>(raw.get()).ok())
        .filter(|o| o.symbol == target_symbol && !o.id.is_empty())
        .map(|o| o.id)
        .collect()
}

/// Cancel every open broker order on ONE venue symbol.
///
/// `symbol` must come from [`cancel_scope_symbol`]. `instrument_id` is for
/// logging only — it never reaches the broker.
///
/// Returns the tally **and the broker order ids that were actually cancelled**,
/// so a caller building an audit summary reports only real cancellations. The
/// `Err` arm is reserved for a failure of the open-orders *listing*: if the
/// caller cannot even learn what is resting, it must not assume the instrument
/// is now unencumbered. Individual cancel failures are counted in
/// `tally.failed`, not propagated — one stuck order must not prevent the rest
/// from being cancelled.
pub async fn cancel_open_orders_for_symbol(
    client: &TradingClient,
    symbol: &str,
    instrument_id: &str,
) -> Result<(CancelTally, Vec<String>), VendorError> {
    let raw_orders = client.list_open_orders_for_symbol(symbol).await?;
    let ids = ids_to_cancel_for_symbol(&raw_orders, symbol);
    let mut tally = CancelTally::default();
    let mut canceled_ids = Vec::with_capacity(ids.len());
    for id in ids {
        match client.cancel_order_by_id(&id).await {
            Ok(()) => {
                tally.canceled += 1;
                canceled_ids.push(id);
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    broker_order_id = %id,
                    instrument_id,
                    symbol,
                    "cancel_order_by_id failed"
                );
                tally.failed += 1;
            }
        }
    }
    Ok((tally, canceled_ids))
}
```

- [ ] **Step 4: Declare the module**

In `services/core-api/src/submit/mod.rs`, add `pub mod cancel_scope;` so the
list reads (alphabetical, matching the existing order):

```rust
pub mod alpaca;
pub mod cancel_scope;
pub mod client_id;
pub mod close;
pub mod config;
pub mod context;
pub mod db;
pub mod http;
pub mod order;
pub mod orders;
pub mod reject;
```

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p core-api submit::cancel_scope`
Expected: PASS, 6 tests.

- [ ] **Step 6: Remove the now-duplicated code from `submit/http.rs`**

In `services/core-api/src/submit/http.rs`, delete this whole block (lines
205-227 at HEAD) — the doc comment, the `OpenOrderRef` struct, and
`ids_to_cancel_for_symbol`:

```rust
/// Filter raw `GET /v2/orders` objects to just the ids belonging to
/// `target_symbol` — re-validates the vendor's own query-level symbol filter
/// rather than trusting it alone (vendor JSON is untrusted intermediate
/// data). A malformed element is skipped, never fails the batch.
#[derive(serde::Deserialize)]
struct OpenOrderRef {
    #[serde(default)]
    id: String,
    #[serde(default)]
    symbol: String,
}

pub(crate) fn ids_to_cancel_for_symbol(
    raw_orders: &[Box<serde_json::value::RawValue>],
    target_symbol: &str,
) -> Vec<String> {
    raw_orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<OpenOrderRef>(raw.get()).ok())
        .filter(|o| o.symbol == target_symbol && !o.id.is_empty())
        .map(|o| o.id)
        .collect()
}
```

Then delete these two tests from that file's `mod tests` block (they moved to
`cancel_scope.rs` in Step 1):

```rust
    #[test]
    fn ids_to_cancel_for_symbol_returns_only_the_target_symbols_order_ids() {
        let raw: Vec<Box<serde_json::value::RawValue>> = vec![
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-aapl-1","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap(),
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-msft-1","symbol":"MSFT","status":"new"}"#.to_string(),
            )
            .unwrap(),
        ];
        let ids = ids_to_cancel_for_symbol(&raw, "AAPL");
        assert_eq!(ids, vec!["order-aapl-1".to_string()]);
    }

    #[test]
    fn ids_to_cancel_for_symbol_skips_a_malformed_element_not_the_batch() {
        // Valid JSON (a bare string), but not an order object — RawValue::from_string
        // requires syntactically valid JSON, so the malformed fixture must be
        // semantically wrong (not deserializable into OpenOrderRef) rather than
        // syntactically invalid JSON.
        let raw: Vec<Box<serde_json::value::RawValue>> = vec![
            serde_json::value::RawValue::from_string("\"not an object\"".to_string()).unwrap(),
            serde_json::value::RawValue::from_string(
                r#"{"id":"order-aapl-1","symbol":"AAPL","status":"new"}"#.to_string(),
            )
            .unwrap(),
        ];
        let ids = ids_to_cancel_for_symbol(&raw, "AAPL");
        assert_eq!(ids, vec!["order-aapl-1".to_string()]);
    }
```

- [ ] **Step 7: Rewrite `cancel_orders_for_instrument` to use the shared core**

In `services/core-api/src/submit/http.rs`, replace the whole function (lines
229-279 at HEAD, doc comment included) with:

```rust
/// Symbol-scoped cancel: `POST /positions/{instrument_id}/cancel-orders`
/// touches ONLY that one instrument's resting orders. The mechanics live in
/// `submit::cancel_scope`, shared with the admin panic sweep so the two can
/// never drift — read that module's doc before changing anything here,
/// especially the slashed-vs-slashless symbol rule.
///
/// Returns **200 even when `failed > 0`**: the operator needs the counts, and a
/// partial cancel is not a server error. A non-zero `failed` is an error state
/// for the caller to render.
async fn cancel_orders_for_instrument(
    State(st): State<SubmitState>,
    Path(instrument_id): Path<String>,
) -> axum::response::Response {
    let Some(inst) = st.registry.get(&instrument_id) else {
        return err(
            StatusCode::NOT_FOUND,
            format!("unknown instrument {instrument_id}"),
        );
    };
    let Some(alpaca_venue) = inst.venues.get("alpaca") else {
        return err(
            StatusCode::NOT_FOUND,
            format!("no alpaca venue for {instrument_id}"),
        );
    };
    let symbol = crate::submit::cancel_scope::cancel_scope_symbol(alpaca_venue);

    match crate::submit::cancel_scope::cancel_open_orders_for_symbol(
        &st.client,
        &symbol,
        &instrument_id,
    )
    .await
    {
        Ok((tally, _canceled_ids)) => (
            StatusCode::OK,
            Json(json!({
                "instrument_id": instrument_id,
                "canceled": tally.canceled,
                "failed": tally.failed,
            })),
        )
            .into_response(),
        Err(e) => err(
            StatusCode::BAD_GATEWAY,
            format!("list_open_orders_for_symbol: {e}"),
        ),
    }
}
```

- [ ] **Step 8: Correct the stale doc reference in `alpaca.rs`**

In `services/core-api/src/submit/alpaca.rs`, in the doc comment above
`list_open_orders_for_symbol` (line 395 at HEAD), replace:

```rust
    /// (`http::ids_to_cancel_for_symbol`) rather than trusting the vendor's own
```

with:

```rust
    /// (`cancel_scope::ids_to_cancel_for_symbol`) rather than trusting the vendor's own
```

- [ ] **Step 9: Run the whole core-api suite**

Run: `cargo test -p core-api`
Expected: PASS. The two moved tests now run under `submit::cancel_scope::tests`
instead of `submit::http::tests`; every other test is unchanged.

- [ ] **Step 10: Lint and commit**

Run: `cargo fmt --all --check` then
`cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Run each bare — never piped to `tail`/`head`/`echo`,
which masks the exit code. Clippy is what catches an import left unused in
`submit/http.rs` by Step 6.

```bash
git add services/core-api/src/submit/cancel_scope.rs \
        services/core-api/src/submit/mod.rs \
        services/core-api/src/submit/http.rs \
        services/core-api/src/submit/alpaca.rs
git commit -m "refactor(core-api): extract per-instrument cancel into submit::cancel_scope

The machinery the panic fix needs already existed, inlined in
cancel_orders_for_instrument. Extracting it means one implementation
instead of two that drift, and it gives the slashed-vs-slashless symbol
choice a name and a test.

That test is the load-bearing one. A cancel MUST use Venue::symbol
(BTC/USD), not the slashless order_stream_symbol (BTCUSD) that
position_lookup_symbol returns. Issued against the wrong one, Alpaca
returns an empty open-orders list, we cancel nothing, and report
success -- leaving the bracket legs live. The equity case coincides, so
only the crypto assertion catches it.

No behavior change: POST /positions/{id}/cancel-orders still returns 200
with the same counts, and still 502s when the listing call fails."
```

---

### Task 2: The pure panic report — `unprotected`, the status rule, and the fold

Everything this task adds is pure: no `await`, no I/O, no clock. It is the shape
of the answer, decided and tested before any sweep exists to produce it.

Three pieces:

1. **`Summary` gains `unprotected: Vec<String>`** (`admin/http.rs:31-36`). Always
   present, `[]` when empty. It is a plain list of instrument ids, not objects —
   the *reason* for each is already in `errors[]` under the same
   `instrument_id`, and duplicating it would create two places to keep in sync.
2. **`panic_status`** — the honest-reporting rule from settled decision 5, as a
   one-line pure function over `&Summary` so it is testable without a router.
3. **`fold_panic`** — the partition, a sibling of the two folds this module
   already has: `flatten::fold` (`admin/flatten.rs:71-87`) and
   `cancel::summarize` (`admin/cancel.rs:28-46`), both pure and both already
   unit-tested. This one is a third fold rather than a reuse of those two,
   because it is the only one that has to answer a question neither of them can:
   *which instruments did we strip protection from and then fail to close?*

The `unprotected` rule is deliberately **conservative**: an instrument is
reported unprotected whenever its close failed, regardless of what its cancel
step found. If the cancel found and killed real bracket legs, the position is
genuinely naked. If it found none, the position was *already* naked and saying so
is still true. If the cancel step itself errored, we do not know what is resting
and must not claim safety. Over-reporting costs an operator one extra glance;
under-reporting costs them a stop they think exists.

`CanceledItem`, `FlattenedItem`, and `ErrorItem` gain a `PartialEq` derive in
this task. Purely additive, and it is what lets `fold_panic`'s tests assert on
whole values instead of a field at a time.

**Files:**
- Create: `services/core-api/src/admin/panic_report.rs`
- Modify: `services/core-api/src/admin/mod.rs` (declare `pub mod panic_report;`)
- Modify: `services/core-api/src/admin/http.rs` (`Summary.unprotected`,
  `panic_status`, tests)
- Modify: `services/core-api/src/admin/cancel.rs` (`PartialEq` on
  `CanceledItem`; `Summary` construction gains the new field)
- Modify: `services/core-api/src/admin/flatten.rs` (`PartialEq` on
  `FlattenedItem` and `ErrorItem`; `Summary` construction gains the new field)
- Test: `services/core-api/src/admin/panic_report.rs` and
  `services/core-api/src/admin/http.rs` (unit tests, same files)

**Interfaces:**
- Consumes: `crate::admin::cancel::CanceledItem`,
  `crate::admin::flatten::{ErrorItem, FlattenedItem}`.
- Produces, used by Tasks 3, 4 and 5:
  - `crate::admin::panic_report::InstrumentPanic { instrument_id: String, canceled_order_ids: Vec<String>, cancel_error: Option<String>, close: Result<FlattenedItem, String> }`
    — derives `Debug, Clone, PartialEq`
  - `crate::admin::panic_report::PanicReport { canceled: Vec<CanceledItem>, flattened: Vec<FlattenedItem>, errors: Vec<ErrorItem>, unprotected: Vec<String> }`
    — derives `Debug, Default, PartialEq`
  - `crate::admin::panic_report::fold_panic(outcomes: Vec<InstrumentPanic>) -> PanicReport`
  - `crate::admin::http::Summary` gains `pub unprotected: Vec<String>`
  - `crate::admin::http::panic_status(summary: &Summary) -> axum::http::StatusCode`

- [ ] **Step 1: Write the failing tests for `fold_panic`**

Create `services/core-api/src/admin/panic_report.rs` containing only the test
module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn flattened(instrument_id: &str) -> FlattenedItem {
        FlattenedItem {
            instrument_id: instrument_id.to_string(),
            qty: "10".to_string(),
            status: "submitted".to_string(),
            broker_order_id: Some("b1".to_string()),
        }
    }

    fn clean_close(instrument_id: &str, canceled: &[&str]) -> InstrumentPanic {
        InstrumentPanic {
            instrument_id: instrument_id.to_string(),
            canceled_order_ids: canceled.iter().map(|s| s.to_string()).collect(),
            cancel_error: None,
            close: Ok(flattened(instrument_id)),
        }
    }

    #[test]
    fn a_clean_sweep_reports_nothing_unprotected() {
        let report = fold_panic(vec![
            clean_close("AAPL.US", &["o1", "o2"]),
            clean_close("BTC-USD.X", &["o3"]),
        ]);
        assert_eq!(report.canceled.len(), 3);
        assert_eq!(report.canceled[0].broker_order_id, "o1");
        assert_eq!(report.canceled[0].status, "canceled");
        assert_eq!(report.flattened.len(), 2);
        assert!(report.errors.is_empty());
        assert!(
            report.unprotected.is_empty(),
            "every close succeeded, so nothing is naked"
        );
    }

    #[test]
    fn a_failed_close_names_the_instrument_as_unprotected() {
        // THE CASE THIS WHOLE PLAN EXISTS FOR. We cancelled AAPL's protective
        // legs and then could not close it. The operator has to be told which
        // symbol is sitting there with no stop.
        let report = fold_panic(vec![
            InstrumentPanic {
                instrument_id: "AAPL.US".to_string(),
                canceled_order_ids: vec!["o1".to_string()],
                cancel_error: None,
                close: Err("submit rejected (422): not_shortable".to_string()),
            },
            clean_close("BTC-USD.X", &["o2"]),
        ]);
        assert_eq!(report.unprotected, vec!["AAPL.US".to_string()]);
        assert_eq!(report.flattened.len(), 1);
        assert_eq!(report.flattened[0].instrument_id, "BTC-USD.X");
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "flatten");
        assert_eq!(report.errors[0].instrument_id.as_deref(), Some("AAPL.US"));
        assert!(report.errors[0].error.contains("not_shortable"));
    }

    #[test]
    fn a_failed_close_is_unprotected_even_when_the_cancel_found_no_orders() {
        // Conservative on purpose: zero cancelled orders means the position was
        // ALREADY unprotected. Saying so is still true, and still the fact the
        // operator needs.
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "SOXL.US".to_string(),
            canceled_order_ids: Vec::new(),
            cancel_error: None,
            close: Err("nothing closeable".to_string()),
        }]);
        assert_eq!(report.unprotected, vec!["SOXL.US".to_string()]);
        assert!(report.canceled.is_empty());
    }

    #[test]
    fn a_cancel_error_is_reported_against_its_instrument_not_the_account() {
        // The old account-wide cancel could only ever emit instrument_id: None.
        // Per-instrument sequencing means every cancel failure has a symbol,
        // and an operator reading errors[] can act on it.
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "ETH-USD.X".to_string(),
            canceled_order_ids: Vec::new(),
            cancel_error: Some("list_open_orders_for_symbol: alpaca returned 500: x".to_string()),
            close: Ok(flattened("ETH-USD.X")),
        }]);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "cancel");
        assert_eq!(report.errors[0].instrument_id.as_deref(), Some("ETH-USD.X"));
        assert!(
            report.unprotected.is_empty(),
            "the close still succeeded, so the position is flat, not naked"
        );
    }

    #[test]
    fn a_cancel_error_and_a_failed_close_produce_two_errors_and_one_unprotected() {
        let report = fold_panic(vec![InstrumentPanic {
            instrument_id: "AAPL.US".to_string(),
            canceled_order_ids: vec!["o1".to_string()],
            cancel_error: Some("1 of 2 scoped cancels failed on AAPL".to_string()),
            close: Err("submit rejected (502): place_order".to_string()),
        }]);
        assert_eq!(report.errors.len(), 2);
        assert_eq!(report.errors[0].scope, "cancel");
        assert_eq!(report.errors[1].scope, "flatten");
        // The cancel partially succeeded, so the ids it DID kill are still
        // reported -- the audit row must not under-report real cancellations.
        assert_eq!(report.canceled.len(), 1);
        assert_eq!(report.unprotected, vec!["AAPL.US".to_string()]);
    }

    #[test]
    fn unprotected_preserves_sweep_order_and_does_not_deduplicate_across_instruments() {
        let report = fold_panic(vec![
            InstrumentPanic {
                instrument_id: "AAPL.US".to_string(),
                canceled_order_ids: Vec::new(),
                cancel_error: None,
                close: Err("a".to_string()),
            },
            clean_close("BTC-USD.X", &[]),
            InstrumentPanic {
                instrument_id: "SOXL.US".to_string(),
                canceled_order_ids: Vec::new(),
                cancel_error: None,
                close: Err("b".to_string()),
            },
        ]);
        assert_eq!(
            report.unprotected,
            vec!["AAPL.US".to_string(), "SOXL.US".to_string()]
        );
    }

    #[test]
    fn an_empty_sweep_folds_to_an_empty_report() {
        assert_eq!(fold_panic(Vec::new()), PanicReport::default());
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p core-api admin::panic_report`
Expected: FAIL — `error[E0433]: failed to resolve: could not find 'panic_report' in 'admin'`; neither `fold_panic`, `InstrumentPanic`, nor `PanicReport` exists.

- [ ] **Step 3: Write the module**

Prepend to `services/core-api/src/admin/panic_report.rs`:

```rust
//! The pure shape of a panic sweep's answer.
//!
//! `admin::panic` produces one [`InstrumentPanic`] per position it touched;
//! this module folds them into the [`PanicReport`] that becomes the HTTP body
//! and the `admin_actions` audit row. No I/O, no clock, no broker — so the rule
//! that decides *which instruments an operator is told are naked* is a unit
//! test, not something inferred from a live sweep.
//!
//! A sibling of the two folds this module already has —
//! `flatten::fold` and `cancel::summarize` — and deliberately a third one
//! rather than a reuse of either, because it is the only one that can answer
//! the question that matters here: which instruments did we strip protection
//! from and then fail to close?
//!
//! # `unprotected` is conservative on purpose
//!
//! An instrument lands in [`PanicReport::unprotected`] whenever its close
//! failed, whatever its cancel step found:
//!
//! - Cancel killed real bracket/OCO legs, close failed → genuinely naked.
//! - Cancel found nothing, close failed → the position was *already* naked;
//!   saying so is still true and still actionable.
//! - Cancel itself errored, close failed → we do not know what is resting, so
//!   we must not imply safety.
//!
//! Over-reporting costs an operator a glance. Under-reporting costs them a stop
//! they believe exists. That asymmetry is the whole design (CLAUDE.md
//! principle #6).

use super::cancel::CanceledItem;
use super::flatten::{ErrorItem, FlattenedItem};

/// What happened to one instrument during a panic sweep: what its scoped
/// cancel did, and whether its close succeeded.
#[derive(Debug, Clone, PartialEq)]
pub struct InstrumentPanic {
    pub instrument_id: String,
    /// Broker order ids this instrument's **scoped** cancel actually cancelled.
    /// Only real cancellations, so the audit row never over-reports.
    pub canceled_order_ids: Vec<String>,
    /// Set when the cancel step could not fully complete: the open-orders
    /// listing failed, the instrument did not resolve, or one or more
    /// individual cancels were refused.
    pub cancel_error: Option<String>,
    /// The close outcome. `Err` means this position may now be **unprotected**.
    pub close: Result<FlattenedItem, String>,
}

/// The folded answer. `unprotected` carries instrument ids only — the reason
/// for each is in `errors` under the same `instrument_id`, and duplicating it
/// would create two places to keep in sync.
#[derive(Debug, Default, PartialEq)]
pub struct PanicReport {
    pub canceled: Vec<CanceledItem>,
    pub flattened: Vec<FlattenedItem>,
    pub errors: Vec<ErrorItem>,
    pub unprotected: Vec<String>,
}

/// Partition per-instrument outcomes into the report shape, preserving sweep
/// order throughout so the response reads in the order the sweep ran.
pub fn fold_panic(outcomes: Vec<InstrumentPanic>) -> PanicReport {
    let mut report = PanicReport::default();
    for outcome in outcomes {
        for broker_order_id in outcome.canceled_order_ids {
            report.canceled.push(CanceledItem {
                broker_order_id,
                status: "canceled".to_string(),
            });
        }
        if let Some(error) = outcome.cancel_error {
            report.errors.push(ErrorItem {
                scope: "cancel".to_string(),
                instrument_id: Some(outcome.instrument_id.clone()),
                error,
            });
        }
        match outcome.close {
            Ok(item) => report.flattened.push(item),
            Err(error) => {
                report.errors.push(ErrorItem {
                    scope: "flatten".to_string(),
                    instrument_id: Some(outcome.instrument_id.clone()),
                    error,
                });
                report.unprotected.push(outcome.instrument_id);
            }
        }
    }
    report
}
```

- [ ] **Step 4: Add the `PartialEq` derives the report needs**

In `services/core-api/src/admin/cancel.rs`, replace:

```rust
#[derive(Debug, Clone, Serialize)]
pub struct CanceledItem {
```

with:

```rust
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanceledItem {
```

In `services/core-api/src/admin/flatten.rs`, replace:

```rust
#[derive(Debug, Clone, Serialize)]
pub struct FlattenedItem {
```

with:

```rust
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlattenedItem {
```

and replace:

```rust
/// One error entry in the admin summary — shared by cancel and flatten.
#[derive(Debug, Clone, Serialize)]
pub struct ErrorItem {
```

with:

```rust
/// One error entry in the admin summary — shared by cancel and flatten.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorItem {
```

- [ ] **Step 5: Declare the module**

In `services/core-api/src/admin/mod.rs`, add `pub mod panic_report;` so the
declarations read:

```rust
pub mod cancel;
pub mod db;
pub mod flatten;
pub mod guard;
pub mod http;
pub mod panic_report;
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cargo test -p core-api admin::panic_report`
Expected: PASS, 7 tests.

- [ ] **Step 7: Write the failing tests for `Summary.unprotected` and `panic_status`**

In `services/core-api/src/admin/http.rs`, append this test module at the end of
the file (the file has none today):

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::flatten::ErrorItem;

    #[test]
    fn a_clean_summary_is_200() {
        assert_eq!(panic_status(&Summary::default()), StatusCode::OK);
    }

    #[test]
    fn a_summary_with_errors_is_500_not_200() {
        // The bug this fixes: a panic that cancelled every protective order and
        // then failed to close a position used to answer 200, so a client
        // checking response.ok saw success. The body still carries every
        // detail -- this is not the "opaque 500" the module doc rejects, it is
        // the same body with a status a client cannot misread.
        let summary = Summary {
            errors: vec![ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: Some("AAPL.US".to_string()),
                error: "submit rejected (502)".to_string(),
            }],
            unprotected: vec!["AAPL.US".to_string()],
            ..Default::default()
        };
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn unprotected_is_always_present_on_the_wire_even_when_empty() {
        // The UI reads this field unconditionally; an absent key would make
        // "no unprotected positions" and "this server does not report them"
        // the same thing.
        let v = serde_json::to_value(Summary::default()).unwrap();
        let obj = v.as_object().expect("an object");
        assert!(obj.contains_key("unprotected"), "{v}");
        assert_eq!(v["unprotected"], serde_json::json!([]));
    }

    #[test]
    fn unprotected_serializes_the_instrument_ids_verbatim() {
        let summary = Summary {
            unprotected: vec!["AAPL.US".to_string(), "BTC-USD.X".to_string()],
            ..Default::default()
        };
        let v = serde_json::to_value(&summary).unwrap();
        assert_eq!(v["unprotected"], serde_json::json!(["AAPL.US", "BTC-USD.X"]));
    }
}
```

- [ ] **Step 8: Run the tests to verify they fail**

Run: `cargo test -p core-api admin::http`
Expected: FAIL — `cannot find function 'panic_status' in this scope`, and
`struct 'Summary' has no field named 'unprotected'`.

- [ ] **Step 9: Add the field and the status rule**

In `services/core-api/src/admin/http.rs`, replace the `Summary` declaration and
its doc comment:

```rust
/// The response envelope every `/admin/*` endpoint returns — `200` even on
/// partial failure, since in a panic the operator must see exactly what
/// happened rather than an opaque 500.
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub canceled: Vec<cancel::CanceledItem>,
    pub flattened: Vec<flatten::FlattenedItem>,
    pub errors: Vec<flatten::ErrorItem>,
}
```

with:

```rust
/// The response envelope every `/admin/*` endpoint returns.
///
/// `/admin/orders/cancel-all` and `/admin/positions/flatten-all` answer `200`
/// even on partial failure, since the operator must see exactly what happened
/// rather than an opaque 500. Neither can strip protection it then fails to
/// replace: cancel-all leaving orders cancelled is precisely what was asked
/// for, and a failed flatten cancels nothing.
///
/// **`/admin/panic` is different** — it cancels each instrument's protective
/// bracket/OCO legs on the way to closing it, so a partial failure can leave a
/// real position with no stop. It uses [`panic_status`]: `200` when `errors` is
/// empty, `500` when it is not, **carrying this same full body either way**.
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub canceled: Vec<cancel::CanceledItem>,
    pub flattened: Vec<flatten::FlattenedItem>,
    pub errors: Vec<flatten::ErrorItem>,
    /// Instrument ids whose protective orders were cancelled and whose close
    /// did **not** succeed — positions that may be sitting with no
    /// broker-held stop right now (CLAUDE.md principle #6). Always present;
    /// `[]` when nothing is unprotected. The reason for each is in `errors`
    /// under the same `instrument_id`.
    ///
    /// Only `/admin/panic` ever populates this. The other two endpoints always
    /// report `[]`.
    pub unprotected: Vec<String>,
}

/// The status `/admin/panic` answers with: `200` on a clean sweep, `500` when
/// anything went wrong.
///
/// A 2xx here would be a lie a client cannot detect. `207 Multi-Status` was
/// considered and rejected for exactly that reason — it is a 2xx, so
/// `response.ok` is `true` and `StatusCode::is_success()` passes, which is the
/// failure mode this exists to remove. The detailed body is preserved in both
/// cases, so an operator loses nothing.
pub fn panic_status(summary: &Summary) -> StatusCode {
    if summary.errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}
```

- [ ] **Step 10: Fix the two other `Summary` constructions**

In `services/core-api/src/admin/cancel.rs`, in `handler`, replace:

```rust
    let summary = Summary {
        canceled,
        flattened: Vec::new(),
        errors,
    };
```

with:

```rust
    let summary = Summary {
        canceled,
        flattened: Vec::new(),
        errors,
        // Cancel-all cancels protection on purpose and closes nothing, so
        // "unprotected" is not a partial-failure signal here — it is the whole
        // point of the button. Always empty; see `Summary`'s doc.
        unprotected: Vec::new(),
    };
```

In `services/core-api/src/admin/flatten.rs`, in `handler`, replace:

```rust
    let summary = Summary {
        canceled: Vec::new(),
        flattened,
        errors,
    };
```

with:

```rust
    let summary = Summary {
        canceled: Vec::new(),
        flattened,
        errors,
        // Flatten-all cancels nothing, so a failed close here leaves whatever
        // protection was already resting exactly where it was. Always empty;
        // see `Summary`'s doc.
        unprotected: Vec::new(),
    };
```

- [ ] **Step 11: Run the tests to verify they pass**

Run: `cargo test -p core-api admin`
Expected: PASS — the 4 new `admin::http` tests, the 7 new `admin::panic_report`
tests, and every pre-existing `admin::cancel`, `admin::flatten`, and
`admin::guard` test.

- [ ] **Step 12: Lint and commit**

Run: `cargo fmt --all --check` then
`cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

```bash
git add services/core-api/src/admin/panic_report.rs \
        services/core-api/src/admin/mod.rs \
        services/core-api/src/admin/http.rs \
        services/core-api/src/admin/cancel.rs \
        services/core-api/src/admin/flatten.rs
git commit -m "feat(core-api): honest panic reporting -- unprotected[] and a 500 on errors

Summary gains an always-present unprotected[] naming the instruments whose
protective orders were cancelled and whose close then failed, and
panic_status makes /admin/panic answer 500 -- with the full body, not an
opaque one -- whenever errors is non-empty. A 200 made partial disaster
and success indistinguishable to any client checking response.ok; 207 was
rejected because it is still a 2xx.

fold_panic is pure and conservative: a failed close reports the instrument
unprotected regardless of what its cancel found. Over-reporting costs a
glance, under-reporting costs a stop the operator believes exists.

cancel-all and flatten-all keep their 200 and always report []."
```

---

### Task 3: `admin/panic.rs` — the sequenced per-instrument sweep

This is the fix. `panic_all` walks the ledger's non-zero net positions and, for
each one in turn: cancels **only that instrument's** resting orders, then closes
**that** position, then moves on. The naked window shrinks from "every position,
for the whole flatten" to "one position, for one round trip", and a failure
leaves every other position still protected.

Ordering within an instrument is **cancel then close**, never the reverse — see
settled decision 2. Cancelling first also frees held quantity, so the
`position_qty_available` read inside `flatten_one` sees a number that is not
depressed by a resting protective sell.

**The close still goes through `flatten::flatten_one` unchanged.** That function
already resolves the instrument, sizes side-aware via `close::closeable_side_qty`
(long sells `min(ledger, available)`, short buys `abs(ledger)`), builds an
emergency close via `build_emergency_close` (`is_emergency = true`, crypto forced
to GTC), and routes it through D's submit path — which is what keeps the
one-order-path rule. It only needs to become visible outside its module.

`scoped_cancel` resolves the instrument a second time (`flatten_one` resolves it
too). That duplication is deliberate: registry resolution is an in-memory
`HashMap` lookup, and keeping `flatten_one` untouched means
`/admin/positions/flatten-all` cannot regress from this task.

Per-instrument `tracing::info!` lines are not decoration. Per-instrument
cancelling costs more broker calls against one shared `RateGate` (see Global
Constraints), so a panic across many instruments takes meaningfully longer than
the old single account-wide DELETE. An operator staring at a spinner needs to be
able to see progress in the core-api log.

**Files:**
- Create: `services/core-api/src/admin/panic.rs`
- Modify: `services/core-api/src/admin/mod.rs` (declare `pub mod panic;`)
- Modify: `services/core-api/src/admin/flatten.rs` (make `flatten_one`
  `pub(crate)`)
- Test: `services/core-api/src/admin/panic.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `crate::admin::panic_report::{fold_panic, InstrumentPanic, PanicReport}`,
  `crate::admin::flatten::flatten_one`,
  `crate::submit::cancel_scope::{cancel_open_orders_for_symbol, cancel_scope_symbol}`,
  `crate::submit::{db, SubmitState}`, `rust_decimal::Decimal`.
- Produces, used by Tasks 4 and 5:
  - `crate::admin::panic::panic_all(st: &crate::submit::SubmitState) -> crate::admin::panic_report::PanicReport`
  - `crate::admin::panic::enumeration_failure(error: String) -> crate::admin::panic_report::PanicReport`
    (`pub(crate)`, pure)

- [ ] **Step 1: Write the failing test**

The sweep itself is broker- and database-bound and has no fake to run against in
this repo (see "Live verification" and Risks). What *is* testable without I/O is
the one branch that produces a report without touching either: an enumeration
failure. Its behavior is load-bearing — if `db::net_positions` fails we know
nothing about the book, so the sweep must report an error (and therefore a 500)
rather than an empty, clean-looking success.

Create `services/core-api/src/admin/panic.rs` containing only the test module
for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::http::{panic_status, Summary};
    use axum::http::StatusCode;

    #[test]
    fn an_enumeration_failure_reports_an_error_not_a_clean_empty_sweep() {
        // If we cannot read the ledger we know nothing about the book. An
        // empty PanicReport would serialize as a clean success and tell the
        // operator every position is fine.
        let report = enumeration_failure("net_positions: connection closed".to_string());
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].scope, "flatten");
        assert_eq!(report.errors[0].instrument_id, None);
        assert!(report.errors[0].error.contains("net_positions"));
        assert!(report.canceled.is_empty());
        assert!(report.flattened.is_empty());
    }

    #[test]
    fn an_enumeration_failure_answers_500() {
        // No instrument ids are known, so `unprotected` is necessarily empty --
        // the non-empty `errors` is what must keep this off a 200.
        let report = enumeration_failure("net_positions: connection closed".to_string());
        assert!(report.unprotected.is_empty());
        let summary = Summary {
            canceled: report.canceled,
            flattened: report.flattened,
            errors: report.errors,
            unprotected: report.unprotected,
        };
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p core-api admin::panic::`
Expected: FAIL — `error[E0433]: failed to resolve: could not find 'panic' in 'admin'`; `enumeration_failure` does not exist.

(The trailing `::` keeps the filter off `admin::panic_report`.)

- [ ] **Step 3: Make `flatten_one` visible to the panic module**

In `services/core-api/src/admin/flatten.rs`, replace:

```rust
async fn flatten_one(
    st: &SubmitState,
    instrument_id: &str,
    net_qty: Decimal,
) -> Result<FlattenedItem, String> {
```

with:

```rust
pub(crate) async fn flatten_one(
    st: &SubmitState,
    instrument_id: &str,
    net_qty: Decimal,
) -> Result<FlattenedItem, String> {
```

Nothing else in that function changes. `admin::panic` calls it **after** that
instrument's scoped cancel; `flatten_all` keeps calling it exactly as before.

- [ ] **Step 4: Write the module**

Prepend to `services/core-api/src/admin/panic.rs`:

```rust
//! The panic sweep: per-instrument **cancel-then-close**, sequenced.
//!
//! # Why this is not cancel-all followed by flatten-all
//!
//! It used to be. `panic_handler` called `cancel::cancel_all` — Alpaca's
//! account-wide `DELETE /v2/orders` — and then `flatten::flatten_all`. The
//! account-wide cancel kills **every** open order, including the broker-held
//! bracket/OCO legs that are the only protection every bot position has
//! (CLAUDE.md principle #6: never in-memory "mental stops"). `flatten_all` then
//! walked instruments sequentially, so **between those two calls every position
//! in the account was naked for the entire duration of the flatten** — and if
//! the flatten partially failed, those positions stayed naked while the
//! endpoint answered 200.
//!
//! Sequencing per instrument shrinks the exposure from "every position, for the
//! whole flatten" to "one position, for one round trip", and a failure on one
//! instrument leaves all the others still protected.
//!
//! # Cancel first, within an instrument
//!
//! Never the reverse. A resting protective stop-sell and a fresh market-sell
//! for the same position can **both** fill: the flatten takes the position to
//! zero and the stop then sells again, into a short. Cancelling first also
//! releases held quantity, so `flatten_one`'s `position_qty_available` read is
//! not depressed by the very order we are about to remove.
//!
//! # One order path
//!
//! The close is still `flatten::flatten_one`, which routes an emergency market
//! order through D's write-ahead → risk → paced-Alpaca path (CLAUDE.md
//! principle #2). Alpaca's `DELETE /v2/positions?cancel_orders=true` would do
//! all of this atomically broker-side and is **deliberately not used**: it
//! bypasses OMS and risk entirely and leaves the ledger blind to closes it
//! never saw.
//!
//! # Cost
//!
//! Every broker call here shares one paced `TradingClient`/`RateGate` (paper is
//! roughly 200 req/min). Per instrument this sweep costs one open-orders list,
//! N cancels, one position read, and one place — where the old path cost one
//! account-wide DELETE for the whole book. A panic across many instruments
//! therefore takes meaningfully longer. That is the correct trade, and the
//! `info` lines below exist so an operator watching a spinner can see it
//! working.

use rust_decimal::Decimal;

use crate::submit::cancel_scope;
use crate::submit::{db, SubmitState};

use super::flatten::{self, ErrorItem};
use super::panic_report::{fold_panic, InstrumentPanic, PanicReport};

/// The report for a sweep that never started because the ledger could not be
/// read. Pure. An empty [`PanicReport`] would serialize as a clean success and
/// tell the operator every position is fine, which is the one thing we do not
/// know.
pub(crate) fn enumeration_failure(error: String) -> PanicReport {
    PanicReport {
        errors: vec![ErrorItem {
            scope: "flatten".to_string(),
            instrument_id: None,
            error,
        }],
        ..Default::default()
    }
}

/// Cancel ONE instrument's resting broker orders.
///
/// Returns the ids actually cancelled plus an optional error. Both, not one or
/// the other: a partial cancel must still report the ids it killed, or the
/// audit row under-reports real cancellations.
///
/// The symbol comes from [`cancel_scope::cancel_scope_symbol`] — the
/// **slashed** submission-time symbol (`BTC/USD`), never the slashless
/// `order_stream_symbol` (`BTCUSD`) that `position_lookup_symbol` returns for
/// the position read a few lines later in `flatten_one`. Issued against the
/// wrong one this cancels nothing and reports success; read
/// `submit::cancel_scope`'s module doc before touching this.
async fn scoped_cancel(st: &SubmitState, instrument_id: &str) -> (Vec<String>, Option<String>) {
    let Some(inst) = st.registry.get(instrument_id) else {
        return (
            Vec::new(),
            Some(format!("unknown instrument {instrument_id}")),
        );
    };
    let Some(alpaca_venue) = inst.venues.get("alpaca") else {
        return (
            Vec::new(),
            Some(format!("no alpaca venue for {instrument_id}")),
        );
    };
    let symbol = cancel_scope::cancel_scope_symbol(alpaca_venue);
    match cancel_scope::cancel_open_orders_for_symbol(&st.client, &symbol, instrument_id).await {
        Ok((tally, ids)) => {
            let error = (tally.failed > 0).then(|| {
                format!(
                    "{} of {} scoped cancels failed on {symbol}",
                    tally.failed,
                    tally.canceled + tally.failed
                )
            });
            (ids, error)
        }
        Err(e) => (
            Vec::new(),
            Some(format!("list_open_orders_for_symbol: {e}")),
        ),
    }
}

/// Cancel this instrument's protection, then immediately close it. The two
/// steps are adjacent on purpose — this ordering is the whole fix.
async fn panic_one(st: &SubmitState, instrument_id: &str, net_qty: Decimal) -> InstrumentPanic {
    let (canceled_order_ids, cancel_error) = scoped_cancel(st, instrument_id).await;
    let close = flatten::flatten_one(st, instrument_id, net_qty).await;
    InstrumentPanic {
        instrument_id: instrument_id.to_string(),
        canceled_order_ids,
        cancel_error,
        close,
    }
}

/// Cancel-and-close every non-zero net position, one instrument at a time.
///
/// Idempotent by construction in the same sense `flatten_all` is: an already
/// flat book has no rows to enumerate (`db::net_positions` filters zero nets in
/// SQL), so a repeat call submits nothing. That is **not** a guard against a
/// double-click — fills take time to reach the ledger, so a second sweep
/// seconds later still sees the same non-zero nets and would close them again.
/// `admin::panic_guard` is what prevents that.
pub async fn panic_all(st: &SubmitState) -> PanicReport {
    let positions = match db::net_positions(&st.pool).await {
        Ok(p) => p,
        Err(e) => return enumeration_failure(format!("net_positions: {e}")),
    };
    let total = positions.len();
    tracing::info!(total, "panic: sequencing per-instrument cancel-then-close");

    let mut outcomes = Vec::with_capacity(total);
    for (i, (instrument_id, net_qty)) in positions.into_iter().enumerate() {
        let index = i + 1;
        tracing::info!(
            instrument_id = %instrument_id,
            index,
            total,
            "panic: cancelling this instrument's orders, then closing it"
        );
        let outcome = panic_one(st, &instrument_id, net_qty).await;
        tracing::info!(
            instrument_id = %instrument_id,
            index,
            total,
            canceled = outcome.canceled_order_ids.len(),
            cancel_failed = outcome.cancel_error.is_some(),
            closed = outcome.close.is_ok(),
            "panic: instrument settled"
        );
        outcomes.push(outcome);
    }

    let report = fold_panic(outcomes);
    if report.unprotected.is_empty() {
        tracing::info!(
            total,
            flattened = report.flattened.len(),
            "panic: complete, no positions left unprotected"
        );
    } else {
        metrics::counter!("admin_panic_unprotected_total")
            .increment(report.unprotected.len() as u64);
        tracing::error!(
            unprotected = ?report.unprotected,
            "panic: positions left UNPROTECTED -- their broker-held stops were cancelled and the close did not succeed"
        );
    }
    report
}
```

- [ ] **Step 5: Declare the module**

In `services/core-api/src/admin/mod.rs`, add `pub mod panic;` so the
declarations read:

```rust
pub mod cancel;
pub mod db;
pub mod flatten;
pub mod guard;
pub mod http;
pub mod panic;
pub mod panic_report;
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cargo test -p core-api admin::panic::`
Expected: PASS, 2 tests.

- [ ] **Step 7: Run the whole core-api suite**

Run: `cargo test -p core-api`
Expected: PASS. Nothing calls `panic_all` yet — Task 4 wires it — so
`flatten_all` and both existing admin handlers are untouched.

- [ ] **Step 8: Lint and commit**

Run: `cargo fmt --all --check` then
`cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped. Clippy will flag `panic_all` and
`panic_one` as dead code only if they are not `pub` — they are, so this passes;
if it does flag anything, fix the visibility rather than adding an `allow`.

```bash
git add services/core-api/src/admin/panic.rs \
        services/core-api/src/admin/mod.rs \
        services/core-api/src/admin/flatten.rs
git commit -m "feat(core-api): sequenced per-instrument panic sweep (cancel then close)

panic_all walks the ledger's non-zero nets and, per instrument, cancels
only THAT instrument's resting orders and then closes THAT position before
moving on. The naked window goes from every position for the whole flatten
down to one position for one round trip, and a failure leaves the other
positions still protected.

Cancel before close within an instrument, never the reverse: a resting
stop-sell and a fresh market-sell for the same position can both fill,
flattening and then selling again into a short.

The close is still flatten_one, i.e. still write-ahead -> risk -> paced
Alpaca. Alpaca's DELETE /v2/positions?cancel_orders=true would be atomic
broker-side and is deliberately not used -- it bypasses OMS and risk.

Per-instrument cancelling costs more calls against one shared RateGate, so
the sweep logs progress per instrument; a panic over many instruments is
now visibly slower, which is the right trade.

Not wired to the handler yet."
```

---

### Task 4: Rewire `panic_handler` onto the sequenced sweep

The two-line bug goes away here. `panic_handler` (`admin/http.rs:48-62`) stops
calling `cancel::cancel_all` + `flatten::flatten_all` and calls
`panic::panic_all` instead, then answers with `panic_status`.

`write_audit` (`admin/http.rs:66-73`) stays exactly as it is: best-effort, a
failure logged and never failing the response, mirroring D's rejection-audit
handling. It now persists `unprotected` too, because it serializes the whole
`Summary` — so the audit row records which positions were left naked, which is
the thing anyone reading `admin_actions` after the fact will want.

`cancel::cancel_all` keeps its one legitimate caller, `cancel::handler` behind
`/admin/orders/cancel-all`. It is not deleted.

**Files:**
- Modify: `services/core-api/src/admin/http.rs` (`panic_handler`, imports)
- Test: `services/core-api/src/admin/http.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `crate::admin::panic::panic_all`, `crate::admin::http::panic_status`,
  `crate::admin::panic_report::PanicReport`.
- Produces: no new public item. `POST /admin/panic` now answers `200` or `500`
  with a `Summary` whose `unprotected` may be non-empty.

- [ ] **Step 1: Write the failing test**

Add these two tests to the `mod tests` block in
`services/core-api/src/admin/http.rs` (created in Task 2), after the existing
four:

```rust
    #[test]
    fn a_panic_report_maps_field_for_field_into_the_summary() {
        // The handler's only job beyond running the sweep is this mapping. A
        // dropped `unprotected` here would silently restore the exact bug the
        // branch fixes, and it would still compile.
        use crate::admin::cancel::CanceledItem;
        use crate::admin::flatten::FlattenedItem;
        use crate::admin::panic_report::PanicReport;

        let report = PanicReport {
            canceled: vec![CanceledItem {
                broker_order_id: "o1".to_string(),
                status: "canceled".to_string(),
            }],
            flattened: vec![FlattenedItem {
                instrument_id: "BTC-USD.X".to_string(),
                qty: "0.5".to_string(),
                status: "submitted".to_string(),
                broker_order_id: Some("b1".to_string()),
            }],
            errors: vec![ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: Some("AAPL.US".to_string()),
                error: "submit rejected (502)".to_string(),
            }],
            unprotected: vec!["AAPL.US".to_string()],
        };

        let summary = summary_from_report(report);

        assert_eq!(summary.canceled.len(), 1);
        assert_eq!(summary.flattened.len(), 1);
        assert_eq!(summary.errors.len(), 1);
        assert_eq!(summary.unprotected, vec!["AAPL.US".to_string()]);
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_clean_panic_report_maps_to_a_200_summary_with_no_unprotected() {
        use crate::admin::flatten::FlattenedItem;
        use crate::admin::panic_report::PanicReport;

        let report = PanicReport {
            canceled: Vec::new(),
            flattened: vec![FlattenedItem {
                instrument_id: "BTC-USD.X".to_string(),
                qty: "0.5".to_string(),
                status: "submitted".to_string(),
                broker_order_id: Some("b1".to_string()),
            }],
            errors: Vec::new(),
            unprotected: Vec::new(),
        };

        let summary = summary_from_report(report);
        assert!(summary.unprotected.is_empty());
        assert_eq!(panic_status(&summary), StatusCode::OK);
    }
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p core-api admin::http`
Expected: FAIL — `cannot find function 'summary_from_report' in this scope`.

- [ ] **Step 3: Rewrite the handler**

In `services/core-api/src/admin/http.rs`, replace the whole `panic_handler`
function and its doc comment:

```rust
/// Cancel-all then flatten-all, in that order, merging both summaries.
async fn panic_handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
) -> Response {
    let (canceled, mut errors) = cancel::cancel_all(&st.submit.client).await;
    let (flattened, flatten_errors) = flatten::flatten_all(&st.submit).await;
    errors.extend(flatten_errors);
    let summary = Summary {
        canceled,
        flattened,
        errors,
    };
    write_audit(&st, "panic", &user.username, &summary).await;
    (StatusCode::OK, Json(summary)).into_response()
}
```

with:

```rust
/// Flatten the extraction of a sweep result into the response envelope. Pure,
/// so the mapping is unit-tested — dropping `unprotected` here would silently
/// restore the bug this endpoint was fixed for, and would still compile.
fn summary_from_report(report: panic_report::PanicReport) -> Summary {
    Summary {
        canceled: report.canceled,
        flattened: report.flattened,
        errors: report.errors,
        unprotected: report.unprotected,
    }
}

/// `POST /admin/panic` — cancel-and-close every open position, **one
/// instrument at a time**.
///
/// This used to be `cancel_all` (account-wide `DELETE /v2/orders`) followed by
/// `flatten_all`, which left every position in the account naked for the whole
/// duration of the flatten and answered 200 even when the flatten then failed.
/// It is now `panic::panic_all`: per instrument, cancel that instrument's
/// resting orders, then close that position, then move on. Read
/// `admin::panic`'s module doc before changing the ordering.
///
/// Answers **500 with the full body** when anything went wrong
/// ([`panic_status`]), and names every instrument left without a stop in
/// `unprotected`. The audit row records the same summary, so
/// `admin_actions` preserves which positions were exposed.
async fn panic_handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
) -> Response {
    let summary = summary_from_report(panic::panic_all(&st.submit).await);
    write_audit(&st, "panic", &user.username, &summary).await;
    (panic_status(&summary), Json(summary)).into_response()
}
```

- [ ] **Step 4: Update the imports**

In `services/core-api/src/admin/http.rs`, replace:

```rust
use super::{cancel, db, flatten, guard};
```

with:

```rust
use super::{cancel, db, flatten, guard, panic, panic_report};
```

`cancel` and `flatten` are both still used — by the `router` function's
`post(cancel::handler)` / `post(flatten::handler)` and by `Summary`'s field
types. `panic_report` is imported for the `PanicReport` type in
`summary_from_report`'s signature; `admin::panic` deliberately does **not**
re-export it, so there is exactly one path to that type.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p core-api admin::http`
Expected: PASS, 6 tests.

- [ ] **Step 6: Run the whole workspace suite**

Run: `cargo test --workspace`
Expected: PASS.

- [ ] **Step 7: Lint and commit**

Run: `cargo fmt --all --check` then
`cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

```bash
git add services/core-api/src/admin/http.rs \
        services/core-api/src/admin/panic.rs
git commit -m "fix(core-api): /admin/panic no longer strips every position's protection

The two-line bug: cancel::cancel_all (Alpaca's account-wide DELETE
/v2/orders) followed by flatten::flatten_all. The account-wide cancel kills
every broker-held bracket/OCO leg -- the ONLY protection every bot position
has -- and flatten_all then walks instruments sequentially, so every
position in the account was naked for the whole flatten. A partial flatten
failure left them that way and the endpoint still answered 200.

panic_handler now runs panic::panic_all (per-instrument cancel-then-close)
and answers via panic_status: 500 with the FULL body when errors is
non-empty, plus unprotected[] naming every instrument whose stop was
cancelled and whose close did not succeed. write_audit is unchanged and
still best-effort, so admin_actions now records the exposure too.

cancel_all keeps its one legitimate caller, /admin/orders/cancel-all."
```

---

### Task 5: The double-click guard, and the docs that still describe the old behavior

Two clicks a couple of seconds apart double-close today. The first sweep's
closes are *submitted* but not yet filled-and-reconciled, so `db::net_positions`
still reports the same non-zero nets and the second sweep submits a second full
set of closes — taking a just-flattened long straight into a short.

The guard is one `tokio::sync::Mutex<Option<i64>>` holding the last completion
timestamp, **held across the whole sweep**. That single lock does both jobs: a
concurrent second request blocks until the first sweep finishes, then sees a
timestamp microseconds old and is refused; a request arriving after the sweep
finished is refused for the rest of the cooldown. A refused call runs
**nothing** — the sweep is passed in as a lazy `Future` and is simply never
awaited — and answers `409 Conflict` with `"code": "panic_cooldown"`.

**In-memory, not a database row, and therefore no migration.** This is a
double-*click* guard, and a click comes from one browser to one process. It is
honest about what it is not: it does not survive a core-api restart and would
not coordinate two replicas. Neither matters here — a restart mid-panic is a
much bigger event than a double-click, and this platform runs one core-api
against one Alpaca account (the single-operator invariant the SP3 spec records
as decision 3). A DB-backed guard would need a migration for a guarantee nothing
in this deployment can use. See Risks.

`PANIC_COOLDOWN_NS` is **10 seconds**. Long enough to swallow a double-click and
an impatient re-click; short enough that an operator with a genuine second
emergency is never meaningfully locked out. It is deliberately *not* tuned to
outlast fill-and-reconcile latency: blocking the panic button for minutes would
be a worse failure than the one it prevents.

This task also corrects the two places that still describe the broken design:
`admin/mod.rs`'s module doc and the SP3 spec's Branch 5 block, which says Branch
5 is blocked on I9.

**Files:**
- Create: `services/core-api/src/admin/panic_guard.rs`
- Modify: `services/core-api/src/admin/mod.rs` (declare `pub mod panic_guard;`;
  module doc)
- Modify: `services/core-api/src/admin/http.rs` (`AdminState.panic_guard`,
  the guarded `panic_handler`, the 409 response, imports)
- Modify: `services/core-api/src/main.rs:102-104` (construct the guard)
- Modify: `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md`
  (finding I9 and the Branch 5 block)
- Test: `services/core-api/src/admin/panic_guard.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `tokio::sync::Mutex`, `common::time::now_unix_ns`,
  `crate::admin::panic::panic_all`, `crate::admin::http::panic_status`.
- Produces:
  - `crate::admin::panic_guard::PANIC_COOLDOWN_NS: i64` (`10_000_000_000`)
  - `crate::admin::panic_guard::PanicAdmission { Admit, TooSoon { since_ns: i64 } }`
    — derives `Debug, Clone, Copy, PartialEq, Eq`
  - `crate::admin::panic_guard::admit(last_completed_ns: Option<i64>, now_ns: i64, cooldown_ns: i64) -> PanicAdmission`
  - `crate::admin::panic_guard::PanicGuard::new(cooldown_ns: i64) -> PanicGuard`
  - `crate::admin::panic_guard::PanicGuard::cooldown_ns(&self) -> i64`
  - `crate::admin::panic_guard::PanicGuard::run<T>(&self, now_ns: i64, sweep: impl std::future::Future<Output = T>) -> Result<T, i64>`
  - `crate::admin::http::AdminState` gains `pub panic_guard: std::sync::Arc<crate::admin::panic_guard::PanicGuard>`

- [ ] **Step 1: Write the failing tests**

Create `services/core-api/src/admin/panic_guard.rs` containing only the test
module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    const HOUR_NS: i64 = 3_600_000_000_000;

    #[test]
    fn the_first_panic_is_always_admitted() {
        assert_eq!(admit(None, 1_000, PANIC_COOLDOWN_NS), PanicAdmission::Admit);
    }

    #[test]
    fn a_second_panic_inside_the_cooldown_is_refused_with_the_elapsed_time() {
        // The real bug: fills have not reached the ledger yet, so the second
        // sweep sees the same non-zero nets and closes them AGAIN -- taking a
        // just-flattened long into a short.
        let last = 1_000_000_000_000;
        let two_seconds_later = last + 2_000_000_000;
        assert_eq!(
            admit(Some(last), two_seconds_later, PANIC_COOLDOWN_NS),
            PanicAdmission::TooSoon {
                since_ns: 2_000_000_000
            }
        );
    }

    #[test]
    fn a_panic_after_the_cooldown_is_admitted() {
        let last = 1_000_000_000_000;
        assert_eq!(
            admit(Some(last), last + PANIC_COOLDOWN_NS + 1, PANIC_COOLDOWN_NS),
            PanicAdmission::Admit
        );
    }

    #[test]
    fn exactly_at_the_cooldown_boundary_is_admitted() {
        let last = 1_000_000_000_000;
        assert_eq!(
            admit(Some(last), last + PANIC_COOLDOWN_NS, PANIC_COOLDOWN_NS),
            PanicAdmission::Admit
        );
    }

    #[test]
    fn a_backwards_clock_fails_closed() {
        // NTP stepping the clock back must never turn into "elapsed is huge,
        // admit". Refusing costs the operator one retry; admitting costs a
        // double close.
        let last = 1_000_000_000_000;
        assert_eq!(
            admit(Some(last), last - 5_000_000_000, PANIC_COOLDOWN_NS),
            PanicAdmission::TooSoon {
                since_ns: -5_000_000_000
            }
        );
    }

    #[test]
    fn a_zero_cooldown_admits_everything() {
        let last = 1_000_000_000_000;
        assert_eq!(admit(Some(last), last, 0), PanicAdmission::Admit);
    }

    #[test]
    fn the_default_cooldown_is_ten_seconds() {
        // Long enough to swallow a double-click, short enough that a genuine
        // second emergency is never meaningfully locked out.
        assert_eq!(PANIC_COOLDOWN_NS, 10_000_000_000);
    }

    #[tokio::test]
    async fn the_guard_runs_the_first_sweep_and_refuses_the_second() {
        let guard = PanicGuard::new(HOUR_NS);
        let first = guard.run(common::time::now_unix_ns(), async { 1u8 }).await;
        assert_eq!(first, Ok(1u8));
        let second = guard.run(common::time::now_unix_ns(), async { 2u8 }).await;
        assert!(second.is_err(), "the second sweep must be refused");
    }

    #[tokio::test]
    async fn a_refused_sweep_never_executes() {
        // THE POINT OF THE GUARD. Refusing after the fact would be worthless --
        // the second set of closes would already be at the broker.
        let guard = PanicGuard::new(HOUR_NS);
        let ran = Arc::new(AtomicBool::new(false));
        let _ = guard.run(common::time::now_unix_ns(), async {}).await;

        let flag = ran.clone();
        let refused = guard
            .run(common::time::now_unix_ns(), async move {
                flag.store(true, Ordering::SeqCst);
            })
            .await;

        assert!(refused.is_err());
        assert!(
            !ran.load(Ordering::SeqCst),
            "the refused sweep body must never have been polled"
        );
    }

    #[tokio::test]
    async fn a_zero_cooldown_guard_admits_back_to_back_sweeps() {
        let guard = PanicGuard::new(0);
        assert_eq!(
            guard.run(common::time::now_unix_ns(), async { 1u8 }).await,
            Ok(1u8)
        );
        assert_eq!(
            guard.run(common::time::now_unix_ns(), async { 2u8 }).await,
            Ok(2u8)
        );
    }

    #[tokio::test]
    async fn the_configured_cooldown_is_readable_for_the_error_message() {
        assert_eq!(PanicGuard::new(HOUR_NS).cooldown_ns(), HOUR_NS);
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p core-api admin::panic_guard`
Expected: FAIL — `error[E0433]: failed to resolve: could not find 'panic_guard' in 'admin'`; neither `admit`, `PanicAdmission`, `PanicGuard`, nor `PANIC_COOLDOWN_NS` exists.

- [ ] **Step 3: Write the module**

Prepend to `services/core-api/src/admin/panic_guard.rs`:

```rust
//! The server-side double-click guard on `POST /admin/panic`.
//!
//! Two clicks a couple of seconds apart double-close. The first sweep's closes
//! are *submitted* but not yet filled-and-reconciled, so `db::net_positions`
//! still reports the same non-zero nets and the second sweep submits a second
//! full set of closes — taking a just-flattened long straight into a short.
//! `panic_all`'s "idempotent by construction" property (an already-flat book
//! enumerates nothing) does not help, because the book is not flat yet.
//!
//! One `tokio::sync::Mutex<Option<i64>>` holding the last completion timestamp,
//! **held across the whole sweep**, does both jobs:
//!
//! - A concurrent second request blocks until the first sweep finishes, then
//!   sees a timestamp microseconds old and is refused.
//! - A request arriving after the sweep completes is refused for the rest of
//!   the cooldown.
//!
//! A refused sweep runs **nothing**: [`PanicGuard::run`] takes the sweep as a
//! lazy `Future` and simply never awaits it. Refusing after the fact would be
//! worthless — the second set of closes would already be at the broker.
//!
//! Holding a lock across an `await` is deliberate here, not an oversight. It is
//! a `tokio::sync::Mutex` (clippy's `await_holding_lock` targets `std::sync`),
//! and serialising panics is exactly the wanted behavior.
//!
//! # What this is not
//!
//! In-memory, so it does not survive a core-api restart and would not
//! coordinate two replicas. Neither matters: a restart mid-panic is a far
//! bigger event than a double-click, and this platform runs one core-api
//! against one Alpaca account. A database-backed guard would need a migration
//! for a guarantee nothing in this deployment can use.

use std::future::Future;

use tokio::sync::Mutex;

/// How long after a completed panic sweep another one is refused: **10
/// seconds**.
///
/// Long enough to swallow a double-click and an impatient re-click. Short
/// enough that an operator with a genuine second emergency is never
/// meaningfully locked out — which is why it is deliberately NOT tuned to
/// outlast fill-and-reconcile latency. A panic button disabled for minutes is a
/// worse failure than the one this prevents.
pub const PANIC_COOLDOWN_NS: i64 = 10_000_000_000;

/// Whether a panic sweep may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanicAdmission {
    Admit,
    /// Refused. `since_ns` is `now - last_completed`, which is **negative** if
    /// the clock stepped backwards.
    TooSoon { since_ns: i64 },
}

/// The pure admission rule.
///
/// A backwards clock (`now_ns < last_completed_ns`) yields a negative elapsed
/// time, which is less than any non-negative cooldown and therefore refuses.
/// That is intentional: refusing costs the operator one retry, admitting costs
/// a double close.
pub fn admit(last_completed_ns: Option<i64>, now_ns: i64, cooldown_ns: i64) -> PanicAdmission {
    let Some(last) = last_completed_ns else {
        return PanicAdmission::Admit;
    };
    let since_ns = now_ns.saturating_sub(last);
    if since_ns < cooldown_ns {
        PanicAdmission::TooSoon { since_ns }
    } else {
        PanicAdmission::Admit
    }
}

/// Serialises panic sweeps and enforces [`PANIC_COOLDOWN_NS`] between them.
pub struct PanicGuard {
    cooldown_ns: i64,
    last_completed_ns: Mutex<Option<i64>>,
}

impl PanicGuard {
    pub fn new(cooldown_ns: i64) -> Self {
        Self {
            cooldown_ns,
            last_completed_ns: Mutex::new(None),
        }
    }

    /// The configured cooldown, so the 409 response can name it rather than
    /// hard-coding a number that could drift from the constant.
    pub fn cooldown_ns(&self) -> i64 {
        self.cooldown_ns
    }

    /// Run `sweep` under the guard, or refuse.
    ///
    /// `Err(since_ns)` means the sweep was **not polled at all**. `now_ns` is
    /// the admission time, supplied by the caller so the rule is testable; the
    /// completion time is read from the clock after the sweep returns, because
    /// the cooldown must start when the closes actually left, not when the
    /// request arrived.
    pub async fn run<T>(&self, now_ns: i64, sweep: impl Future<Output = T>) -> Result<T, i64> {
        let mut last = self.last_completed_ns.lock().await;
        if let PanicAdmission::TooSoon { since_ns } = admit(*last, now_ns, self.cooldown_ns) {
            return Err(since_ns);
        }
        let out = sweep.await;
        *last = Some(common::time::now_unix_ns());
        Ok(out)
    }
}
```

- [ ] **Step 4: Declare the module**

In `services/core-api/src/admin/mod.rs`, add `pub mod panic_guard;` so the
declarations read:

```rust
pub mod cancel;
pub mod db;
pub mod flatten;
pub mod guard;
pub mod http;
pub mod panic;
pub mod panic_guard;
pub mod panic_report;
```

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p core-api admin::panic_guard`
Expected: PASS, 11 tests.

- [ ] **Step 6: Wire the guard into `AdminState` and the handler**

In `services/core-api/src/admin/http.rs`, replace the `AdminState` declaration
and its doc comment:

```rust
/// Shared state: the same `SubmitState` (pool + paced `Arc<TradingClient>` +
/// producer + registry + limits) the D submit routes use, so emergency closes
/// and cancels share the one broker client / RateGate.
#[derive(Clone)]
pub struct AdminState {
    pub submit: SubmitState,
}
```

with:

```rust
/// Shared state: the same `SubmitState` (pool + paced `Arc<TradingClient>` +
/// producer + registry + limits) the D submit routes use, so emergency closes
/// and cancels share the one broker client / RateGate.
#[derive(Clone)]
pub struct AdminState {
    pub submit: SubmitState,
    /// The double-click guard on `/admin/panic`. `Arc` because `AdminState` is
    /// `Clone`d per request by axum and every clone must share **one**
    /// last-completion timestamp — a per-clone guard would guard nothing.
    pub panic_guard: Arc<panic_guard::PanicGuard>,
}
```

Then replace the imports block:

```rust
use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde::Serialize;

use crate::auth::session::AuthedUser;
use crate::submit::SubmitState;

use super::{cancel, db, flatten, guard, panic, panic_report};
```

with:

```rust
use std::sync::Arc;

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde::Serialize;
use serde_json::json;

use crate::auth::session::AuthedUser;
use crate::submit::SubmitState;

use super::{cancel, db, flatten, guard, panic, panic_guard, panic_report};
```

Then replace `panic_handler` (the version Task 4 wrote) with the guarded one,
and add the refusal response beside it:

```rust
/// The `409` a refused panic answers with. Names the elapsed time and the
/// cooldown so an operator knows exactly how long to wait, and states plainly
/// that nothing was done — a refusal that reads like a failure would push
/// someone into clicking again.
fn panic_cooldown_response(since_ns: i64, cooldown_ns: i64) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "code": "panic_cooldown",
            "error": format!(
                "a panic sweep completed {}s ago and the cooldown is {}s; NOTHING was done. \
                 Wait for the cooldown and retry if you really mean it.",
                since_ns.max(0) / 1_000_000_000,
                cooldown_ns / 1_000_000_000
            ),
        })),
    )
        .into_response()
}

/// `POST /admin/panic` — cancel-and-close every open position, **one
/// instrument at a time**.
///
/// This used to be `cancel_all` (account-wide `DELETE /v2/orders`) followed by
/// `flatten_all`, which left every position in the account naked for the whole
/// duration of the flatten and answered 200 even when the flatten then failed.
/// It is now `panic::panic_all`: per instrument, cancel that instrument's
/// resting orders, then close that position, then move on. Read
/// `admin::panic`'s module doc before changing the ordering.
///
/// Guarded by `admin::panic_guard`, so a double-click cannot double-close:
/// a refused call runs **nothing** and answers `409`. Otherwise it answers
/// **500 with the full body** when anything went wrong ([`panic_status`]), and
/// names every instrument left without a stop in `unprotected`. The audit row
/// records the same summary, so `admin_actions` preserves which positions were
/// exposed. A refused call writes no audit row: nothing happened.
async fn panic_handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
) -> Response {
    let now_ns = common::time::now_unix_ns();
    let report = match st
        .panic_guard
        .run(now_ns, panic::panic_all(&st.submit))
        .await
    {
        Ok(report) => report,
        Err(since_ns) => {
            tracing::warn!(
                username = %user.username,
                since_ns,
                "panic refused: within the cooldown of a completed sweep"
            );
            metrics::counter!("admin_panic_refused_total").increment(1);
            return panic_cooldown_response(since_ns, st.panic_guard.cooldown_ns());
        }
    };
    let summary = summary_from_report(report);
    write_audit(&st, "panic", &user.username, &summary).await;
    (panic_status(&summary), Json(summary)).into_response()
}
```

- [ ] **Step 7: Construct the guard in `main.rs`**

In `services/core-api/src/main.rs`, replace:

```rust
                    let admin_state = admin::AdminState {
                        submit: state.clone(),
                    };
```

with:

```rust
                    let admin_state = admin::AdminState {
                        submit: state.clone(),
                        // One guard for the whole process: axum clones
                        // AdminState per request, and every clone must share
                        // the same last-completion timestamp or the
                        // double-click guard guards nothing.
                        panic_guard: Arc::new(admin::panic_guard::PanicGuard::new(
                            admin::panic_guard::PANIC_COOLDOWN_NS,
                        )),
                    };
```

`use std::sync::{Arc, Mutex};` is already at `main.rs:5`, and
`use core_api::admin;` at `main.rs:9`. No import change is needed.

- [ ] **Step 8: Run the whole workspace suite**

Run: `cargo test --workspace`
Expected: PASS.

- [ ] **Step 9: Correct `admin/mod.rs`'s module doc**

In `services/core-api/src/admin/mod.rs`, replace:

```rust
//! Emergency admin controls: `/admin/orders/cancel-all`, `/admin/positions/
//! flatten-all`, `/admin/panic`. Admin-gated (require_auth + require_admin);
//! shares D's `SubmitState` so closes/cancels go through the one paced broker
//! client. See docs/superpowers/specs/2026-07-16-emergency-controls-design.md.
```

with:

```rust
//! Emergency admin controls: `/admin/orders/cancel-all`, `/admin/positions/
//! flatten-all`, `/admin/panic`. Admin-gated (require_auth + require_admin);
//! shares D's `SubmitState` so closes/cancels go through the one paced broker
//! client. See docs/superpowers/specs/2026-07-16-emergency-controls-design.md.
//!
//! **`/admin/panic` is sequenced per instrument** — cancel that instrument's
//! resting orders, close that position, move on — and it is NOT
//! cancel-all-then-flatten-all. The account-wide cancel kills every
//! broker-held bracket/OCO leg, i.e. the only protection every bot position
//! has (CLAUDE.md principle #6), so running it before a sequential flatten
//! left the whole book naked for the flatten's entire duration. Read
//! [`panic`]'s module doc before changing that ordering, and
//! [`crate::submit::cancel_scope`]'s before touching which symbol a cancel is
//! issued against.
//!
//! - [`panic`]: the sweep (impure).
//! - [`panic_report`]: the pure fold, including which instruments are reported
//!   `unprotected`.
//! - [`panic_guard`]: the server-side double-click guard.
//!
//! `cancel::cancel_all` (account-wide) survives for exactly one caller:
//! `/admin/orders/cancel-all`, where cancelling everything is the whole point.
```

- [ ] **Step 10: Unblock Branch 5 in the SP3 spec**

In `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md`, replace the
finding I9 paragraph:

```markdown
**I9 — `/admin/panic` leaves every bot position naked.** It runs `cancel_all`
*then* `flatten_all`; `admin/cancel.rs:44` cancels account-wide, including the
broker-held bracket/OCO legs that are the only protection for every bot position
(CLAUDE.md #6). If flatten then partially fails, those positions have no stop and
the endpoint still returns 200. Two clicks 2s apart can double-close.
```

with:

```markdown
**I9 — `/admin/panic` leaves every bot position naked. FIXED** —
`docs/superpowers/plans/2026-07-30-admin-panic-safety.md`. It ran `cancel_all`
*then* `flatten_all`; `admin/cancel.rs:44` cancels account-wide, including the
broker-held bracket/OCO legs that are the only protection for every bot position
(CLAUDE.md #6). If flatten then partially failed, those positions had no stop and
the endpoint still returned 200. Two clicks 2s apart could double-close. The
sweep is now sequenced per instrument (cancel that instrument's orders, close
that position, move on), a partial failure answers **500** with the full body
plus an **`unprotected[]`** array naming the exposed instruments, and a
server-side cooldown guard refuses a second panic within 10s with a 409.
```

And replace the Branch 5 block:

```markdown
### Branch 5 — admin panic (blocked)

Not started until I9 is fixed: flatten-before-cancel or re-arm protection, plus a
server-side idempotency guard on `/admin/panic`, and `errors[]` rendered as a
blocking alert rather than a toast.
```

with:

```markdown
### Branch 5 — admin panic (unblocked)

I9 is fixed in `docs/superpowers/plans/2026-07-30-admin-panic-safety.md`:
per-instrument cancel-then-close sequencing (flatten-before-cancel was
considered and rejected — a resting stop and a fresh market close can both
fill), a server-side cooldown guard returning `409 {"code":"panic_cooldown"}`,
and honest reporting.

What that leaves for this branch, all UI:

- `POST /admin/panic` now answers **500 with the full body** whenever `errors`
  is non-empty, so the screen must treat a non-2xx as "read the body", not as
  an opaque failure. It answers **409** for a refused double-click, which is
  informational — nothing happened — and must not read as a disaster.
- The response carries **`unprotected: string[]`**, the instrument ids whose
  stops were cancelled and whose close did not succeed. That is the single most
  important thing on the screen: render it first, largest, and as a blocking
  alert that does not auto-dismiss. `errors[]` renders beneath it, every entry,
  as text nodes.
- The sweep is now meaningfully slower (one open-orders list + N cancels + one
  position read + one place per instrument, all through one shared RateGate),
  so the screen needs a genuine in-flight state rather than an optimistic one.
```

- [ ] **Step 11: Run the workspace suite once more and lint**

Run: `cargo test --workspace`
Expected: PASS.

Run: `cargo fmt --all --check` then
`cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

- [ ] **Step 12: Commit**

```bash
git add services/core-api/src/admin/panic_guard.rs \
        services/core-api/src/admin/mod.rs \
        services/core-api/src/admin/http.rs \
        services/core-api/src/main.rs \
        docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md
git commit -m "feat(core-api): cooldown guard on /admin/panic; unblock SP3 Branch 5

Two clicks seconds apart double-closed: the first sweep's closes are
submitted but not yet reconciled, so net_positions still reports the same
non-zero nets and the second sweep closes them again -- taking a
just-flattened long into a short. panic_all's 'idempotent by construction'
property does not help, because the book is not flat yet.

One tokio Mutex holding the last completion timestamp, held across the
whole sweep, both serialises concurrent panics and enforces a 10s cooldown.
A refused sweep is never polled -- refusing after the fact would be
worthless, the closes would already be at the broker -- and answers 409
with code panic_cooldown and no audit row, because nothing happened.

In-memory on purpose: this is a double-CLICK guard, one browser to one
process, and a DB-backed one would need a migration for a guarantee this
single-replica deployment cannot use.

Also corrects admin/mod.rs's doc and marks SP3 finding I9 fixed, which
unblocks Branch 5 (the panic screen)."
```

---

## Live verification

**A green test suite is not the deliverable here.** Most of this branch is
provable without a broker; one part is not, and this section is explicit about
which is which.

**Do not use Docker/k3d/Tilt for any of it.** That path has stalled agents
repeatedly on this project. A local `docker run` Postgres plus
`cargo run -p core-api` is the pattern that works, and it is all that is needed —
core-api talks to Alpaca paper directly.

### What is provable with no broker at all

- [ ] **1. The symbol trap.** The single highest-value check, and it is a unit
  test.

  Run: `cargo test -p core-api submit::cancel_scope`
  Expected: PASS. Confirm by name that
  `a_cancel_uses_the_slashed_submission_symbol_not_the_position_symbol` ran and
  passed — it is what proves a crypto cancel targets `BTC/USD` and not `BTCUSD`.

- [ ] **2. The report and the status rule.**

  Run: `cargo test -p core-api admin::`
  Expected: PASS. `a_failed_close_names_the_instrument_as_unprotected` and
  `a_summary_with_errors_is_500_not_200` are the two that encode the honest
  reporting decision.

- [ ] **3. The guard actually prevents work, not just reports it.**

  Run: `cargo test -p core-api admin::panic_guard`
  Expected: PASS, including `a_refused_sweep_never_executes`.

### What needs a running core-api but no broker order

- [ ] **4. Start Postgres**

```bash
docker run -d --rm --name capy-panic-pg \
  -e POSTGRES_PASSWORD=capy -e POSTGRES_USER=capy -e POSTGRES_DB=capy \
  -p 5433:5432 postgres:16
```

- [ ] **5. Start core-api, armed, against Alpaca paper**

Read the paper credentials from the repo's tracked env file — **never** paste
them into a command that gets committed, logged, or echoed into the transcript,
and never `git add` anything containing them.

```bash
DATABASE_URL=postgres://capy:capy@localhost:5433/capy \
AUTH_ENABLED=false \
SUBMIT_ENABLED=true \
cargo run -p core-api
```

`SUBMIT_ENABLED=true` is required: `main.rs:100-105` only mounts
`admin::router` inside the `Some(cfg)` submit arm, so with it unset `/admin/*`
does not exist at all (spec finding I5).

- [ ] **6. Panic against an empty book — the clean path**

With no positions in `oms_orders`, `db::net_positions` returns no rows, so the
sweep enumerates nothing and places no order. This exercises the whole handler
with zero broker risk.

```bash
curl -s -i -X POST http://localhost:8080/admin/panic
```

Expected: `HTTP/1.1 200 OK` and a body of
`{"canceled":[],"flattened":[],"errors":[],"unprotected":[]}`. Confirm
`unprotected` is **present** — an absent key would make "nothing is naked" and
"this server does not report nakedness" the same thing.

- [ ] **7. The double-click guard, at the wire**

Immediately re-run the same command:

```bash
curl -s -i -X POST http://localhost:8080/admin/panic
```

Expected: `HTTP/1.1 409 Conflict` and a body containing
`"code":"panic_cooldown"` and the words `NOTHING was done`. Then wait past the
cooldown and confirm it returns to 200:

```bash
sleep 11 && curl -s -i -X POST http://localhost:8080/admin/panic
```

Expected: `HTTP/1.1 200 OK` again.

- [ ] **8. The audit row records the sweep, and not the refusal**

```bash
docker exec -i capy-panic-pg psql -U capy -d capy \
  -c "SELECT action, username, result FROM admin_actions ORDER BY ts_ns DESC LIMIT 5;"
```

Expected: two `panic` rows (steps 6 and 8), each whose `result` JSON contains an
`unprotected` key. **No** row for the 409 in step 7 — a refused call does
nothing, so it writes nothing.

### What genuinely needs a paper account, and is a human decision

**A full live test means opening a real position and panicking it. That places
real (paper) orders.** It is the only way to prove the sequencing end to end:
that the scoped cancel finds and kills the bracket legs, that the close lands
after them and not before, and that a crypto instrument's cancel matches by
`BTC/USD` rather than silently matching nothing.

**Do not do this unprompted.** Report that the branch is ready for it and let
the operator decide. If they say yes, the shape is:

1. Place a small bracketed paper order and let it fill —
   `BTC-USD.X`, `buy`, `market`, qty `0.001`, `order_class: "bracket"` with a
   take-profit and a stop. Crypto trades around the clock, so it fills in the
   same session regardless of the equity market calendar.
2. Confirm at the broker that the two protective legs are resting.
3. `POST /admin/panic`.
4. Confirm at the broker, **using the same credentials core-api used**, that the
   protective legs are gone *and* a market sell for the position exists. Note:
   the `mcp__alpaca__*` connector is a **different account** from this repo's
   `.env` paper credentials — checking there proves nothing.

```bash
curl -s -H "APCA-API-KEY-ID: $APCA_API_KEY_ID" \
        -H "APCA-API-SECRET-KEY: $APCA_API_SECRET_KEY" \
  "https://paper-api.alpaca.markets/v2/orders?status=all&limit=10" \
  | python3 -m json.tool
```

5. Confirm the response was `200` with `"unprotected": []`.

If any step cannot be completed, **say so plainly and say which** — do not report
the branch as verified. A stalled Docker daemon, an out-of-credits broker
account, or a closed market are all real answers; a claimed pass is not.

## Not in this branch

- **The Branch 5 panic UI.** This plan unblocks it and specifies exactly what it
  must render (`unprotected` first and largest, a blocking alert that does not
  auto-dismiss; `errors[]` beneath it, every entry, as text nodes; 409 treated as
  informational; a genuine in-flight state because the sweep is now slower). No
  Dioxus code is written here, and neither `services/web-ui/` nor `web/` is
  touched.
- **Branch 4's per-row Close and Cancel-open-orders.** `POST
  /positions/{id}/cancel-orders` is refactored in Task 1 but its behavior is
  unchanged: still `200` even when `failed > 0`, which that branch must treat as
  an error state.
- **Changing `/admin/orders/cancel-all` or `/admin/positions/flatten-all`.** Both
  keep their `200`-on-partial-failure contract and always report
  `unprotected: []`, for the reasons in settled decision 5. `cancel::cancel_all`
  and `flatten::flatten_all` both survive with their existing callers.
- **Parallelising the sweep.** Running instruments concurrently would cut the
  wall-clock cost the per-instrument cancel adds, and it is deliberately not
  done: the calls share one `RateGate`, so concurrency buys little, and it would
  reintroduce a window where several instruments are simultaneously between
  cancel and close.
- **A durable (database-backed) idempotency guard**, and therefore any
  migration. See Risks.
- **Re-arming protection on a failed close** (settled decision 4) and **using
  Alpaca's `DELETE /v2/positions?cancel_orders=true`** (settled decision 3).
- **Reconciling the three disagreeing position numbers** (spec finding I3). The
  sweep enumerates the Postgres ledger, exactly as `flatten_all` already did.
  Whether that is the right source is a real question and an entirely separate
  one.
- **A request-scoped `x-request-id` threaded through the sweep** and the other
  observability additions the spec lists. Worth having; not what this branch is
  for.

## Risks / open questions

Stated so a reviewer is not surprised by them.

1. **The sweep itself has no automated test, and cannot easily get one.**
   `panic_all` needs a `SubmitState` — a live `PgPool`, a `TradingClient` that
   makes real HTTP calls, a Kafka `Producer`. There is no broker fake in this
   repo (`ShortabilityCache` is testable precisely because it takes its fetch as
   a closure; `TradingClient` does not). This plan's answer is to push every
   decision into pure functions that *are* tested — `cancel_scope_symbol`,
   `ids_to_cancel_for_symbol`, `fold_panic`, `panic_status`,
   `summary_from_report`, `admit` — and leave `panic_all` as thin sequencing
   over them. The sequencing itself is verified by eye and by the live test. A
   `TradingClient` trait would fix this properly and is a larger change than
   this branch should carry.

2. **The idempotency guard is in-memory and does not survive a restart.** A
   core-api restart between two clicks would let both sweeps run. Accepted: a
   restart mid-panic is a far larger event than a double-click, and the
   alternative — a `panic_runs` table with a timestamp — **would require a
   migration**, which this branch's additive-only constraint forbids. If a
   reviewer decides durability is required, the migration is the honest cost and
   should be its own slice; the in-memory guard is strictly better than today's
   nothing either way.

3. **CORRECTED 2026-07-30 — the guard that shipped is not the cooldown this
   risk was originally written against; see settled decision 6.** As built,
   `admin::panic_guard` is a non-blocking in-flight guard, not a 10s
   completion-cooldown: a second call is refused immediately for as long as
   the first sweep is genuinely still running, not for a fixed window after
   it finishes, so "a determined operator clicking at T+11s can still
   double-close" does not apply — there is no fixed window to outlast. The
   judgment call that survives is the **TTL backstop**,
   `PANIC_GUARD_TTL_NS` — 45 minutes, re-derived from Task 4's per-call
   timeout bound rather than chosen ad hoc (see `panic_guard.rs`'s doc for
   the arithmetic: 9 calls/instrument × 15s/call × 20 instruments). Too
   short and the backstop can steal the lock from a sweep that is merely
   slow under a degraded broker, admitting a genuinely concurrent second
   sweep against positions the first is still mid-way through closing — the
   same double-close hazard the old 10s cooldown risked, approached from the
   opposite direction. Too long and a truly wedged lock (a task lost without
   running its `Drop`) stays locked longer before it can be recovered. 45
   minutes comes from a worst-case calculation, not a guess, but its inputs
   (9 calls/instrument, a 20-instrument book) are themselves judgment calls;
   if a reviewer wants a different TTL, it is one constant.

4. **`unprotected` over-reports by design.** An instrument whose close failed
   with `"nothing closeable"` is reported unprotected even though there was
   nothing to protect. That will occasionally put a symbol in front of an
   operator that did not need to be there. The alternative — deciding
   case-by-case whether a failure really left exposure — is exactly the kind of
   cleverness that gets this wrong under pressure.

5. **A 500 is a real behavior change for any existing client of
   `/admin/panic`.** Nothing in this repo consumes it today (verified: no
   reference to the endpoint in `web/` or `services/web-ui/`), so the blast
   radius is zero right now — but an operator with a shell script that checks
   only the status code will see failures where it used to see success. That is
   the intended outcome.

6. **A partially-failed cancel still proceeds to the close.** `scoped_cancel`
   records `"N of M scoped cancels failed"` and `panic_one` closes anyway. That
   is deliberate — a stuck protective order is a reason to get flat faster, not
   slower — but it does mean the close can race a surviving stop for that one
   instrument, the exact hazard settled decision 2 avoids elsewhere. The error is
   reported; there is no better option that does not amount to refusing to close
   a position during a panic.

7. **`flatten_one` resolves the instrument a second time.** `scoped_cancel`
   resolves it, then `flatten_one` resolves it again. Cheap (an in-memory
   `HashMap` lookup) and deliberate — threading the resolved venue through would
   change `flatten_one`'s signature and risk regressing
   `/admin/positions/flatten-all`, which this branch must not touch.

8. **The module is named `panic`.** `admin::panic` shadows nothing (`std::panic`
   is not in the prelude and the `panic!` macro is unaffected), and it matches
   the endpoint. It will still make someone look twice at a stack trace.

