# Emergency Controls Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give an admin an un-blockable, on-path way to get flat — cancel every open broker order and market-close every non-zero net position — gated behind `require_auth` + a new `require_admin`, returning a best-effort `200` summary even on partial failure.

**Architecture:** A new `admin/` module tree in `core-api`. `cancel-all` calls the broker directly (no order is created, so principle #2 doesn't apply); `flatten-all` enumerates non-zero net positions and routes one synthesized `is_emergency` market-sell close per instrument through D's existing `submit_order` (write-ahead → risk → paced Alpaca) — the same one order path, just with three validators skipped. `evaluate` gains an `is_emergency` bypass; `TradingClient` gains `cancel_all_orders`; `submit::db` gains `net_positions`. Every sweep writes a best-effort `admin_actions` audit row.

**Tech Stack:** Rust, axum 0.8, reqwest 0.12, sqlx 0.8 (Postgres, runtime queries), rust_decimal, serde/serde_json, tower (dev-dep, oneshot tests), tokio. Full spec: `docs/superpowers/specs/2026-07-16-emergency-controls-design.md`.

## Global Constraints

- **One order path** (emergency relaxes validators not the path).
- **Money is never a float** (`rust_decimal` / decimal strings).
- **Broker-side sizing** `min(ledger, avail)` + crypto GTC.
- **Admin-gated** (`require_auth` + `require_admin` `role == "admin"`).
- **Best-effort 200 summary** even on partial failure.
- **`is_emergency` set server-side only.**
- **Audit best-effort** — never fails the response.
- **`clippy -D warnings` + rustfmt.**

## File Structure

```
services/core-api/src/admin/
  mod.rs        pub use; router()
  guard.rs      require_admin middleware
  cancel.rs     cancel-all handler + summary types (CanceledItem)
  flatten.rs    flatten-all handler + summary types (FlattenedItem, ErrorItem)
  http.rs       AdminState, Summary envelope, router(), panic handler, audit write
  db.rs         record_admin_action()
migrations/0004_admin.sql
```
Also touched: `risk::request::OrderRequest` (`is_emergency`), `risk::validate::evaluate`
(honors it), `submit::db` (`net_positions`), `submit::alpaca::TradingClient`
(`cancel_all_orders`), `submit::http` (`submit_order`/`position_lookup_symbol`
visibility → `pub(crate)` so `admin::flatten` can reuse them), `lib.rs`, `main.rs`.

**Note on the design doc's module layout vs. its closing note:** the design's
"Module layout" table lists `net_positions()` under `admin/db.rs`, but its own
closing parenthetical says *"`submit::db` gains `net_positions`"* and the
Testing section's task breakdown (T2) also puts it in `submit::db`. This plan
follows the closing note + task breakdown (the more specific, twice-confirmed
statement): `net_positions()` lives in `submit::db`, alongside `net_position`.
`admin/db.rs` holds only `record_admin_action`.

**Note on `ErrorItem` ownership:** the design's module layout says `cancel.rs`
owns "summary types," but the task order runs flatten (T5) before cancel (T6),
and `ErrorItem` is shared by both. To avoid a forward reference, `ErrorItem` is
defined in `flatten.rs` (the first task that needs it); `cancel.rs` imports it
via `use super::flatten::ErrorItem;`. `CanceledItem` (cancel-only) stays in
`cancel.rs` as the design specifies.

**Note on handler placement:** `cancel.rs`/`flatten.rs` each end up owning
their route handler (matching the design's module layout), but the handler
bodies are added in Task 8 alongside `http.rs`, not in Tasks 5/6 — the handler
needs `AdminState`/`Summary`/`write_audit`, which don't exist until Task 8.
Tasks 5/6 add only the pure + I/O logic functions, which compile and are fully
unit-testable standalone.

---

### Task 1: `is_emergency` on `OrderRequest` + `evaluate` honors it

**Files:**
- Modify: `services/core-api/src/risk/request.rs`
- Modify: `services/core-api/src/risk/validate.rs`

**Interfaces:**
- Produces: `risk::request::OrderRequest.is_emergency: bool` (`#[serde(default)]`).
- Consumes/Produces: `risk::validate::evaluate(req: &OrderRequest, ctx: &MarketContext, registry: &Registry) -> Decision` — unchanged signature; when `req.is_emergency`, skips `marketability`/`freshness`/`size_limits`, still runs `well_formed`/`bracket_legs`.

- [ ] **Step 1: Write the failing tests**

Add to the `tests` module in `services/core-api/src/risk/validate.rs` (after `unpriceable_qty_order_is_still_bounded_by_a_qty_cap`):

```rust
    fn oversized_emergency_close() -> OrderRequest {
        OrderRequest {
            instrument_id: "AAPL.US".to_string(),
            side: "sell".to_string(),
            order_type: "limit".to_string(),
            qty: Some("50000".to_string()), // exceeds max_qty 10_000
            limit_price: Some("50".to_string()), // <= bid(100): marketable sell
            time_in_force: "day".to_string(),
            ..Default::default()
        }
    }

    // The three risk relaxations an emergency close needs: a marketable limit
    // sell, a stale quote, and an oversized qty must all be skipped together.
    #[test]
    fn emergency_flag_bypasses_marketability_freshness_and_size_but_not_shape() {
        let mut context = ctx();
        context.now_ns = 100_000; // stale vs quote ts_ns=1000, max age 1000
        let req = oversized_emergency_close();

        let normal = evaluate(&req, &context, &registry());
        assert!(normal.codes().contains(&ViolationCode::Marketable));
        assert!(normal.codes().contains(&ViolationCode::StaleQuote));
        assert!(normal.codes().contains(&ViolationCode::ExceedsQty));

        let mut emergency = req;
        emergency.is_emergency = true;
        assert_eq!(evaluate(&emergency, &context, &registry()), Decision::Accept);
    }

    #[test]
    fn emergency_flag_still_rejects_malformed_shape() {
        let mut req = market_buy();
        req.is_emergency = true;
        req.side = "sideways".to_string(); // malformed regardless of emergency
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::Malformed));
    }

    #[test]
    fn emergency_flag_still_rejects_bad_bracket_legs() {
        let mut req = market_buy();
        req.is_emergency = true;
        req.order_class = "bracket".to_string(); // missing take_profit/stop_loss
        assert!(evaluate(&req, &ctx(), &registry())
            .codes()
            .contains(&ViolationCode::BadBracketLeg));
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p core-api emergency_flag_bypasses_marketability_freshness_and_size_but_not_shape`
Expected: FAIL — compile error, no field `is_emergency` on `OrderRequest`.

- [ ] **Step 3: Add the field**

In `services/core-api/src/risk/request.rs`, add to `OrderRequest` (after `is_bracket_child`):

```rust
    /// Set by the flatten-all admin handler when it synthesizes an emergency
    /// close — never meaningful on the public order-ticket path (both this and
    /// `is_bracket_child` are server-side-only bypass flags). When true,
    /// `evaluate` skips marketability/freshness/size caps; shape validation
    /// (`well_formed`/`bracket_legs`) still runs.
    #[serde(default)]
    pub is_emergency: bool,
```

- [ ] **Step 4: Make `evaluate` honor it**

In `services/core-api/src/risk/validate.rs`, replace the `evaluate` body:

```rust
pub fn evaluate(req: &OrderRequest, ctx: &MarketContext, registry: &Registry) -> Decision {
    let mut out = Vec::new();
    well_formed(req, registry, &mut out);
    bracket_legs(req, &mut out);
    if !req.is_emergency {
        marketability(req, ctx, &mut out);
        freshness(req, ctx, &mut out);
        size_limits(req, ctx, &mut out);
    }
    if out.is_empty() {
        Decision::Accept
    } else {
        Decision::Reject(out)
    }
}
```

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test -p core-api emergency_flag`
Expected: PASS — all three new tests, plus every existing `risk::validate` test (they all pass `is_emergency: false` via `Default`, so unaffected).
Run: `cargo test -p core-api -p core-api risk::validate` (or `cargo test -p core-api` for the whole crate) to confirm no regression.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/risk/request.rs services/core-api/src/risk/validate.rs
git commit -m "feat: is_emergency risk bypass for emergency closes (phase 2, emergency)"
```

---

### Task 2: `submit::db::net_positions()`

**Files:**
- Modify: `services/core-api/src/submit/db.rs`
- Modify: `services/core-api/tests/submit_db_it.rs` (gated)

**Interfaces:**
- Produces: `submit::db::net_positions(pool: &PgPool) -> Result<Vec<(String, Decimal)>, sqlx::Error>` — every instrument with a non-zero net filled position (Σ filled buys − Σ filled sells), the all-rows analogue of `net_position(id)`.

- [ ] **Step 1: Write the failing gated test**

Add to `services/core-api/tests/submit_db_it.rs` (after `net_position_sums_filled_buys_minus_sells`):

```rust
#[tokio::test]
#[ignore]
async fn net_positions_returns_only_nonzero_nets_across_instruments() {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    let pool = pool().await;
    // AAPL: buy 10, sell 4 -> net 6 (non-zero, included).
    // MSFT: buy 5, sell 5 -> net 0 (excluded).
    let rows = [
        ("o1", "AAPL.US", 1i16, "10"),
        ("o2", "AAPL.US", 2i16, "4"),
        ("o3", "MSFT.US", 1i16, "5"),
        ("o4", "MSFT.US", 2i16, "5"),
    ];
    for (oid, inst, side, filled) in rows {
        sqlx::query(
            "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
             VALUES ($1,'b',$2,$3,4,1,'10',$4::numeric,0)")
            .bind(oid).bind(inst).bind(side).bind(filled).execute(&pool).await.unwrap();
    }
    let mut nets = db::net_positions(&pool).await.unwrap();
    nets.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(nets.len(), 1);
    assert_eq!(nets[0].0, "AAPL.US");
    assert_eq!(nets[0].1, Decimal::from_str("6").unwrap());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading cargo test -p core-api --test submit_db_it net_positions_returns_only_nonzero_nets_across_instruments -- --ignored`
Expected: FAIL — compile error, `db::net_positions` does not exist.

- [ ] **Step 3: Implement it**

In `services/core-api/src/submit/db.rs`, add after `net_position`:

```rust
/// Every instrument with a non-zero net filled position — the all-rows
/// analogue of `net_position(id)`. Used by the admin flatten-all sweep to
/// enumerate what needs closing; a zero-net instrument is already flat and
/// excluded (idempotency: a repeat flatten-all on a flat book enumerates
/// nothing).
pub async fn net_positions(pool: &PgPool) -> Result<Vec<(String, Decimal)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT instrument_id,
                COALESCE(SUM(CASE WHEN side=1 THEN filled_qty
                                  WHEN side=2 THEN -filled_qty ELSE 0 END), 0) AS net
         FROM oms_orders
         GROUP BY instrument_id
         HAVING COALESCE(SUM(CASE WHEN side=1 THEN filled_qty
                                  WHEN side=2 THEN -filled_qty ELSE 0 END), 0) <> 0",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.get::<String, _>("instrument_id"), r.get::<Decimal, _>("net")))
        .collect())
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading cargo test -p core-api --test submit_db_it net_positions_returns_only_nonzero_nets_across_instruments -- --ignored`
Expected: PASS.
Run: `cargo test -p core-api --test submit_db_it --no-run` to confirm the whole file still compiles.

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/submit/db.rs services/core-api/tests/submit_db_it.rs
git commit -m "feat: submit::db::net_positions for the emergency flatten sweep (phase 2, emergency)"
```

---

### Task 3: `TradingClient::cancel_all_orders()`

**Files:**
- Modify: `services/core-api/src/submit/alpaca.rs`

**Interfaces:**
- Produces: `submit::alpaca::CancelOutcome { broker_order_id: String, success: bool, http_status: String }` (pub fields); `submit::alpaca::parse_cancel_all(body: &str) -> Result<Vec<CancelOutcome>, VendorError>` (pure); `TradingClient::cancel_all_orders(&self) -> Result<Vec<CancelOutcome>, VendorError>` (paced `DELETE /v2/orders`).

- [ ] **Step 1: Write the failing tests**

Add to the `tests` module in `services/core-api/src/submit/alpaca.rs`:

```rust
    #[test]
    fn parse_cancel_all_marks_2xx_as_success_and_others_as_failure() {
        let body = r#"[{"id":"o1","status":"200"},{"id":"o2","status":"422"}]"#;
        let outcomes = parse_cancel_all(body).unwrap();
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes[0].success);
        assert_eq!(outcomes[0].broker_order_id, "o1");
        assert!(!outcomes[1].success);
        assert_eq!(outcomes[1].http_status, "422");
    }

    #[test]
    fn parse_cancel_all_accepts_numeric_status_field() {
        let body = r#"[{"id":"o3","status":200}]"#;
        let outcomes = parse_cancel_all(body).unwrap();
        assert!(outcomes[0].success);
    }

    #[test]
    fn parse_cancel_all_rejects_malformed_json() {
        assert!(matches!(parse_cancel_all("not json"), Err(VendorError::Parse(_))));
    }

    #[test]
    fn parse_cancel_all_empty_array_is_empty_outcomes() {
        assert!(parse_cancel_all("[]").unwrap().is_empty());
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p core-api parse_cancel_all`
Expected: FAIL — compile error, `parse_cancel_all` does not exist.

- [ ] **Step 3: Implement it**

In `services/core-api/src/submit/alpaca.rs`, add after `PlacedOrder`:

```rust
/// One broker order's outcome from `DELETE /v2/orders`.
#[derive(Debug, Clone)]
pub struct CancelOutcome {
    pub broker_order_id: String,
    pub success: bool,
    pub http_status: String,
}

/// Parse Alpaca's `DELETE /v2/orders` body: a JSON array of
/// `{"id": "...", "status": <string-or-number>}` (Alpaca has shipped both
/// forms across API versions). Pure so parsing is unit-tested without a
/// network call.
pub fn parse_cancel_all(body: &str) -> Result<Vec<CancelOutcome>, VendorError> {
    #[derive(Deserialize)]
    struct Raw {
        id: String,
        status: Value,
    }
    let raw: Vec<Raw> =
        serde_json::from_str(body).map_err(|e| VendorError::Parse(e.to_string()))?;
    Ok(raw
        .into_iter()
        .map(|r| {
            let status_str = match &r.status {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                other => other.to_string(),
            };
            let success = status_str
                .trim()
                .parse::<u16>()
                .map(|code| (200..300).contains(&code))
                .unwrap_or(false);
            CancelOutcome {
                broker_order_id: r.id,
                success,
                http_status: status_str,
            }
        })
        .collect())
}
```

Add this method inside `impl TradingClient` (after `place_order`):

```rust
    /// Cancel every open broker order. Not a new-order path — cancellation
    /// carries no risk exposure, so this goes direct to the broker (principle
    /// #2 only governs order *creation*). RateGate-paced like every other call.
    pub async fn cancel_all_orders(&self) -> Result<Vec<CancelOutcome>, VendorError> {
        self.pace().await;
        let url = format!("{}/v2/orders", self.trading_base.trim_end_matches('/'));
        let resp = self.auth(self.client.delete(&url)).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(VendorError::Status(status.as_u16(), text));
        }
        parse_cancel_all(&text)
    }
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p core-api parse_cancel_all`
Expected: PASS — all four tests.
Run: `cargo build -p core-api` to confirm `cancel_all_orders` compiles (no direct test — same convention as `place_order`/`list_orders`, exercised only via live smoke).

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/submit/alpaca.rs
git commit -m "feat: TradingClient::cancel_all_orders for emergency cancel-all (phase 2, emergency)"
```

---

### Task 4: `admin::guard::require_admin` middleware + crate wiring

**Files:**
- Create: `services/core-api/src/admin/mod.rs`
- Create: `services/core-api/src/admin/guard.rs`
- Modify: `services/core-api/src/lib.rs`

**Interfaces:**
- Produces: `admin::guard::require_admin(Extension(user): Extension<AuthedUser>, req: Request, next: Next) -> Response` — `403 {"error":"forbidden"}` unless `user.role == "admin"`, else passes through. Applied via `axum::middleware::from_fn` (no state), so it must run **after** `require_auth` has already injected `AuthedUser` into request extensions.

- [ ] **Step 1: Write the failing tests**

Create `services/core-api/src/admin/guard.rs`:

```rust
//! The admin-only gate: runs after `require_auth` (which already injected
//! `AuthedUser`) and rejects anything that isn't `role == "admin"`. Defense in
//! depth — F's setup makes the first user admin, so this is satisfied in
//! practice; the check guards future non-admin roles.

use axum::{
    extract::{Extension, Request},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::auth::session::AuthedUser;

pub async fn require_admin(
    Extension(user): Extension<AuthedUser>,
    req: Request,
    next: Next,
) -> Response {
    if user.role != "admin" {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "forbidden" }))).into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request as HttpRequest, routing::get, Router};
    use tower::ServiceExt;

    fn app() -> Router {
        Router::new()
            .route("/x", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn(require_admin))
    }

    fn req_with_role(role: &str) -> HttpRequest<Body> {
        let mut req = HttpRequest::builder().uri("/x").body(Body::empty()).unwrap();
        req.extensions_mut().insert(AuthedUser {
            username: "u".to_string(),
            role: role.to_string(),
            csrf_token: "t".to_string(),
        });
        req
    }

    #[tokio::test]
    async fn non_admin_role_is_forbidden() {
        let resp = app().oneshot(req_with_role("trader")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn admin_role_passes_through() {
        let resp = app().oneshot(req_with_role("admin")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
```

Create `services/core-api/src/admin/mod.rs`:

```rust
//! Emergency admin controls: `/admin/orders/cancel-all`, `/admin/positions/
//! flatten-all`, `/admin/panic`. Admin-gated (require_auth + require_admin);
//! shares D's `SubmitState` so closes/cancels go through the one paced broker
//! client. See docs/superpowers/specs/2026-07-16-emergency-controls-design.md.

pub mod guard;
```

In `services/core-api/src/lib.rs`, add (alphabetical, before `auth`):

```rust
pub mod admin;
pub mod auth;
```

- [ ] **Step 2: Run tests to verify they fail, then pass**

Run: `cargo test -p core-api require_admin`
Before the two files above exist: FAIL (module not found). After creating them as shown: PASS — `non_admin_role_is_forbidden`, `admin_role_passes_through`.

- [ ] **Step 3: Commit**

```bash
git add services/core-api/src/admin/mod.rs services/core-api/src/admin/guard.rs services/core-api/src/lib.rs
git commit -m "feat: admin::guard::require_admin role gate (phase 2, emergency)"
```

---

### Task 5: `admin::flatten` — pure sizing/summary logic + I/O sweep

**Files:**
- Create: `services/core-api/src/admin/flatten.rs`
- Modify: `services/core-api/src/admin/mod.rs` (add `pub mod flatten;`)
- Modify: `services/core-api/src/submit/http.rs` (visibility: `submit_order` and `position_lookup_symbol` → `pub(crate)`, so `admin::flatten` can reuse D's exact write-ahead → risk → paced-Alpaca path and its crypto-slashless position lookup, instead of duplicating either)

**Interfaces:**
- Consumes: `submit::db::net_positions` (Task 2), `submit::close::closeable_qty`, `submit::http::{submit_order, position_lookup_symbol}` (now `pub(crate)`), `submit::SubmitState`, `risk::request::OrderRequest` (Task 1's `is_emergency`).
- Produces: `admin::flatten::FlattenedItem { instrument_id: String, qty: String, status: String, broker_order_id: Option<String> }`; `admin::flatten::ErrorItem { scope: String, instrument_id: Option<String>, error: String }` (shared with `admin::cancel`); `admin::flatten::build_emergency_close(instrument_id: &str, sell_qty: Decimal, asset_class: AssetClass) -> OrderRequest` (pure); `admin::flatten::fold(results: Vec<(String, Result<FlattenedItem, String>)>) -> (Vec<FlattenedItem>, Vec<ErrorItem>)` (pure); `admin::flatten::flatten_all(st: &SubmitState) -> (Vec<FlattenedItem>, Vec<ErrorItem>)` (I/O).

- [ ] **Step 1: Loosen visibility in `submit::http`**

In `services/core-api/src/submit/http.rs`, change:

```rust
async fn submit_order(
```
to
```rust
pub(crate) async fn submit_order(
```

and change:

```rust
fn position_lookup_symbol(venue: &contracts::registry::Venue) -> String {
```
to
```rust
pub(crate) fn position_lookup_symbol(venue: &contracts::registry::Venue) -> String {
```

(No other change in that file; both functions keep their exact bodies and existing call sites inside `submit/http.rs` still compile unchanged.)

- [ ] **Step 2: Write the failing tests**

Create `services/core-api/src/admin/flatten.rs` with implementation stubbed out first is unnecessary in Rust TDD here — write the test module inline with the real file in one step since the functions under test are pure and small; run step 3 to see them fail to compile, then the same file gets its real bodies in step 4. Create the file with this content:

```rust
//! Flatten-all: enumerate every non-zero net position and route one emergency
//! market-sell close per instrument through D's existing submit path
//! (write-ahead → risk → paced Alpaca), exactly like a manual protective close
//! except `is_emergency = true` so the risk engine can't block the exit.

use contracts::registry::AssetClass;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::risk::request::OrderRequest;
use crate::submit::{close, db, SubmitState};

#[derive(Debug, Clone, Serialize)]
pub struct FlattenedItem {
    pub instrument_id: String,
    pub qty: String,
    pub status: String,
    pub broker_order_id: Option<String>,
}

/// One error entry in the admin summary — shared by cancel and flatten.
#[derive(Debug, Clone, Serialize)]
pub struct ErrorItem {
    pub scope: String,
    pub instrument_id: Option<String>,
    pub error: String,
}

/// Build the emergency close request: plain market sell, `is_emergency = true`
/// so `evaluate` skips marketability/freshness/size caps. Crypto forces GTC
/// (DAY is rejected for crypto — LESSONS); no I/O.
pub fn build_emergency_close(
    instrument_id: &str,
    sell_qty: Decimal,
    asset_class: AssetClass,
) -> OrderRequest {
    let tif = if asset_class == AssetClass::Crypto {
        "gtc"
    } else {
        "day"
    };
    OrderRequest {
        instrument_id: instrument_id.to_string(),
        side: "sell".to_string(),
        order_type: "market".to_string(),
        qty: Some(sell_qty.to_string()),
        time_in_force: tif.to_string(),
        is_emergency: true,
        ..Default::default()
    }
}

/// Partition per-instrument outcomes into the summary shape.
pub fn fold(
    results: Vec<(String, Result<FlattenedItem, String>)>,
) -> (Vec<FlattenedItem>, Vec<ErrorItem>) {
    let mut flattened = Vec::new();
    let mut errors = Vec::new();
    for (instrument_id, outcome) in results {
        match outcome {
            Ok(item) => flattened.push(item),
            Err(error) => errors.push(ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: Some(instrument_id),
                error,
            }),
        }
    }
    (flattened, errors)
}

/// Read D's submit path response into a flatten outcome: any 2xx is success
/// (extracting `broker_order_id` if present), anything else is a
/// per-instrument error carrying the status + body's `error` field.
async fn interpret_submit_response(
    resp: axum::response::Response,
) -> Result<Option<String>, String> {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .map_err(|e| format!("reading submit response: {e}"))?;
    let body: serde_json::Value =
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    if status.is_success() {
        return Ok(body
            .get("broker_order_id")
            .and_then(|v| v.as_str())
            .map(str::to_string));
    }
    let reason = body
        .get("error")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| body.to_string());
    Err(format!("submit rejected ({status}): {reason}"))
}

/// Close one instrument's net position: resolve the broker position symbol,
/// size `min(ledger, available)` (fee-shave aware), and route the emergency
/// close through D's existing write-ahead → risk → paced-Alpaca path.
async fn flatten_one(
    st: &SubmitState,
    instrument_id: &str,
    net_qty: Decimal,
) -> Result<FlattenedItem, String> {
    let Some(inst) = st.registry.get(instrument_id) else {
        return Err(format!("unknown instrument {instrument_id}"));
    };
    let asset_class = inst.asset_class;
    let Some(alpaca_venue) = inst.venues.get("alpaca") else {
        return Err(format!("no alpaca venue for {instrument_id}"));
    };
    let position_symbol = crate::submit::http::position_lookup_symbol(alpaca_venue);
    let avail = st
        .client
        .position_qty_available(&position_symbol)
        .await
        .map_err(|e| format!("position: {e}"))?;
    let sell_qty = close::closeable_qty(net_qty, avail);
    if sell_qty <= Decimal::ZERO {
        return Err("nothing closeable".to_string());
    }
    let close_req = build_emergency_close(instrument_id, sell_qty, asset_class);
    let resp = crate::submit::http::submit_order(st, close_req, None).await;
    let broker_order_id = interpret_submit_response(resp).await?;
    Ok(FlattenedItem {
        instrument_id: instrument_id.to_string(),
        qty: sell_qty.to_string(),
        status: "submitted".to_string(),
        broker_order_id,
    })
}

/// Enumerate every non-zero net position and close each. Idempotent by
/// construction: an already-flat book has no rows to enumerate, so a repeat
/// call submits nothing.
pub async fn flatten_all(st: &SubmitState) -> (Vec<FlattenedItem>, Vec<ErrorItem>) {
    let positions = match db::net_positions(&st.pool).await {
        Ok(p) => p,
        Err(e) => {
            return (
                Vec::new(),
                vec![ErrorItem {
                    scope: "flatten".to_string(),
                    instrument_id: None,
                    error: format!("net_positions: {e}"),
                }],
            )
        }
    };
    let mut results = Vec::with_capacity(positions.len());
    for (instrument_id, net_qty) in positions {
        let outcome = flatten_one(st, &instrument_id, net_qty).await;
        results.push((instrument_id, outcome));
    }
    fold(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn crypto_close_uses_gtc_and_is_flagged_emergency() {
        let req = build_emergency_close("BTC-USD.X", d("0.5"), AssetClass::Crypto);
        assert_eq!(req.time_in_force, "gtc");
        assert_eq!(req.side, "sell");
        assert_eq!(req.order_type, "market");
        assert_eq!(req.qty, Some("0.5".to_string()));
        assert!(req.is_emergency);
    }

    #[test]
    fn equity_close_uses_day() {
        let req = build_emergency_close("AAPL.US", d("10"), AssetClass::UsEquity);
        assert_eq!(req.time_in_force, "day");
    }

    #[test]
    fn fold_partitions_successes_and_failures_preserving_order() {
        let results = vec![
            (
                "AAPL.US".to_string(),
                Ok(FlattenedItem {
                    instrument_id: "AAPL.US".into(),
                    qty: "10".into(),
                    status: "submitted".into(),
                    broker_order_id: Some("b1".into()),
                }),
            ),
            ("MSFT.US".to_string(), Err("nothing closeable".to_string())),
        ];
        let (flattened, errors) = fold(results);
        assert_eq!(flattened.len(), 1);
        assert_eq!(flattened[0].instrument_id, "AAPL.US");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].scope, "flatten");
        assert_eq!(errors[0].instrument_id.as_deref(), Some("MSFT.US"));
        assert_eq!(errors[0].error, "nothing closeable");
    }

    #[test]
    fn fold_of_empty_results_is_empty_summary() {
        let (flattened, errors) = fold(Vec::new());
        assert!(flattened.is_empty());
        assert!(errors.is_empty());
    }
}
```

In `services/core-api/src/admin/mod.rs`, add:

```rust
pub mod flatten;
pub mod guard;
```

- [ ] **Step 3: Run tests to verify the pure ones pass immediately (RED only if a typo)**

Run: `cargo test -p core-api --lib admin::flatten`
Expected: PASS — `crypto_close_uses_gtc_and_is_flagged_emergency`, `equity_close_uses_day`, `fold_partitions_successes_and_failures_preserving_order`, `fold_of_empty_results_is_empty_summary`. (These are written test-first in spirit — Step 1's visibility change is the true prerequisite that would otherwise fail compilation with "function `submit_order` is private"; verify that by temporarily reverting Step 1 and confirming `cargo build -p core-api` fails with a privacy error, then reapply Step 1.)

- [ ] **Step 4: Confirm the whole crate still builds**

Run: `cargo build -p core-api`
Expected: success (proves `flatten_one`/`flatten_all`, which are not directly unit-tested here — they need a live broker + DB, exercised only in the live paper smoke — still type-check against the real `SubmitState`/`TradingClient`/`db::net_positions` signatures).

- [ ] **Step 5: Commit**

```bash
git add services/core-api/src/admin/flatten.rs services/core-api/src/admin/mod.rs services/core-api/src/submit/http.rs
git commit -m "feat: admin::flatten sizing + summary-fold logic (phase 2, emergency)"
```

---

### Task 6: `admin::cancel` — summary types + broker-call wrapper

**Files:**
- Create: `services/core-api/src/admin/cancel.rs`
- Modify: `services/core-api/src/admin/mod.rs` (add `pub mod cancel;`)

**Interfaces:**
- Consumes: `submit::alpaca::{CancelOutcome, TradingClient}` (Task 3), `admin::flatten::ErrorItem` (Task 5).
- Produces: `admin::cancel::CanceledItem { broker_order_id: String, status: String }`; `admin::cancel::summarize(outcomes: Vec<CancelOutcome>) -> (Vec<CanceledItem>, Vec<ErrorItem>)` (pure); `admin::cancel::cancel_all(client: &TradingClient) -> (Vec<CanceledItem>, Vec<ErrorItem>)` (I/O, best-effort).

- [ ] **Step 1: Write the failing tests**

Create `services/core-api/src/admin/cancel.rs`:

```rust
//! Cancel-all: broker-side order cancellation, direct (not on the order path —
//! a cancel creates no order, so principle #2 doesn't apply). `summarize` is
//! pure; `cancel_all` wraps the paced broker call, degrading any transport
//! failure to a single error entry rather than failing the response.

use serde::Serialize;

use crate::submit::alpaca::{CancelOutcome, TradingClient};

use super::flatten::ErrorItem;

#[derive(Debug, Clone, Serialize)]
pub struct CanceledItem {
    pub broker_order_id: String,
    pub status: String,
}

/// Fold broker cancel outcomes into the summary shape: 2xx → `canceled`,
/// anything else → a `cancel`-scoped error carrying the order id + status.
pub fn summarize(outcomes: Vec<CancelOutcome>) -> (Vec<CanceledItem>, Vec<ErrorItem>) {
    let mut canceled = Vec::new();
    let mut errors = Vec::new();
    for o in outcomes {
        if o.success {
            canceled.push(CanceledItem {
                broker_order_id: o.broker_order_id,
                status: "canceled".to_string(),
            });
        } else {
            errors.push(ErrorItem {
                scope: "cancel".to_string(),
                instrument_id: None,
                error: format!("order {}: status {}", o.broker_order_id, o.http_status),
            });
        }
    }
    (canceled, errors)
}

/// Cancel every open broker order. Best-effort: a transport/parse failure on
/// the DELETE call itself degrades to a single error entry, never propagates.
pub async fn cancel_all(client: &TradingClient) -> (Vec<CanceledItem>, Vec<ErrorItem>) {
    match client.cancel_all_orders().await {
        Ok(outcomes) => summarize(outcomes),
        Err(e) => (
            Vec::new(),
            vec![ErrorItem {
                scope: "cancel".to_string(),
                instrument_id: None,
                error: e.to_string(),
            }],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_splits_success_and_failure_outcomes() {
        let outcomes = vec![
            CancelOutcome {
                broker_order_id: "o1".into(),
                success: true,
                http_status: "200".into(),
            },
            CancelOutcome {
                broker_order_id: "o2".into(),
                success: false,
                http_status: "422".into(),
            },
        ];
        let (canceled, errors) = summarize(outcomes);
        assert_eq!(canceled.len(), 1);
        assert_eq!(canceled[0].broker_order_id, "o1");
        assert_eq!(canceled[0].status, "canceled");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].scope, "cancel");
        assert!(errors[0].error.contains("o2"));
        assert!(errors[0].error.contains("422"));
    }

    #[test]
    fn summarize_of_empty_outcomes_is_empty() {
        let (canceled, errors) = summarize(Vec::new());
        assert!(canceled.is_empty());
        assert!(errors.is_empty());
    }
}
```

In `services/core-api/src/admin/mod.rs`, add `pub mod cancel;` (final order: `cancel`, `flatten`, `guard`, alphabetical).

- [ ] **Step 2: Run tests**

Run: `cargo test -p core-api --lib admin::cancel`
Expected (before this file exists): FAIL — module not found.
Expected (after): PASS — `summarize_splits_success_and_failure_outcomes`, `summarize_of_empty_outcomes_is_empty`.

- [ ] **Step 3: Commit**

```bash
git add services/core-api/src/admin/cancel.rs services/core-api/src/admin/mod.rs
git commit -m "feat: admin::cancel summary fold + cancel_all wrapper (phase 2, emergency)"
```

---

### Task 7: migration `0004_admin.sql` + `admin::db::record_admin_action`

**Files:**
- Create: `services/core-api/migrations/0004_admin.sql`
- Create: `services/core-api/src/admin/db.rs`
- Modify: `services/core-api/src/admin/mod.rs` (add `pub mod db;`)
- Create: `services/core-api/tests/admin_db_it.rs` (gated)

**Interfaces:**
- Produces: table `admin_actions(id, action, username, result jsonb, ts_ns, created_at)`; `admin::db::record_admin_action(pool: &PgPool, action: &str, username: &str, result: &serde_json::Value, ts_ns: i64) -> Result<(), sqlx::Error>`.

- [ ] **Step 1: Write the failing gated test**

Create `services/core-api/tests/admin_db_it.rs`:

```rust
//! Postgres-gated admin-audit integration. Run with a throwaway postgres:16
//! and `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test admin_db_it -- --ignored`.

use core_api::admin::db;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE admin_actions")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
#[ignore]
async fn record_admin_action_round_trips_the_jsonb_summary() {
    let pool = pool().await;
    let summary = serde_json::json!({
        "canceled": [{"broker_order_id": "o1", "status": "canceled"}],
        "flattened": [],
        "errors": []
    });
    db::record_admin_action(&pool, "cancel_all", "admin", &summary, 42)
        .await
        .unwrap();

    let row: (String, String, serde_json::Value, i64) = sqlx::query_as(
        "SELECT action, username, result, ts_ns FROM admin_actions WHERE username='admin'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "cancel_all");
    assert_eq!(row.1, "admin");
    assert_eq!(row.2, summary);
    assert_eq!(row.3, 42);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading cargo test -p core-api --test admin_db_it record_admin_action_round_trips_the_jsonb_summary -- --ignored`
Expected: FAIL — `core_api::admin::db` does not exist / migration missing.

- [ ] **Step 3: Add the migration**

Create `services/core-api/migrations/0004_admin.sql`:

```sql
-- Emergency controls: audit row per admin sweep (cancel-all / flatten-all /
-- panic). One row per call, written best-effort after the sweep.
CREATE TABLE IF NOT EXISTS admin_actions (
    id         BIGSERIAL PRIMARY KEY,
    action     TEXT NOT NULL,           -- cancel_all | flatten_all | panic
    username   TEXT NOT NULL,
    result     JSONB NOT NULL,          -- the {canceled,flattened,errors} summary
    ts_ns      BIGINT NOT NULL,         -- unix ns
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS admin_actions_created_at_idx ON admin_actions (created_at);
```

- [ ] **Step 4: Implement `record_admin_action`**

Create `services/core-api/src/admin/db.rs`:

```rust
//! The `admin_actions` audit ledger — one best-effort row per admin sweep
//! (cancel-all / flatten-all / panic), written after the sweep completes.

use sqlx::PgPool;

pub async fn record_admin_action(
    pool: &PgPool,
    action: &str,
    username: &str,
    result: &serde_json::Value,
    ts_ns: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO admin_actions (action, username, result, ts_ns) VALUES ($1,$2,$3,$4)",
    )
    .bind(action)
    .bind(username)
    .bind(result)
    .bind(ts_ns)
    .execute(pool)
    .await?;
    Ok(())
}
```

In `services/core-api/src/admin/mod.rs`, add `pub mod db;` (order: `cancel`, `db`, `flatten`, `guard`).

- [ ] **Step 5: Run test to verify it passes**

Run: `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading cargo test -p core-api --test admin_db_it record_admin_action_round_trips_the_jsonb_summary -- --ignored`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/migrations/0004_admin.sql services/core-api/src/admin/db.rs services/core-api/src/admin/mod.rs services/core-api/tests/admin_db_it.rs
git commit -m "feat: admin_actions audit table + record_admin_action (phase 2, emergency)"
```

---

### Task 8: `admin::http` (router + panic handler + audit wiring) + `main.rs`

**Files:**
- Create: `services/core-api/src/admin/http.rs`
- Modify: `services/core-api/src/admin/cancel.rs` (add `handler`)
- Modify: `services/core-api/src/admin/flatten.rs` (add `handler`)
- Modify: `services/core-api/src/admin/mod.rs` (add `pub mod http;` + `pub use http::{router, AdminState};`)
- Modify: `services/core-api/src/main.rs` (mount `/admin` behind `require_auth` + `require_admin`, sharing `Arc<TradingClient>`)

**Interfaces:**
- Produces: `admin::http::AdminState { submit: SubmitState }` (`Clone`); `admin::http::Summary { canceled: Vec<cancel::CanceledItem>, flattened: Vec<flatten::FlattenedItem>, errors: Vec<flatten::ErrorItem> }` (`Serialize`); `admin::http::router(state: AdminState) -> Router` (mounts the three `/admin/*` routes + `require_admin` layer); `admin::cancel::handler`, `admin::flatten::handler` (axum handlers, `State<AdminState>` + `Extension<AuthedUser>`).
- Consumes: everything from Tasks 1–7.

- [ ] **Step 1: Write `http.rs`**

Create `services/core-api/src/admin/http.rs`:

```rust
//! The `/admin/*` HTTP surface: emergency cancel-all / flatten-all / panic.
//! Mounted behind `require_auth` (session + CSRF) PLUS `require_admin` (role
//! check) — see `guard.rs`. Every call writes a best-effort audit row; a write
//! failure is logged, never fails the response (mirrors D's rejection audit).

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

use super::{cancel, db, flatten, guard};

/// Shared state: the same `SubmitState` (pool + paced `Arc<TradingClient>` +
/// producer + registry + limits) the D submit routes use, so emergency closes
/// and cancels share the one broker client / RateGate.
#[derive(Clone)]
pub struct AdminState {
    pub submit: SubmitState,
}

/// The response envelope every `/admin/*` endpoint returns — `200` even on
/// partial failure, since in a panic the operator must see exactly what
/// happened rather than an opaque 500.
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub canceled: Vec<cancel::CanceledItem>,
    pub flattened: Vec<flatten::FlattenedItem>,
    pub errors: Vec<flatten::ErrorItem>,
}

pub fn router(state: AdminState) -> Router {
    Router::new()
        .route("/admin/orders/cancel-all", post(cancel::handler))
        .route("/admin/positions/flatten-all", post(flatten::handler))
        .route("/admin/panic", post(panic_handler))
        .layer(axum::middleware::from_fn(guard::require_admin))
        .with_state(state)
}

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

/// Best-effort audit write: log-and-continue on failure, mirroring D's
/// rejection-audit handling (`submit::db::record_rejection`'s call sites).
pub(crate) async fn write_audit(st: &AdminState, action: &str, username: &str, summary: &Summary) {
    let result = serde_json::to_value(summary).unwrap_or(serde_json::Value::Null);
    let ts_ns = common::time::now_unix_ns();
    if let Err(e) =
        db::record_admin_action(&st.submit.pool, action, username, &result, ts_ns).await
    {
        tracing::error!(error = %e, action, username, "failed to persist admin_actions audit row");
    }
}
```

- [ ] **Step 2: Add the `cancel-all` and `flatten-all` route handlers**

In `services/core-api/src/admin/cancel.rs`, add imports at the top:

```rust
use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::auth::session::AuthedUser;

use super::http::{self, AdminState, Summary};
```

and this handler (after `cancel_all`, before the `tests` module):

```rust
pub async fn handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
) -> Response {
    let (canceled, errors) = cancel_all(&st.submit.client).await;
    let summary = Summary {
        canceled,
        flattened: Vec::new(),
        errors,
    };
    http::write_audit(&st, "cancel_all", &user.username, &summary).await;
    (StatusCode::OK, Json(summary)).into_response()
}
```

In `services/core-api/src/admin/flatten.rs`, add imports at the top (alongside the existing ones):

```rust
use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::auth::session::AuthedUser;

use super::http::{self, AdminState, Summary};
```

and this handler (after `flatten_all`, before the `tests` module):

```rust
pub async fn handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
) -> Response {
    let (flattened, errors) = flatten_all(&st.submit).await;
    let summary = Summary {
        canceled: Vec::new(),
        flattened,
        errors,
    };
    http::write_audit(&st, "flatten_all", &user.username, &summary).await;
    (StatusCode::OK, Json(summary)).into_response()
}
```

In `services/core-api/src/admin/mod.rs`, finalize as:

```rust
//! Emergency admin controls: `/admin/orders/cancel-all`, `/admin/positions/
//! flatten-all`, `/admin/panic`. Admin-gated (require_auth + require_admin);
//! shares D's `SubmitState` so closes/cancels go through the one paced broker
//! client. See docs/superpowers/specs/2026-07-16-emergency-controls-design.md.

pub mod cancel;
pub mod db;
pub mod flatten;
pub mod guard;
pub mod http;

pub use http::{router, AdminState};
```

- [ ] **Step 3: Confirm the crate compiles**

Run: `cargo build -p core-api`
Expected: success. (There is no new automated test in this step beyond compilation — the design's Testing section covers this wiring via the live paper smoke, not a unit test; `cargo build` is the RED→GREEN gate here: before Step 2, `cancel::handler`/`flatten::handler` don't exist and `router()` fails to compile; after, it builds.)

- [ ] **Step 4: Wire `/admin` into `main.rs`**

In `services/core-api/src/main.rs`, add the import (alongside the other `core_api::submit` import):

```rust
use core_api::admin;
```

Replace the `match submit_cfg { Some(cfg) => { ... } None => { ... } }` block's `Some(cfg)` arm:

```rust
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
                    tracing::info!("emergency admin controls ENABLED");
                    let admin_state = admin::AdminState {
                        submit: state.clone(),
                    };
                    submit::router(state).merge(admin::router(admin_state))
                }
```

(The `None` arm — `"submission arm disabled"` → `Router::new()` — is unchanged: no `SubmitState` means no `/admin/*` either, matching the design's "when submit is disabled ... /admin/* is absent.")

- [ ] **Step 5: Verify the full workspace builds and tests pass**

Run: `cargo build -p core-api`
Expected: success.
Run: `cargo test -p core-api`
Expected: PASS (all unit tests across `risk`, `submit`, `admin`; gated `#[ignore]` DB/HTTP tests skipped by default).
Run: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Commit**

```bash
git add services/core-api/src/admin/http.rs services/core-api/src/admin/cancel.rs services/core-api/src/admin/flatten.rs services/core-api/src/admin/mod.rs services/core-api/src/main.rs
git commit -m "feat: wire admin router (cancel-all/flatten-all/panic) behind require_auth+require_admin (phase 2, emergency)"
```

---

## Post-implementation gate (controller runs after all tasks)

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace` (unit green; Postgres-gated IT files `#[ignore]`d without env)
4. Throwaway `postgres:16`, run `submit_db_it`, `admin_db_it` (and existing `auth_db_it`, `auth_http_it`, `reconcile_it`) with `SUBMIT_TEST_URL` — expect PASS
5. `python3 scripts/validate_contracts.py` (no contract changes in this slice, but keep the gate green)
6. Live paper smoke (spec §Testing): open 1–2 positions + a resting limit order → `POST /admin/panic` → summary shows the cancel + closes, book goes flat, an `admin_actions` row is written; a second `/admin/panic` is a clean no-op; unauth → 401; no-CSRF → 403; non-admin (if one exists) → 403
7. Check PLAN.md's emergency-controls box with the smoke result; open PR stacked on `phase-2-web` (per the design doc's branch note)

## Self-Review

- **Spec coverage:** all three endpoints (`cancel-all`, `flatten-all`, `panic`) implemented; `is_emergency` bypass matches the exact three validators named in the design (marketability, freshness, size caps) while keeping shape validation; broker-side `min(ledger, avail)` sizing and crypto-GTC reused verbatim from D via `close::closeable_qty` and `build_emergency_close`; `require_admin` runs after `require_auth` as specified; `admin_actions` audit matches the design's column list; the response envelope matches the design's JSON shape (`canceled`/`flattened`/`errors`); cancel goes direct to broker (no order created, principle #2 exempt) while flatten goes through D's one order path — no direct-to-broker liquidation.
- **No placeholders:** every task's Step 3/4 implementation is complete, compiling code — no `todo!()`, no "add error handling here," no "similar to above."
- **Type/signature consistency:** `OrderRequest.is_emergency` (Task 1) is consumed by `evaluate` (Task 1) and constructed by `build_emergency_close` (Task 5). `submit::db::net_positions` (Task 2) is consumed by `flatten_all` (Task 5). `TradingClient::cancel_all_orders`/`CancelOutcome` (Task 3) are consumed by `admin::cancel::summarize`/`cancel_all` (Task 6). `admin::flatten::ErrorItem` (Task 5) is reused by `admin::cancel` (Task 6) — one type, no duplication. `admin::http::Summary` (Task 8) references `cancel::CanceledItem` + `flatten::{FlattenedItem, ErrorItem}` exactly as defined in Tasks 5–6. `AdminState.submit: SubmitState` is the same `#[derive(Clone)]` struct D already uses, cloned once in `main.rs` so `/orders` and `/admin/*` share one `Arc<TradingClient>` (one `RateGate`) and one `Arc<Producer>`/`Arc<Registry>`.
- **Two documented deviations from the design doc's literal wording**, both called out inline where they occur: (1) `net_positions()` placed in `submit::db` (per the design's closing note + the task breakdown) rather than `admin::db` (per the design's module-layout table, which conflicts with its own closing note); (2) `ErrorItem` defined in `flatten.rs` rather than `cancel.rs`, to avoid Task 6 forward-referencing a type Task 5 hasn't created yet — `cancel.rs` still owns its own `CanceledItem` and the "cancel-all handler" as the module layout specifies.
- **Assumption flagged:** the design's JSON example shows one combined envelope; this plan assumes `cancel-all`/`flatten-all` return the same `Summary` shape with the *other* field empty (`flattened: []` for cancel-all, `canceled: []` for flatten-all) rather than a narrower per-endpoint response type, since the design states "all three return a summary" with the same three keys and doesn't define distinct shapes per endpoint.
