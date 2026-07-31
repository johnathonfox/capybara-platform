# SP3 Branch 4 — Close / Cancel-open-orders Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add per-row **Close** and **Cancel-open-orders** affordances to the `/trading` positions panel, with an inline arm-then-confirm flow — and make `POST /positions/{id}/close` idempotent first, because without that a double-close on a SHORT flips the position long.

**Architecture:** One small additive core-api change (an optional `client_order_id` body on the close route, mirroring what Branch 1 did for `POST /orders`), then two pure WASM-safe modules under `services/web-ui/src/trading/` (`action.rs` state machine, `cancel.rs` response classification), two `#[server]` proxies in `api.rs`, and the panel extracted out of the 1008-line `screens/trading.rs` into its own component file. Every decision that can be a pure function is one, because `panic_all`/`close_position` taught us that broker-bound async fns cannot be unit-tested in this repo.

**Tech Stack:** Rust (axum 0.8.9, sqlx, rust_decimal, serde), Dioxus 0.7.9 fullstack (SSR + hydrate), Tailwind v4.

**Spec:** `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md` — the **Branch 4** section (lines 225-230), plus findings **I3** (three position numbers, lines 84-90) and **C2** (a client state machine cannot prevent a duplicate live order, lines 64-70).

**Base commit:** `main` @ `20fec17`. Branch name: `sp3-b4-close-cancel`.

---

## Finding B4-C1 — the reason Task 1 exists

Verified against `20fec17` while writing this plan. **Read this before touching Task 1; do not re-derive it.**

`close_position` (`services/core-api/src/submit/http.rs:307-355`) takes only
`Path(instrument_id)` — no request body — and ends with
`submit_order(&st, close_req, None).await`. That `None` is the `supplied_id`
argument, so the close order's `client_order_id` is always server-minted
(`http.rs:363`, `supplied_id.unwrap_or_else(order::new_client_order_id)`).
The `ON CONFLICT (client_order_id) DO NOTHING` dedup (`submit/db.rs:41-43`)
therefore can never fire for a close. Every retry is a new order.

Whether that is *reachable* depends on the side:

- **LONG — incidentally safe.** `closeable_side_qty(ledger > 0, avail)` returns
  `("sell", min(ledger, avail))` (`submit/close.rs:38-44`). Once the first sell
  is accepted, Alpaca's `held_for_orders` drives `qty_available` to zero, so the
  second call computes `min(ledger, 0) = 0`, falls to `None`, and the handler
  answers **409 `nothing closeable`** (`http.rs:338-340`). Nothing in our code
  arranges this; the broker's hold does.
- **SHORT — reachable, and it flips the position.**
  `closeable_side_qty(ledger < 0, _)` returns `("buy", ledger_qty.abs())`
  (`submit/close.rs:45-47`), **explicitly unclamped by `qty_available`** — a
  cover is never fee-shaved and buying power is the broker's concern, per that
  module's own doc. So the close size comes purely from the ledger, and
  `db::net_position` is `Σ filled buys − Σ filled sells`: it does not move until
  the cover **fills**. Two closes issued inside that window each size at the
  full short.

Worked example. Short 100 (`ledger = -100`).
1. Click Close → `buy 100` submitted, resting.
2. Second click / lost 202 + retry / reload + re-click → ledger is *still* `-100`
   → `buy 100` again.
3. Both fill → net `-100 + 200 = +100`. The operator is now **long 100**, a
   position they never chose, with no bracket legs.

Nothing downstream rejects step 3. The risk engine's only net-position rule is
the shortability gate, and it blocks a **sell** that drives net below zero
(`risk/validate.rs:245-246`, `risk/context.rs:42-44`). There is no symmetric
guard on a **buy** that drives net above zero.

Spec finding C2 (lines 64-70) already settled that a client-side state machine
cannot fix this: a lost response, a page reload, or a second tab each defeat it.
The fix is the same one Branch 1 applied to `POST /orders` — let the caller mint
the key.

**Backward compatibility, verified — both existing callers survive.**
Under axum 0.8.9, `Option<Json<T>>` uses `OptionalFromRequest`
(`axum-0.8.9/src/json.rs:116-136`): **no `Content-Type` header ⇒ `Ok(None)`**;
a JSON content-type ⇒ deserialize; a non-JSON content-type ⇒ rejection.
- **Legacy React** (`web/src/api/orders.ts:25`) calls
  `request(path, { method: "POST", csrf: true })` with `opts.body === undefined`,
  and `buildInit` (`web/src/api/client.ts`) only sets `content-type` when a body
  is present. → no header → `None`. Unaffected.
- **MCP server** (`services/mcp-server/src/server.rs:307-313`) posts
  `&serde_json::json!({})` with a JSON content-type. → `{}` deserializes to
  `CloseRequest { client_order_id: None }` **provided the field is
  `Option<String>` with `#[serde(default)]`**. Unaffected.

Both cases are pinned by tests in Task 1. Do not change the field to a required
one; that would 400 the MCP server's `{}`.

---

## Global Constraints

Copied from the spec's "Non-negotiable constraints" (lines 146-162) and CLAUDE.md. Every task's requirements implicitly include this section.

- **One order path.** Every order still flows gateway → OMS → risk → Alpaca. This branch adds a UI and an idempotency key; it adds **no new route to the broker**. Close continues to go through `submit_order`.
- **Money is never a float.** Decimal strings on the wire, `rust_decimal` in code. Display rounding never feeds a request body. No `f64` anywhere under `trading/` or `order/`.
- **Client validation is advisory, never a gate.** It must never be *more* permissive than the server, and a false-reject that blocks a legitimate close is worse than a false-accept that costs a round trip.
- **Additive only.** `POST /positions/{id}/close` gains one optional body field. No proto, topic, migration, or existing-schema change. React `web/` untouched.
- **No secrets in code, logs, or manifests.** core-api error bodies are surfaced **by code only**, never by internal detail — `err()` (`submit/http.rs:512-514`) embeds strings like `"net_position: ..."` and `"position: ..."` that must not reach a log or a screen.
- **WASM stays green every task:**
  `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
- **Full gate every task:** `cargo test --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`. Run `fmt --check` **bare** — piping it into `tail`/`echo` masks its exit code (this has put a fmt-dirty commit on main before).
- **Single operator (CLAUDE.md #9).** Positions are account-level broker facts. Every affordance added here acts account-wide and must be labeled as such.
- **Conventional commits**, one commit per task.

---

## File Structure

**Create:**
- `services/web-ui/src/trading/action.rs` — the pure arm → confirm → in-flight → settled state machine for per-row actions. No rsx, no signals, no I/O.
- `services/web-ui/src/trading/cancel.rs` — pure classification of the `POST /positions/{id}/cancel-orders` response, including the "200 with `failed > 0` is an error state" rule.
- `services/web-ui/src/components/positions_panel.rs` — the positions table plus the inline confirm row, moved out of `screens/trading.rs`.

**Modify:**
- `services/core-api/src/submit/client_id.rs` — add `validate_optional`, the one implementation both `place` and `close_position` call.
- `services/core-api/src/submit/http.rs:261-355` — `place` delegates to `validate_optional`; `close_position` gains `Option<Json<CloseRequest>>`.
- `services/web-ui/src/trading/mod.rs` — declare the two new modules; correct the module doc, which currently says "Nothing in this module can place, modify, cancel, or close an order — it is the read-only merge logic behind the two panels, **and it stays that way**."
- `services/web-ui/src/api.rs` — two new `#[server]` fns.
- `services/web-ui/src/components/mod.rs` — declare `positions_panel`.
- `services/web-ui/src/screens/trading.rs` — delete the inline `PositionsPanel`, mount the new component, own the action phase signal.

**Why the panel moves.** `screens/trading.rs` is already 1008 lines. The inline confirm, its outcome rendering, and the disabled-state wiring would push it past 1300 — beyond the 800-line ceiling in the user's coding-style rules, and past the point where one reviewer can hold it in context. `blotter.rs`/`positions.rs` set the precedent that panel logic lives outside the screen.

---

## Task 1: core-api — an optional `client_order_id` on the close route

Closes finding **B4-C1**. Nothing in the UI is safe to build until this lands.

**Files:**
- Modify: `services/core-api/src/submit/client_id.rs`
- Modify: `services/core-api/src/submit/http.rs:261-355`
- Test: `services/core-api/src/submit/client_id.rs` (`mod tests`), `services/core-api/src/submit/http.rs` (`mod tests`)

**Interfaces:**
- Consumes: `client_id::validate(&str) -> Result<&str, &'static str>` (exists).
- Produces:
  - `client_id::validate_optional(Option<&str>) -> Result<Option<String>, &'static str>`
  - `submit::http::CloseRequest { client_order_id: Option<String> }` (pub(crate), `Deserialize`, `Default`)

- [ ] **Step 1: Write the failing test for `validate_optional`**

Append to the `mod tests` block in `services/core-api/src/submit/client_id.rs`:

```rust
#[test]
fn validate_optional_passes_none_through_as_none() {
    // No caller-supplied id: the server mints one, exactly as before.
    assert_eq!(validate_optional(None), Ok(None));
}

#[test]
fn validate_optional_accepts_a_well_formed_id_and_owns_it() {
    let raw = "capy-1f9a2c3d-4e5b-6a7b-8c9d-0e1f2a3b4c5d";
    assert_eq!(validate_optional(Some(raw)), Ok(Some(raw.to_string())));
}

#[test]
fn validate_optional_rejects_a_malformed_id_rather_than_replacing_it() {
    // A caller that believes it holds the key must never have that key
    // silently swapped for a server-minted one -- it could then never replay
    // safely. Same posture as `place` (http.rs:265-303).
    assert!(validate_optional(Some("not-a-capy-id")).is_err());
}

#[test]
fn validate_optional_rejects_an_empty_string_rather_than_treating_it_as_absent() {
    // `Some("")` is a caller bug, not "no id supplied". Coercing it to None
    // would hand back a server-minted key the caller does not know.
    assert!(validate_optional(Some("")).is_err());
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p core-api validate_optional`
Expected: FAIL — `cannot find function 'validate_optional' in this scope`.

- [ ] **Step 3: Implement `validate_optional`**

Add to `services/core-api/src/submit/client_id.rs`, above the `mod tests` block:

```rust
/// Validate an **optional** caller-supplied `client_order_id`.
///
/// The one implementation shared by `POST /orders` (`http::place`) and
/// `POST /positions/{id}/close` (`http::close_position`), so the two can never
/// drift on what shape they accept.
///
/// `None` in ⇒ `None` out: the caller supplied nothing and the server mints
/// its own key, which is the pre-existing behaviour of both routes.
///
/// `Some(raw)` is validated by [`validate`] and **rejected, never normalized**
/// — including `Some("")`, which is a caller bug rather than "absent". A caller
/// that believes it holds the idempotency key must never have that key silently
/// replaced, because it could then never replay safely.
pub fn validate_optional(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    match raw {
        None => Ok(None),
        Some(raw) => validate(raw).map(|id| Some(id.to_string())),
    }
}
```

- [ ] **Step 4: Run the test to verify it passes**

Run: `cargo test -p core-api validate_optional`
Expected: PASS (4 tests).

- [ ] **Step 5: Write the failing test for `CloseRequest` deserialization**

This is the backward-compatibility pin for the two existing callers. Append to the `mod tests` block in `services/core-api/src/submit/http.rs` (add one if the file has none):

```rust
#[test]
fn the_mcp_servers_empty_object_body_still_deserializes() {
    // services/mcp-server/src/server.rs:307-313 posts `json!({})` with a JSON
    // content-type. If `client_order_id` were required, that call would start
    // 400ing -- a live regression in a shipped tool. DO NOT make the field
    // required.
    let parsed: CloseRequest = serde_json::from_str("{}").expect("{} must deserialize");
    assert_eq!(parsed.client_order_id, None);
}

#[test]
fn a_supplied_close_client_order_id_deserializes() {
    let parsed: CloseRequest =
        serde_json::from_str(r#"{"client_order_id":"capy-1f9a2c3d-4e5b-6a7b-8c9d-0e1f2a3b4c5d"}"#)
            .expect("a supplied id must deserialize");
    assert_eq!(
        parsed.client_order_id.as_deref(),
        Some("capy-1f9a2c3d-4e5b-6a7b-8c9d-0e1f2a3b4c5d")
    );
}

#[test]
fn an_unknown_field_in_a_close_body_is_ignored_not_fatal() {
    // Lenient here is correct: this is not the strategy spec (which stays
    // strict per CLAUDE.md). A future caller adding a field must not 400 an
    // older core-api mid-rollout.
    let parsed: CloseRequest =
        serde_json::from_str(r#"{"client_order_id":null,"note":"hi"}"#).expect("must deserialize");
    assert_eq!(parsed.client_order_id, None);
}
```

- [ ] **Step 6: Run the test to verify it fails**

Run: `cargo test -p core-api close_client_order_id mcp_servers_empty`
Expected: FAIL — `cannot find type 'CloseRequest' in this scope`.

- [ ] **Step 7: Add `CloseRequest` and wire it into `close_position`**

First add the shared rejection response, so `place` and `close_position` do not
each carry their own copy of the identical 422 envelope. Put it next to `err()`
(~line 512):

```rust
/// The 422 both `place` and `close_position` return for a malformed
/// caller-supplied `client_order_id`.
///
/// `context` is the log's subject ("order" / "close") — the only thing that
/// differs between the two call sites, which is why this is one function
/// rather than two near-identical blocks.
///
/// Deliberately writes no `order_rejections` audit row and emits no rejection
/// event: `client_order_id` is the primary key of both, and there is no valid
/// id to key on here — the caller's supplied value failed validation before any
/// `client_order_id` could be established.
fn bad_client_order_id(context: &'static str, message: &'static str) -> axum::response::Response {
    tracing::warn!(
        code = "bad_client_order_id",
        context,
        "rejected: malformed caller-supplied client_order_id"
    );
    // Labelled distinctly from the risk-rejection path so a malformed-id reject
    // doesn't hide inside the same bare series on a dashboard. The bare
    // `submit_rejections_total` used by the risk-rejection path is untouched.
    metrics::counter!("submit_rejections_total", "reason" => "bad_client_order_id").increment(1);
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "client_order_id": serde_json::Value::Null,
            "status": "rejected",
            "violations": [{
                "code": "bad_client_order_id",
                "message": message,
            }],
        })),
    )
        .into_response()
}
```

Then add the struct next to the other view structs (just after
`LedgerPositionView`, ~line 91):

```rust
/// The **optional** body of `POST /positions/{instrument_id}/close`.
///
/// Every field is optional with a serde default, and unknown fields are
/// ignored, so the two pre-existing callers keep working unchanged: the legacy
/// React client sends no body and no `Content-Type` at all
/// (`web/src/api/orders.ts:25`), and the MCP server sends `{}`
/// (`services/mcp-server/src/server.rs:307-313`). Under axum 0.8's
/// `OptionalFromRequest` for `Json` (`axum-0.8.9/src/json.rs:116-136`), a
/// missing `Content-Type` yields `None` and never a rejection.
///
/// **Why this exists (finding B4-C1).** Without a caller-supplied key the close
/// order's `client_order_id` is always server-minted, so the
/// `ON CONFLICT (client_order_id) DO NOTHING` dedup (`submit/db.rs:41-43`) can
/// never fire and every retry places a second real order. On a LONG that is
/// incidentally harmless — the broker's `held_for_orders` drives
/// `qty_available` to zero and the second attempt 409s. On a **SHORT** it is
/// not: `close::closeable_side_qty` deliberately leaves the cover unclamped by
/// `qty_available`, sizing from the ledger, which does not move until the cover
/// *fills* — so two covers inside that window each buy the full short and the
/// position ends up **long by the same size**, with no protective legs. The
/// risk engine does not catch it: its only net-position rule blocks a *sell*
/// below zero (`risk/validate.rs:245-246`), not a *buy* above zero.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
pub(crate) struct CloseRequest {
    #[serde(default)]
    pub client_order_id: Option<String>,
}
```

Change the `close_position` signature and its first statements. Replace lines
307-311 so the head of the function reads:

```rust
async fn close_position(
    State(st): State<SubmitState>,
    Path(instrument_id): Path<String>,
    // MUST be last: a body-consuming extractor. `Option<Json<_>>` makes the
    // body genuinely optional (axum 0.8 `OptionalFromRequest`).
    body: Option<Json<CloseRequest>>,
) -> axum::response::Response {
    let supplied_raw = body.and_then(|Json(b)| b.client_order_id);
    let supplied_id = match client_id::validate_optional(supplied_raw.as_deref()) {
        Ok(id) => id,
        Err(message) => return bad_client_order_id("close", message),
    };

    let ledger = match db::net_position(&st.pool, &instrument_id).await {
```

Then change the **final line** of `close_position` (was `submit_order(&st, close_req, None).await`) to:

```rust
    submit_order(&st, close_req, supplied_id).await
```

- [ ] **Step 8: Run the tests to verify they pass**

Run: `cargo test -p core-api close`
Expected: PASS — the three `CloseRequest` tests plus the existing close tests.

- [ ] **Step 9: Delegate `place` to the shared helper**

DRY: `place` currently inlines the same validation. In
`services/core-api/src/submit/http.rs`, replace the
`let supplied_id = match req.client_order_id.as_deref() { ... };` block (lines
265-303) with:

```rust
    let supplied_id = match client_id::validate_optional(req.client_order_id.as_deref()) {
        Ok(id) => id,
        Err(message) => return bad_client_order_id("order", message),
    };
```

**Behaviour must be byte-identical** — same status, same body shape, same metric
name and label. This is a refactor, not a change.

The one deliberate difference: the log line gains a `context` field
(`"order"` / `"close"`) and drops the subject from its message, because one
function now serves both call sites. If any dashboard or alert greps the old
literal `"rejected order: malformed caller-supplied client_order_id"`, keep the
message and pass it in instead — check before changing it.

- [ ] **Step 10: Run the full core-api suite**

Run: `cargo test -p core-api`
Expected: PASS, no count regression versus before this task.

- [ ] **Step 11: Run the workspace gate**

```bash
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

Expected: all three exit 0. Run `fmt --all --check` **bare** — do not pipe it.

- [ ] **Step 12: Commit**

```bash
git add services/core-api/src/submit/client_id.rs services/core-api/src/submit/http.rs
git commit -m "feat(core-api): optional client_order_id on POST /positions/{id}/close

Without a caller-supplied key the close order's client_order_id is always
server-minted, so the ON CONFLICT dedup can never fire and every retry places
a second real order. On a LONG the broker's held_for_orders makes the second
attempt 409. On a SHORT it does not: closeable_side_qty leaves the cover
unclamped by qty_available and sizes from the ledger, which does not move
until the cover fills -- so two covers each buy the full short and the
position ends up long by the same size, with no protective legs. Nothing
downstream rejects it; the shortability gate only blocks sells below zero.

The body is optional and its one field defaults, so both existing callers are
unaffected (legacy React sends no Content-Type; MCP sends {}). Both pinned by
test. place() now delegates to the same client_id::validate_optional."
```

---

## Task 2: web-ui — the pure per-row action state machine

**Files:**
- Create: `services/web-ui/src/trading/action.rs`
- Modify: `services/web-ui/src/trading/mod.rs`

**Interfaces:**
- Consumes: `crate::order::id::new_client_order_id()` (exists, `order/id.rs:45`).
- Produces: `RowAction`, `Armed`, `ActionOutcome`, `ActionPhase`, `ArmOutcome`, `DisarmOutcome`, `SettleOutcome`, and the four transitions `arm`, `disarm`, `begin`, `settle`.

**Design notes — read before writing code.**

1. **One armed row, panel-owned.** The spec requires the armed state be lifted to
   the panel as an `Option<key>`, "so only one row can be armed and a re-sort
   cannot reattach it to a different position". `ActionPhase` is therefore a
   single value owned by the screen, not per-row state, and every transition is
   keyed on the instrument.
2. **The idempotency key is minted at ARM time, not at confirm.** That is what
   makes a retry after an unknown outcome (`Unreachable`, `Failed`) reuse the
   same key and hit the dedup. Minting at confirm would mint a *new* key per
   click, which is precisely finding B4-C1.
3. **The armed snapshot carries `ledger_qty`.** Rows re-render live from the
   websocket, so the number beside the button can change between arming and
   confirming. Confirming against a changed number is a different trade than the
   one the operator reviewed — `begin` refuses it and disarms. This is the
   Branch 4 analogue of Branch 3's "remint whenever any field of the draft
   changes".
4. **`#[must_use]` on every outcome**, matching `order/state.rs`. A refusal a
   caller can silently drop is not a guard.

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/trading/action.rs` with only the `mod tests` block for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn armed_close(phase: &mut ActionPhase) -> String {
        let out = arm(phase, "AAPL.US", RowAction::Close, "10");
        assert_eq!(out, ArmOutcome::Armed);
        match phase {
            ActionPhase::Armed(a) => a.client_order_id.clone(),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn arming_a_row_mints_an_idempotency_key_once() {
        let mut phase = ActionPhase::Idle;
        let key = armed_close(&mut phase);
        assert!(
            key.starts_with("capy-"),
            "close must carry a client-minted key: {key}"
        );
    }

    #[test]
    fn confirming_reuses_the_key_minted_at_arm_time() {
        // Finding B4-C1: minting at confirm would produce a NEW key per click,
        // so a retry after an unknown outcome would place a SECOND live order.
        let mut phase = ActionPhase::Idle;
        let armed_key = armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("begin must accept an unchanged row");
        assert_eq!(sent.client_order_id, armed_key);
    }

    #[test]
    fn arming_a_second_row_replaces_the_first_so_only_one_is_ever_armed() {
        // The spec's requirement: a single arm at the panel, not per-row state,
        // so a re-sort cannot leave a stale armed row behind.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::Armed
        );
        match &phase {
            ActionPhase::Armed(a) => assert_eq!(a.instrument_id, "BTC-USD.X"),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn the_two_actions_on_one_instrument_are_distinct_arms() {
        let mut phase = ActionPhase::Idle;
        arm(&mut phase, "AAPL.US", RowAction::Close, "10");
        arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10");
        match &phase {
            ActionPhase::Armed(a) => assert_eq!(a.action, RowAction::CancelOrders),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn begin_refuses_when_the_ledger_quantity_changed_since_arming() {
        // Rows re-render live from the websocket. Confirming against a number
        // the operator never reviewed is a different trade -- refuse, and
        // disarm so they must look again.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(
            begin(&mut phase, "12").is_none(),
            "a changed ledger qty must refuse the confirm"
        );
        assert_eq!(phase, ActionPhase::Idle);
    }

    #[test]
    fn a_ledger_quantity_that_differs_only_in_scale_is_not_a_change() {
        // "10" and "10.00" are the same position. A string compare here would
        // refuse every crypto confirm -- the same wolf-crying the positions
        // merge already avoids.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(begin(&mut phase, "10.00").is_some());
    }

    #[test]
    fn begin_is_a_synchronous_atomic_guard_against_a_second_confirm() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        assert!(begin(&mut phase, "10").is_some());
        assert!(
            begin(&mut phase, "10").is_none(),
            "a second confirm in the same frame must be refused"
        );
    }

    #[test]
    fn arming_and_disarming_are_both_refused_while_in_flight() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        begin(&mut phase, "10").expect("first confirm");
        assert_eq!(
            arm(&mut phase, "BTC-USD.X", RowAction::Close, "0.5"),
            ArmOutcome::RefusedInFlight
        );
        assert_eq!(disarm(&mut phase), DisarmOutcome::RefusedInFlight);
    }

    #[test]
    fn settle_matches_on_the_key_actually_sent() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        assert_eq!(
            settle(&mut phase, &sent.client_order_id, ActionOutcome::Done),
            SettleOutcome::Settled
        );
    }

    #[test]
    fn a_late_response_from_a_superseded_action_is_ignored() {
        // The whole late-response defense: a response whose key is not the one
        // in flight must never clobber the current phase.
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        settle(&mut phase, &sent.client_order_id, ActionOutcome::Done);

        let before = phase.clone();
        assert_eq!(
            settle(
                &mut phase,
                "capy-00000000-0000-0000-0000-000000000000",
                ActionOutcome::Done
            ),
            SettleOutcome::Ignored
        );
        assert_eq!(phase, before, "an ignored settle must not mutate the phase");
    }

    #[test]
    fn cancel_orders_does_not_mint_an_order_key() {
        // Cancel-open-orders places no order, so there is no idempotency key to
        // mint. Minting one would imply a dedup that does not exist.
        let mut phase = ActionPhase::Idle;
        arm(&mut phase, "AAPL.US", RowAction::CancelOrders, "10");
        match &phase {
            ActionPhase::Armed(a) => assert!(a.client_order_id.is_empty()),
            other => panic!("expected Armed, got {other:?}"),
        }
    }

    #[test]
    fn settling_leaves_the_outcome_addressable_to_its_row() {
        let mut phase = ActionPhase::Idle;
        armed_close(&mut phase);
        let sent = begin(&mut phase, "10").expect("confirm");
        settle(&mut phase, &sent.client_order_id, ActionOutcome::Done);
        match &phase {
            ActionPhase::Settled {
                instrument_id,
                action,
                ..
            } => {
                assert_eq!(instrument_id, "AAPL.US");
                assert_eq!(*action, RowAction::Close);
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui action::`
Expected: FAIL to compile — every type and function is undefined.

- [ ] **Step 3: Implement the state machine**

Write the module body above the `mod tests` block:

```rust
//! The pure state machine behind the positions panel's per-row **Close** and
//! **Cancel-open-orders** affordances. No rsx, no signals, no I/O — every rule
//! that decides whether a real broker call fires is a unit-tested function
//! here, not an inference from a rendered page.
//!
//! **One armed row, owned by the panel.** [`ActionPhase`] is a single value the
//! screen owns, never per-row state. That is what makes "only one row can be
//! armed" true by construction, and it is why a re-sort cannot reattach an arm
//! to a different position: the arm names its instrument, and a row renders its
//! confirm UI only when that name matches.
//!
//! **The idempotency key is minted when a Close is ARMED, not when it is
//! confirmed** (finding B4-C1). A retry after an unknown outcome must reuse the
//! same key so core-api's `ON CONFLICT (client_order_id) DO NOTHING` dedup
//! fires; minting per click is exactly the bug. Cancel-open-orders mints
//! nothing — it places no order, so there is no dedup to key.
//!
//! **A confirm is refused when the ledger quantity moved.** Rows re-render live
//! from the websocket, so the number beside the button can change between
//! arming and confirming. Confirming against a number the operator never
//! reviewed is a different trade. Compared as `Decimal`, never as a string, so
//! `"10"` and `"10.00"` are the same position — the same rule
//! `crate::trading::positions` applies to every zero and equality decision.

use std::str::FromStr;

use rust_decimal::Decimal;

/// Which mutating affordance a row offers. Both act account-wide on a
/// single-operator platform (CLAUDE.md #9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    /// `POST /positions/{id}/close` — places a real market order.
    Close,
    /// `POST /positions/{id}/cancel-orders` — cancels that instrument's resting
    /// orders. Places nothing.
    CancelOrders,
}

impl RowAction {
    /// Whether this action places an order, and therefore needs a
    /// caller-minted idempotency key.
    fn places_an_order(self) -> bool {
        matches!(self, RowAction::Close)
    }
}

/// A row the operator has armed but not yet confirmed. Carries everything the
/// confirm will send, snapshotted at arm time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Armed {
    pub instrument_id: String,
    pub action: RowAction,
    /// The idempotency key for a [`RowAction::Close`], minted here so a retry
    /// reuses it. **Empty** for [`RowAction::CancelOrders`], which places no
    /// order.
    pub client_order_id: String,
    /// The ledger quantity displayed when the row was armed — the number the
    /// operator actually reviewed, and the one `POST /positions/{id}/close`
    /// will act on (spec finding I3).
    pub ledger_qty: String,
}

/// What the operator's action ultimately did. Rendered beside the row and never
/// auto-dismissed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Succeeded and needs no further operator attention.
    Done,
    /// Succeeded, but with something the operator must read (a partial cancel,
    /// a duplicate, a broker refusal). `code` is a stable identifier, never an
    /// interpolated server error string.
    Attention { code: String, detail: String },
    /// Failed, or its fate is unknown. Retryable with the same key.
    Failed { code: String, detail: String },
}

/// The panel's single action phase.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActionPhase {
    /// Nothing armed.
    #[default]
    Idle,
    /// One row armed, awaiting confirm or disarm.
    Armed(Armed),
    /// A broker call is in flight for this row. No other row may be armed and
    /// this one may not be re-confirmed.
    InFlight(Armed),
    /// The call finished. The outcome stays on screen until the operator arms
    /// something else.
    Settled {
        instrument_id: String,
        action: RowAction,
        outcome: ActionOutcome,
    },
}

impl ActionPhase {
    /// The row currently armed or in flight, if any. The panel uses this to
    /// decide which row renders its confirm UI.
    pub fn active(&self) -> Option<&Armed> {
        match self {
            ActionPhase::Armed(a) | ActionPhase::InFlight(a) => Some(a),
            _ => None,
        }
    }

    /// True while a broker call is outstanding. Every control on the panel is
    /// disabled on this.
    pub fn is_in_flight(&self) -> bool {
        matches!(self, ActionPhase::InFlight(_))
    }
}

/// Result of [`arm`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmOutcome {
    Armed,
    /// Refused: a call is in flight. Arming would strand the response.
    RefusedInFlight,
}

/// Result of [`disarm`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisarmOutcome {
    Disarmed,
    /// Refused: a call is in flight, and there is nothing to cancel
    /// client-side once the broker has the request.
    RefusedInFlight,
}

/// Result of [`settle`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleOutcome {
    Settled,
    /// The response did not belong to the call in flight — a late response
    /// from a superseded action. Dropped without touching the phase.
    Ignored,
}

/// Arm a row. Replaces any existing arm, so only one row is ever armed.
///
/// Mints the idempotency key for a [`RowAction::Close`]. Refuses while a call
/// is in flight.
pub fn arm(
    phase: &mut ActionPhase,
    instrument_id: &str,
    action: RowAction,
    ledger_qty: &str,
) -> ArmOutcome {
    if phase.is_in_flight() {
        return ArmOutcome::RefusedInFlight;
    }
    let client_order_id = if action.places_an_order() {
        crate::order::id::new_client_order_id()
    } else {
        String::new()
    };
    *phase = ActionPhase::Armed(Armed {
        instrument_id: instrument_id.to_string(),
        action,
        client_order_id,
        ledger_qty: ledger_qty.to_string(),
    });
    ArmOutcome::Armed
}

/// Disarm, discarding the minted key. Refuses while a call is in flight.
pub fn disarm(phase: &mut ActionPhase) -> DisarmOutcome {
    if phase.is_in_flight() {
        return DisarmOutcome::RefusedInFlight;
    }
    *phase = ActionPhase::Idle;
    DisarmOutcome::Disarmed
}

/// Confirm the armed row: the synchronous, atomic guard that moves the phase to
/// [`ActionPhase::InFlight`] and hands back the snapshot to send.
///
/// **Must be the first statement of the confirm handler**, before any `.await`
/// or `spawn` — Dioxus polls an async handler once synchronously
/// (`dioxus-core-0.7.9/src/events.rs:336-348`) and a signal write lands
/// immediately (`dioxus-signals-0.7.9/src/signal.rs:440`), so a second
/// same-frame confirm really does observe `InFlight` and is refused.
///
/// Returns `None` — and **disarms** — when the row is not armed, when a call is
/// already in flight, or when `current_ledger_qty` no longer matches the
/// quantity the operator armed against. Send the returned [`Armed`]; never
/// re-read the row.
pub fn begin(phase: &mut ActionPhase, current_ledger_qty: &str) -> Option<Armed> {
    let ActionPhase::Armed(armed) = phase else {
        return None;
    };
    if !same_quantity(&armed.ledger_qty, current_ledger_qty) {
        // The number moved out from under the operator. Refuse and disarm so
        // they must look at the new figure before acting on it.
        *phase = ActionPhase::Idle;
        return None;
    }
    let armed = armed.clone();
    *phase = ActionPhase::InFlight(armed.clone());
    Some(armed)
}

/// Record the outcome of the in-flight call, **matched on the key actually
/// sent**. A response whose key is not the one in flight is a late response
/// from a superseded action and is dropped without touching the phase.
///
/// For a [`RowAction::CancelOrders`] the key is the empty string (nothing is
/// minted), which still matches correctly because only one call is ever in
/// flight.
pub fn settle(phase: &mut ActionPhase, sent_key: &str, outcome: ActionOutcome) -> SettleOutcome {
    let ActionPhase::InFlight(armed) = phase else {
        return SettleOutcome::Ignored;
    };
    if armed.client_order_id != sent_key {
        return SettleOutcome::Ignored;
    }
    *phase = ActionPhase::Settled {
        instrument_id: armed.instrument_id.clone(),
        action: armed.action,
        outcome,
    };
    SettleOutcome::Settled
}

/// Whether two wire quantities denote the same position. Compared as
/// `Decimal`, so `"10"` and `"10.00"` agree.
///
/// Two values that cannot both be parsed fall back to an exact string compare:
/// an unreadable quantity is *unknown*, and treating unknown-vs-unknown as
/// "changed" would refuse every confirm on a row whose figure we cannot read,
/// while treating it as "same" would let a genuinely different unreadable value
/// through. Exact equality is the only defensible answer for that case.
fn same_quantity(armed: &str, current: &str) -> bool {
    match (
        Decimal::from_str(armed.trim()),
        Decimal::from_str(current.trim()),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => armed == current,
    }
}
```

- [ ] **Step 4: Declare the module**

In `services/web-ui/src/trading/mod.rs`, add `pub mod action;`, keeping the list
alphabetical (`action`, `blotter`, `cancel` after Task 3, `positions`).

- [ ] **Step 5: Correct the module doc, which this task falsifies**

`trading/mod.rs`'s doc currently claims "Nothing in this module can place,
modify, cancel, or close an order — it is the read-only merge logic behind the
two panels, **and it stays that way**." That is no longer true. Replace that
paragraph with:

```rust
//! Most of this module is the read-only merge logic behind the two panels.
//! `action` and `cancel` are the exception, added in SP3 Branch 4: they are the
//! pure decision logic behind the positions panel's per-row **Close** and
//! **Cancel-open-orders** affordances. They still contain no I/O — they decide
//! *whether* and *with what key* a mutating call fires; `crate::api` makes it.
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cargo test -p web-ui action::`
Expected: PASS (12 tests).

- [ ] **Step 7: Verify WASM still builds**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0. (`rust_decimal` and `crate::order::id` are already WASM-safe — Branch 3 proved both.)

- [ ] **Step 8: Run the workspace gate and commit**

```bash
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings

git add services/web-ui/src/trading/action.rs services/web-ui/src/trading/mod.rs
git commit -m "feat(web-ui): pure per-row action state machine for close/cancel

One armed row owned by the panel, so only one can ever be armed and a re-sort
cannot reattach it. The close idempotency key is minted at ARM time, not at
confirm, so a retry after an unknown outcome reuses it and hits core-api's
dedup. A confirm is refused when the ledger quantity moved since arming --
rows re-render live from the websocket, and confirming against a number the
operator never reviewed is a different trade. Quantities compare as Decimal."
```

---

## Task 3: web-ui — classify the cancel-orders response

The spec's one explicit Branch 4 wire rule: `POST /positions/{id}/cancel-orders`
returns **200 even when `failed > 0`**, and a non-zero `failed` is an error
state in the UI.

**Files:**
- Create: `services/web-ui/src/trading/cancel.rs`
- Modify: `services/web-ui/src/trading/mod.rs`

**Interfaces:**
- Produces: `CancelOutcome`, `classify_cancel_response(status: u16, body: &str) -> CancelOutcome`.
- Consumed by: `api::cancel_orders_for_instrument` (Task 4).

**Wire shapes, verified against `20fec17`:**
- 200 → `{"instrument_id": "...", "canceled": <u32>, "failed": <u32>}` (`submit/http.rs:239-247`)
- 404 → `{"error": "unknown instrument X"}` or `{"error": "no alpaca venue for X"}` (`http.rs:218-229`)
- 502 → `{"error": "list_open_orders_for_symbol: ..."}` (`http.rs:248-251`)
- The `err()` envelope is always `{"error": "<message>"}` (`http.rs:512-514`), and **that message embeds internal detail** — it must never be surfaced or logged.

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/trading/cancel.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_cancel_reports_the_count() {
        let out =
            classify_cancel_response(200, r#"{"instrument_id":"AAPL.US","canceled":3,"failed":0}"#);
        assert_eq!(
            out,
            CancelOutcome::Cancelled {
                canceled: 3,
                failed: 0
            }
        );
    }

    #[test]
    fn a_two_hundred_with_failures_is_an_error_state_not_a_success() {
        // The spec's explicit Branch 4 rule. core-api answers 200 because a
        // partial cancel is not a server error -- but for the operator it is an
        // error: some orders are still resting.
        let out =
            classify_cancel_response(200, r#"{"instrument_id":"AAPL.US","canceled":1,"failed":2}"#);
        assert_eq!(
            out,
            CancelOutcome::PartiallyFailed {
                canceled: 1,
                failed: 2
            }
        );
        assert!(out.is_error(), "failed > 0 must read as an error");
    }

    #[test]
    fn nothing_to_cancel_is_informational_not_an_error() {
        // Zero resting orders is the normal case for a position with no
        // protective legs. Rendering it as a failure would train the operator
        // to ignore the colour.
        let out =
            classify_cancel_response(200, r#"{"instrument_id":"AAPL.US","canceled":0,"failed":0}"#);
        assert_eq!(out, CancelOutcome::NothingToCancel);
        assert!(!out.is_error());
    }

    #[test]
    fn an_unreadable_two_hundred_body_is_an_error_never_a_silent_success() {
        // We cannot prove anything was cancelled. Claiming success here would
        // put a lie on screen next to a position that may still be exposed.
        let out = classify_cancel_response(200, "not json at all");
        assert!(out.is_error(), "an unreadable 200 must not read as success");
        assert_eq!(
            out,
            CancelOutcome::Failed {
                code: "unreadable_response".into()
            }
        );
    }

    #[test]
    fn status_codes_map_to_their_own_variants() {
        assert_eq!(
            classify_cancel_response(401, ""),
            CancelOutcome::SessionExpired
        );
        assert_eq!(classify_cancel_response(403, ""), CancelOutcome::Forbidden);
        assert_eq!(
            classify_cancel_response(404, r#"{"error":"unknown instrument X"}"#),
            CancelOutcome::Unavailable
        );
    }

    #[test]
    fn a_server_error_never_surfaces_the_servers_message() {
        // core-api's err() envelope embeds internal state -- "map: ...",
        // "list_open_orders_for_symbol: ...". None of it may reach a screen or
        // a log.
        let out = classify_cancel_response(
            502,
            r#"{"error":"list_open_orders_for_symbol: connection refused to 10.0.0.5:443"}"#,
        );
        assert_eq!(
            out,
            CancelOutcome::Failed {
                code: "bad_gateway".into()
            }
        );
        match out {
            CancelOutcome::Failed { code } => {
                assert!(!code.contains("10.0.0.5"), "no internal detail may escape");
                assert!(!code.contains("connection refused"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn an_unexpected_status_is_a_failure_rather_than_a_silent_success() {
        assert_eq!(
            classify_cancel_response(418, ""),
            CancelOutcome::Failed {
                code: "unexpected_status".into()
            }
        );
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui cancel::`
Expected: FAIL to compile — `CancelOutcome` and `classify_cancel_response` undefined.

- [ ] **Step 3: Implement the classification**

Write above the `mod tests` block:

```rust
//! Pure classification of the `POST /positions/{id}/cancel-orders` response.
//!
//! **The rule this module exists for:** core-api answers **200 even when
//! `failed > 0`** (`core-api/src/submit/http.rs:205-213`) — a partial cancel is
//! not a server error, and the operator needs the counts. But for the operator
//! it *is* an error state: some orders are still resting on an instrument they
//! just tried to clear. So a 200 is not uniformly a success here, and
//! [`CancelOutcome::is_error`] is what the panel colours on.
//!
//! **No server message ever escapes.** core-api's `err()` envelope
//! (`http.rs:512-514`) embeds internal state — connection strings, symbol
//! lookups, function names. Every variant here carries a fixed `code` this
//! module chose, never a string from the wire.

/// What a cancel-open-orders attempt did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Every resting order on the instrument was cancelled.
    Cancelled { canceled: u32, failed: u32 },
    /// 200, but the broker refused some cancels. **An error state** — orders
    /// are still resting.
    PartiallyFailed { canceled: u32, failed: u32 },
    /// 200 with nothing to do. Informational: a position with no protective
    /// legs is the normal case for a manually-opened one.
    NothingToCancel,
    /// 401.
    SessionExpired,
    /// 403 — a CSRF or role refusal.
    Forbidden,
    /// 404 — unknown instrument, no Alpaca venue, or trading disarmed on this
    /// deployment (spec finding I5 unmounts the whole router).
    Unavailable,
    /// Anything else, carried as a code this module chose.
    Failed { code: String },
    /// The server function could not reach core-api. The cancel may or may not
    /// have landed.
    Unreachable,
}

impl CancelOutcome {
    /// Whether this outcome demands operator attention. **A partial cancel is
    /// an error even though the wire said 200.**
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            CancelOutcome::PartiallyFailed { .. }
                | CancelOutcome::SessionExpired
                | CancelOutcome::Forbidden
                | CancelOutcome::Unavailable
                | CancelOutcome::Failed { .. }
                | CancelOutcome::Unreachable
        )
    }
}

/// Map a status + body to a [`CancelOutcome`]. Pure; never logs.
pub fn classify_cancel_response(status: u16, body: &str) -> CancelOutcome {
    match status {
        200 => {
            let json: serde_json::Value = match serde_json::from_str(body) {
                Ok(v) => v,
                // We cannot prove anything was cancelled. Reporting success
                // would put a lie on screen beside a possibly-exposed position.
                Err(_) => {
                    return CancelOutcome::Failed {
                        code: "unreadable_response".into(),
                    }
                }
            };
            let num = |key: &str| json.get(key).and_then(serde_json::Value::as_u64);
            let (Some(canceled), Some(failed)) = (num("canceled"), num("failed")) else {
                return CancelOutcome::Failed {
                    code: "unreadable_response".into(),
                };
            };
            let canceled = canceled as u32;
            let failed = failed as u32;
            if failed > 0 {
                CancelOutcome::PartiallyFailed { canceled, failed }
            } else if canceled == 0 {
                CancelOutcome::NothingToCancel
            } else {
                CancelOutcome::Cancelled { canceled, failed }
            }
        }
        401 => CancelOutcome::SessionExpired,
        403 => CancelOutcome::Forbidden,
        404 => CancelOutcome::Unavailable,
        502 => CancelOutcome::Failed {
            code: "bad_gateway".into(),
        },
        s if (500..600).contains(&s) => CancelOutcome::Failed {
            code: "server_error".into(),
        },
        _ => CancelOutcome::Failed {
            code: "unexpected_status".into(),
        },
    }
}
```

- [ ] **Step 4: Declare the module**

In `services/web-ui/src/trading/mod.rs`, add `pub mod cancel;` keeping the list alphabetical.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p web-ui cancel::`
Expected: PASS (7 tests).

- [ ] **Step 6: Gate and commit**

```bash
cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings

git add services/web-ui/src/trading/cancel.rs services/web-ui/src/trading/mod.rs
git commit -m "feat(web-ui): classify the cancel-open-orders response

core-api answers 200 even when failed > 0 -- a partial cancel is not a server
error, but for the operator it is: orders are still resting. is_error() is what
the panel colours on, so a 200 is not uniformly a success. No server message
ever escapes; every variant carries a code this module chose."
```

---

## Task 4: web-ui — the two `#[server]` proxies

**Files:**
- Modify: `services/web-ui/src/api.rs`

**Interfaces:**
- Consumes: `crate::server::origin::require_same_origin`, `crate::server::proxy::forward_post_json_csrf`, `csrf_header_value`, `safe_error_kind` (all exist in `api.rs`/`server/`), `crate::order::state::{SubmitOutcome, classify_place_response}`, `crate::trading::cancel::{CancelOutcome, classify_cancel_response}`.
- Produces:
  - `api::close_position(instrument_id: String, client_order_id: String, csrf_token: Option<String>) -> Result<SubmitOutcome, ServerFnError>`
  - `api::cancel_orders_for_instrument(instrument_id: String, csrf_token: Option<String>) -> Result<CancelOutcome, ServerFnError>`

**Non-negotiables for this task**, carried from Branch 3's Task 6 review:
1. `require_same_origin("<fn name>")?` is the **literal first statement** of each fn, before anything reads an argument.
2. Neither fn ever self-fetches the CSRF token. The parameter is named `csrf_token`, which shadows the module-level `csrf_token` server fn inside the body, making an accidental self-fetch a **compile error**. Keep that name.
3. Nothing logs the body, the token, or the response body — only path, numeric status, and a fixed error kind.
4. A transport failure returns `Ok(...Unreachable)`, never `Err`. An `Err` means the *request itself* was refused (the origin guard) and is not retryable.

Close reuses `SubmitOutcome`/`classify_place_response` because the close route
ends in `submit_order`, so it emits the **same envelope** as `POST /orders` —
202, 200-duplicate, 422, 409, 502. That is not a coincidence to be re-derived;
it is why no second classifier is written.

- [ ] **Step 1: Write the failing tests**

Append to `services/web-ui/src/api.rs`'s `mod place_order_tests`:

```rust
#[tokio::test]
async fn close_position_refuses_without_a_request_context() {
    // Regression pin, same shape as place_order's: require_same_origin MUST be
    // the literal first statement. With no FullstackContext the guard denies
    // and this is Err. If a future edit moves or deletes the guard, the call
    // falls through to forward_post_json_csrf, reaches no server, and returns
    // Ok(SubmitOutcome::Unreachable) -- so an Ok here proves the guard is gone.
    // DO NOT "fix" this test by asserting Ok.
    let r = close_position(
        "AAPL.US".into(),
        "capy-1f9a2c3d-4e5b-6a7b-8c9d-0e1f2a3b4c5d".into(),
        None,
    )
    .await;
    assert!(r.is_err(), "the origin guard must refuse without a context");
}

#[tokio::test]
async fn cancel_orders_refuses_without_a_request_context() {
    let r = cancel_orders_for_instrument("AAPL.US".into(), None).await;
    assert!(r.is_err(), "the origin guard must refuse without a context");
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui close_position_refuses cancel_orders_refuses`
Expected: FAIL to compile — both functions undefined.

- [ ] **Step 3: Implement the two server fns**

Append to `services/web-ui/src/api.rs`, after `place_order`:

```rust
/// `POST /positions/{instrument_id}/close` — places a real market order to
/// flatten the instrument's ledger position.
///
/// **`client_order_id` is required here, unlike on the wire**, because this app
/// must never let the server mint the key: without a caller-supplied key the
/// dedup cannot fire, and on a SHORT two closes each buy the full short and
/// leave the operator long by the same size (finding B4-C1; see
/// `core-api/src/submit/http.rs::CloseRequest`). The caller mints it once, at
/// arm time (`crate::trading::action::arm`), and reuses it on every retry.
///
/// Returns the same [`crate::order::state::SubmitOutcome`] as [`place_order`]:
/// the close route ends in core-api's shared `submit_order`, so it emits the
/// identical envelope (202 / 200-duplicate / 422 / 409 / 502). One classifier,
/// deliberately.
///
/// A 409 arrives as `SubmitOutcome::Refused { code }` and is the ordinary
/// "nothing closeable" answer — a flat ledger, or a long whose shares the
/// broker already holds against the first close. Not a failure to retry.
///
/// Never logs the token or any response body.
#[server]
pub async fn close_position(
    instrument_id: String,
    client_order_id: String,
    csrf_token: Option<String>,
) -> Result<crate::order::state::SubmitOutcome, ServerFnError> {
    // MUST be the first statement, before anything reads an argument.
    crate::server::origin::require_same_origin("close_position")?;

    let path = format!(
        "/positions/{}/close",
        urlencoding::encode(instrument_id.trim())
    );
    let body = serde_json::json!({ "client_order_id": client_order_id });

    let resp = match crate::server::proxy::forward_post_json_csrf(
        &path,
        &body,
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/positions/{}/close",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            // Not an Err: the close may or may not have reached core-api, so
            // the panel must be able to offer a same-key retry.
            return Ok(crate::order::state::SubmitOutcome::Unreachable);
        }
    };

    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(path = "/positions/{}/close", status, "close proxied");
    Ok(crate::order::state::classify_place_response(
        status,
        &body,
        &client_order_id,
    ))
}

/// `POST /positions/{instrument_id}/cancel-orders` — cancels that one
/// instrument's resting orders. Places nothing, so there is no idempotency key:
/// a repeated cancel of an already-cancelled order is harmless.
///
/// **A 200 is not uniformly a success** — core-api answers 200 even when
/// `failed > 0`. See `crate::trading::cancel`.
///
/// Never logs the token or any response body.
#[server]
pub async fn cancel_orders_for_instrument(
    instrument_id: String,
    csrf_token: Option<String>,
) -> Result<crate::trading::cancel::CancelOutcome, ServerFnError> {
    // MUST be the first statement, before anything reads an argument.
    crate::server::origin::require_same_origin("cancel_orders_for_instrument")?;

    let path = format!(
        "/positions/{}/cancel-orders",
        urlencoding::encode(instrument_id.trim())
    );

    let resp = match crate::server::proxy::forward_post_json_csrf(
        &path,
        &serde_json::json!({}),
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/positions/{}/cancel-orders",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(crate::trading::cancel::CancelOutcome::Unreachable);
        }
    };

    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(
        path = "/positions/{}/cancel-orders",
        status,
        "cancel proxied"
    );
    Ok(crate::trading::cancel::classify_cancel_response(
        status, &body,
    ))
}
```

**Note on `urlencoding`:** the MCP server guards this path with
`is_safe_path_segment` because a crafted `instrument_id` can be collapsed by URL
dot-segment normalization (`services/mcp-server/src/tools/action.rs:21-29`).
Here the id comes from a registry-derived row rather than free text, but encode
it anyway — defence in depth costs nothing.

- [ ] **Step 4: Add the dependency if absent**

Check first:

```bash
grep -n "urlencoding\|percent-encoding" services/web-ui/Cargo.toml Cargo.toml
```

If a percent-encoding helper is **already** in the tree, use that one rather
than adding a second. Otherwise add `urlencoding = "2"` to the root
`[workspace.dependencies]` and `urlencoding = { workspace = true }` to
`services/web-ui/Cargo.toml`.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p web-ui close_position_refuses cancel_orders_refuses`
Expected: PASS (2 tests).

- [ ] **Step 6: Verify the guard is load-bearing**

Temporarily comment out the `require_same_origin` line in `close_position`,
re-run the test, and confirm it **fails** (returns `Ok(Unreachable)`). Then
restore the line. A guard whose removal leaves the suite green is not a guard.

Run: `cargo test -p web-ui close_position_refuses`
Expected with the guard commented out: FAIL. With it restored: PASS.

- [ ] **Step 7: Gate and commit**

```bash
cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings

git add services/web-ui/src/api.rs services/web-ui/Cargo.toml Cargo.toml
git commit -m "feat(web-ui): close and cancel-orders server proxies

Both open with require_same_origin as the literal first statement, both take
the CSRF token as a body argument (the parameter name shadows the module-level
csrf_token server fn, so an accidental self-fetch is a compile error), and
neither logs a token or a response body. Close requires a caller-minted
client_order_id and reuses classify_place_response, since the close route ends
in the same submit_order and emits the same envelope."
```

---

## Task 5: web-ui — extract the positions panel and add the inline confirm

**Files:**
- Create: `services/web-ui/src/components/positions_panel.rs`
- Modify: `services/web-ui/src/components/mod.rs`
- Modify: `services/web-ui/src/screens/trading.rs` (delete the inline `PositionsPanel`, lines 675-758)

**Interfaces:**
- Consumes: `crate::trading::positions::PositionRow`, `crate::trading::action::{ActionPhase, ActionOutcome, RowAction}`, and the panel helpers currently private in `screens/trading.rs` (`panel_state`, `PanelState`, `qty_cell`, `position_row_class`, `disagreement_note`, `live_disagreement_note`, `effective_broker_disagrees`).
- Produces: `PositionsPanel` with props `rows`, `broker_unavailable`, `loading`, `phase`, `can_act`, `on_arm`, `on_disarm`, `on_confirm`.

**Move, don't rewrite.** The existing table markup, the two disagreement note
rows, and the helper functions move **verbatim**. The only additions are the
actions column, the inline confirm row, and the outcome row. A reviewer must be
able to diff the moved parts and see no change.

**Safety properties this component must satisfy** (the reviewer will check each by reading the rsx):

1. **No `<form>` and no `r#type: "submit"` anywhere.** Every button is
   `r#type: "button"` with an `onclick`. Branch 3 established this after finding
   L1; a native submit navigates and puts state in the URL.
2. **Every button carries `disabled:`** bound to a signal true while
   `phase.is_in_flight()`. `disabled` is display-only in this codebase's
   doctrine — the real guard is `action::begin`/`arm` — but both must be present.
3. **The confirm row renders only for the row whose `instrument_id` matches
   `phase.active()`.** This is what makes a re-sort unable to reattach the arm.
4. **The armed row shows the `ledger_qty` snapshot from `Armed`, not the live
   cell**, so the operator confirms against the number they armed on. When the
   live value has since diverged, say so.
5. **No `dangerous_inner_html`.** Every outcome code and detail interpolates as
   a text node.
6. **No auto-dismiss timer.** An outcome stays until the operator arms something
   else.
7. **Every `for` loop is keyed on content** (`instrument_id`), never an index.
8. **No `f64`.** Quantities render as the verbatim strings they arrived as.
9. **When `can_act` is false** (trading disarmed per `GET /capabilities`), no
   action button renders **at all** — not a disabled one. A disabled button on a
   deployment that will never enable it is a dead control.

- [ ] **Step 1: Write the failing tests for the pure helpers**

The rsx tree is not rendered by any test in this codebase (a structural limit
named in Branch 3's Task 7 review), so the testable surface is the pure
copy/label helpers. Add a `mod tests` block at the bottom of
`services/web-ui/src/components/positions_panel.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_close_confirm_names_the_quantity_the_server_will_act_on() {
        // Finding I3: three numbers claim to be "the position" and the server
        // uses the ledger one. The confirm copy must name that number, not
        // whichever the row happened to show.
        let copy = close_confirm_copy("AAPL.US", "10");
        assert!(copy.contains("AAPL.US"), "{copy}");
        assert!(copy.contains("10"), "{copy}");
    }

    #[test]
    fn the_close_confirm_says_a_negative_ledger_is_covered_by_buying() {
        // A short's close is a BUY. An operator reading "close -5" must not
        // have to work out which side that is.
        let copy = close_confirm_copy("SOXL.US", "-5");
        assert!(
            copy.to_lowercase().contains("buy"),
            "a short close must name the buy: {copy}"
        );
    }

    #[test]
    fn the_close_confirm_says_a_positive_ledger_is_closed_by_selling() {
        let copy = close_confirm_copy("AAPL.US", "10");
        assert!(
            copy.to_lowercase().contains("sell"),
            "a long close must name the sell: {copy}"
        );
    }

    #[test]
    fn an_unreadable_ledger_quantity_does_not_claim_a_side() {
        // We do not know which side this is. Guessing would put a lie in a
        // confirmation dialog.
        let copy = close_confirm_copy("AAPL.US", "not-a-number");
        let lower = copy.to_lowercase();
        assert!(!lower.contains("sell") && !lower.contains("buy"), "{copy}");
    }

    #[test]
    fn a_stale_arm_is_called_out_by_name() {
        // The live cell moved after arming. The panel must say so rather than
        // silently showing two different numbers.
        assert!(stale_arm_note("10", "12").is_some());
        assert!(
            stale_arm_note("10", "10.00").is_none(),
            "scale is not a change"
        );
        assert!(stale_arm_note("10", "10").is_none());
    }

    #[test]
    fn an_outcome_renders_its_code_and_detail_as_plain_text() {
        let (label, detail) = outcome_copy(&ActionOutcome::Failed {
            code: "bad_gateway".into(),
            detail: "The broker could not be reached.".into(),
        });
        assert!(label.to_lowercase().contains("fail"), "{label}");
        assert_eq!(detail, "The broker could not be reached.");
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui positions_panel::`
Expected: FAIL — the module does not exist.

- [ ] **Step 3: Write the pure helpers**

Create `services/web-ui/src/components/positions_panel.rs` beginning with the
block below.

**Expect unused-import warnings until Step 5** — `dioxus::prelude`,
`ActionPhase`, `RowAction`, and `PositionRow` are consumed by the component that
moves in at Step 5, not by these helpers. Do not delete them and do not add an
`#[allow]`; Step 5 resolves it, and the clippy gate does not run until Step 8.

```rust
//! The positions panel: the account-wide positions table plus SP3 Branch 4's
//! per-row **Close** and **Cancel-open-orders** affordances.
//!
//! Moved out of `crate::screens::trading` when the actions landed — that file
//! was already 1008 lines and the confirm flow would have pushed it past the
//! point one reviewer can hold in context.
//!
//! **Arm, then confirm, inline.** Not an overlay: an overlay detaches the
//! confirmation from the row it acts on, and a re-sort underneath it would
//! leave the operator confirming against a position they are no longer looking
//! at. The armed row is a single panel-owned `ActionPhase`
//! (`crate::trading::action`), so only one row is ever armed and the confirm
//! renders only on the row whose instrument matches.
//!
//! **The confirm quotes the ledger quantity** — the number
//! `POST /positions/{id}/close` actually acts on (spec finding I3), snapshotted
//! at arm time. If the live figure moves afterwards the panel says so rather
//! than quietly showing two numbers.

use std::str::FromStr;

use dioxus::prelude::*;
use rust_decimal::Decimal;

use crate::trading::action::{ActionOutcome, ActionPhase, RowAction};
use crate::trading::positions::PositionRow;

/// The confirmation sentence for a Close, naming the instrument, the ledger
/// quantity the server will act on, and **which side that means**.
///
/// A short closes by BUYING and a long by SELLING
/// (`core-api/src/submit/close.rs::closeable_side_qty`); an operator reading
/// "close -5" should not have to derive that. When the quantity cannot be
/// parsed we name no side at all rather than guess — a wrong side in a
/// confirmation dialog is worse than an unspecific one.
pub(crate) fn close_confirm_copy(instrument_id: &str, ledger_qty: &str) -> String {
    let side = match Decimal::from_str(ledger_qty.trim()) {
        Ok(q) if q > Decimal::ZERO => Some("sell"),
        Ok(q) if q < Decimal::ZERO => Some("buy"),
        // Zero is not closeable at all; core-api answers 409. Unparseable is
        // unknown. Neither names a side.
        _ => None,
    };
    match side {
        Some(side) => format!(
            "Close {instrument_id}: market {side} against the ledger position of {ledger_qty}. \
             This places a real order, account-wide."
        ),
        None => format!(
            "Close {instrument_id}: the ledger position reads {ledger_qty}, which names no \
             closeable side. The server will answer with what it can do."
        ),
    }
}

/// A note when the live ledger figure has moved since the row was armed.
/// `None` when they agree — compared as `Decimal`, so `"10"` and `"10.00"` are
/// the same position.
pub(crate) fn stale_arm_note(armed_qty: &str, live_qty: &str) -> Option<String> {
    let same = match (
        Decimal::from_str(armed_qty.trim()),
        Decimal::from_str(live_qty.trim()),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => armed_qty == live_qty,
    };
    if same {
        None
    } else {
        Some(format!(
            "The ledger quantity changed from {armed_qty} to {live_qty} since you armed this row. \
             Confirming is disabled — arm it again to act on the new figure."
        ))
    }
}

/// A short label and an operator-facing detail for a settled action. The detail
/// is always a fixed string this app chose; no server message reaches it.
pub(crate) fn outcome_copy(outcome: &ActionOutcome) -> (String, String) {
    match outcome {
        ActionOutcome::Done => ("Done".to_string(), String::new()),
        ActionOutcome::Attention { code, detail } => {
            (format!("Needs attention ({code})"), detail.clone())
        }
        ActionOutcome::Failed { code, detail } => (format!("Failed ({code})"), detail.clone()),
    }
}
```

- [ ] **Step 4: Run the helper tests to verify they pass**

Run: `cargo test -p web-ui positions_panel::`
Expected: PASS (6 tests).

- [ ] **Step 5: Move the existing panel markup and helpers across, and commit the move alone**

Cut from `services/web-ui/src/screens/trading.rs`:
- the `PositionsPanel` component (lines 675-758),
- and the helpers only it uses: `qty_cell`, `position_row_class`,
  `disagreement_note`, `live_disagreement_note`, `effective_broker_disagrees`.
  **Move their unit tests with them** — verbatim, no edits. If
  `panel_state`/`PanelState` are shared with `OrdersBlotter`, leave them in
  `screens/trading.rs` and import them (make them `pub(crate)`).

Paste into `positions_panel.rs`. Declare `pub mod positions_panel;` in
`components/mod.rs`. The component should now compile with its original five
columns and no actions, and the moved tests should pass unchanged.

```bash
cargo test -p web-ui
git add services/web-ui/src/components/positions_panel.rs services/web-ui/src/components/mod.rs services/web-ui/src/screens/trading.rs
git commit -m "refactor(web-ui): extract PositionsPanel from screens/trading

Pure move ahead of the Branch 4 actions -- trading.rs was already 1008 lines.
Markup, helpers, and their tests move verbatim; no behaviour change."
```

- [ ] **Step 6: Add the actions column and the inline confirm**

Extend the component signature. Add a sixth `th` (`"Actions"`) and bump every
`colspan: "5"` to `"6"`:

```rust
#[component]
pub fn PositionsPanel(
    rows: ReadSignal<Vec<PositionRow>>,
    broker_unavailable: ReadSignal<bool>,
    loading: ReadSignal<bool>,
    phase: ReadSignal<ActionPhase>,
    /// False when trading is disarmed on this deployment (`GET /capabilities`
    /// `submit_enabled`). No action button renders at all in that case — a
    /// permanently-disabled control is a dead control.
    can_act: ReadSignal<bool>,
    on_arm: EventHandler<(String, RowAction, String)>,
    on_disarm: EventHandler<()>,
    on_confirm: EventHandler<()>,
) -> Element {
```

Inside the row loop, after the existing `td`s, add the actions cell:

```rust
td { class: "px-4 py-2",
    if can_act() {
        {
            let in_flight = phase().is_in_flight();
            let id_close = row.instrument_id.clone();
            let qty_close = row.ledger_qty.clone();
            let id_cancel = row.instrument_id.clone();
            let qty_cancel = row.ledger_qty.clone();
            rsx! {
                button {
                    r#type: "button",
                    class: "mr-2 rounded bg-red-600 px-2 py-1 text-xs font-semibold text-white transition disabled:opacity-50",
                    disabled: in_flight,
                    onclick: move |_| on_arm.call((id_close.clone(), RowAction::Close, qty_close.clone())),
                    "Close"
                }
                button {
                    r#type: "button",
                    class: "rounded bg-slate-600 px-2 py-1 text-xs font-semibold text-white transition disabled:opacity-50",
                    disabled: in_flight,
                    onclick: move |_| on_arm.call((id_cancel.clone(), RowAction::CancelOrders, qty_cancel.clone())),
                    "Cancel orders"
                }
            }
        }
    }
}
```

After the two existing disagreement-note rows, the confirm row — rendered
**only** when the armed instrument matches this row:

```rust
if let Some(armed) = phase().active().filter(|a| a.instrument_id == row.instrument_id) {
    {
        let stale = stale_arm_note(&armed.ledger_qty, &row.ledger_qty);
        let in_flight = phase().is_in_flight();
        let confirm_disabled = in_flight || stale.is_some();
        let prompt = match armed.action {
            RowAction::Close => close_confirm_copy(&armed.instrument_id, &armed.ledger_qty),
            RowAction::CancelOrders => format!(
                "Cancel every resting order on {}. This places no order and does not \
                 change the position — it removes protective legs if any are resting.",
                armed.instrument_id
            ),
        };
        rsx! {
            tr { key: "{row.instrument_id}-confirm",
                td { class: "bg-amber-50 px-4 py-3", colspan: "6",
                    p { class: "mb-2 text-sm text-amber-900", "{prompt}" }
                    if let Some(note) = stale.clone() {
                        p { class: "mb-2 text-xs font-semibold text-red-700", "{note}" }
                    }
                    button {
                        r#type: "button",
                        class: "mr-2 rounded bg-red-600 px-3 py-1 text-sm font-semibold text-white transition disabled:opacity-50",
                        disabled: confirm_disabled,
                        onclick: move |_| on_confirm.call(()),
                        if in_flight { "Working…" } else { "Confirm" }
                    }
                    button {
                        r#type: "button",
                        class: "rounded bg-white px-3 py-1 text-sm font-semibold text-slate-700 shadow-sm transition disabled:opacity-50",
                        disabled: in_flight,
                        onclick: move |_| on_disarm.call(()),
                        "Cancel"
                    }
                }
            }
        }
    }
}
```

And the settled-outcome row, keyed to its instrument:

```rust
if let ActionPhase::Settled { instrument_id, outcome, .. } = phase() {
    if instrument_id == row.instrument_id {
        {
            let (label, detail) = outcome_copy(&outcome);
            rsx! {
                tr { key: "{row.instrument_id}-outcome",
                    td { class: "px-4 pb-2 text-xs text-slate-700", colspan: "6",
                        span { class: "font-semibold", "{label}" }
                        if !detail.is_empty() {
                            span { " — {detail}" }
                        }
                    }
                }
            }
        }
    }
}
```

- [ ] **Step 7: Verify the safety properties by grep**

```bash
# No form, no submit button, no raw HTML injection.
grep -n "form\|submit\|dangerous_inner_html" services/web-ui/src/components/positions_panel.rs
# Every button is r#type: "button" -- these two counts must be equal.
grep -c 'button {' services/web-ui/src/components/positions_panel.rs
grep -c 'r#type: "button"' services/web-ui/src/components/positions_panel.rs
# No floats.
grep -n "f64\|f32\|as f" services/web-ui/src/components/positions_panel.rs
```

Expected: the first prints nothing (or only prose); the two counts are equal;
the last prints nothing.

- [ ] **Step 8: Gate and commit**

```bash
cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings

git add services/web-ui/src/components/positions_panel.rs
git commit -m "feat(web-ui): per-row close and cancel-orders with inline confirm

Inline rather than an overlay: an overlay detaches the confirmation from the
row, and a re-sort underneath would leave the operator confirming against a
position they are no longer looking at. The confirm renders only on the row
matching the single panel-owned arm, quotes the ledger quantity snapshotted at
arm time, names which side a close means, and refuses when the live figure has
moved since arming. No action button renders at all when trading is disarmed."
```

---

## Task 6: web-ui — wire the panel into `/trading`

**Files:**
- Modify: `services/web-ui/src/screens/trading.rs`

**The four checks a reviewer must verify at the source** (carried from Branch 3's Task 8, which found a third door to two live orders):

1. `action::begin(...)` is the **literal first statement** of the confirm
   handler, before any `.await` or `spawn`.
2. The request sent is the `Armed` that `begin` **returned** — never re-read
   from the row or the signal.
3. `settle` is called with the key actually sent (`sent.client_order_id`), not a
   re-read or re-minted one.
4. No other path in `trading.rs` can reach `arm`/`disarm` while `InFlight` —
   every call site matches the `#[must_use]` outcome exhaustively.

- [ ] **Step 1: Own the action phase and wire the handlers**

In the `Trading` component, alongside the existing resources:

```rust
    // The single panel-owned action phase. One armed row at a time; see
    // crate::trading::action.
    let mut action_phase = use_signal(ActionPhase::default);

    // Trading disarmed on this deployment => no action buttons at all.
    let can_act = use_memo(move || {
        capabilities_res()
            .and_then(|r| r.ok())
            .map(|c| c.submit_enabled)
            .unwrap_or(false)
    });
```

**Check the real name and shape of the capabilities resource and its
`submit_enabled` field** before writing this — read the existing
`capabilities`-related code in `screens/trading.rs`. Do not invent a field.

The confirm handler — `begin` first, always:

```rust
    let on_confirm = move |_: ()| {
        // The live ledger figure for the armed row, read BEFORE begin so the
        // staleness check compares against what is on screen right now.
        let live_qty = action_phase
            .read()
            .active()
            .map(|a| a.instrument_id.clone())
            .and_then(|id| {
                position_rows()
                    .iter()
                    .find(|r| r.instrument_id == id)
                    .map(|r| r.ledger_qty.clone())
            })
            .unwrap_or_default();

        // MUST be first: the synchronous atomic guard. Nothing may precede it,
        // and there is no .await before it.
        let Some(sent) = action::begin(&mut action_phase.write(), &live_qty) else {
            // Refused: not armed, already in flight, or the figure moved.
            // begin has already disarmed where appropriate.
            return;
        };

        let token = csrf.cloned();
        spawn(async move {
            let outcome = match sent.action {
                RowAction::Close => close_outcome(
                    api::close_position(
                        sent.instrument_id.clone(),
                        sent.client_order_id.clone(),
                        token,
                    )
                    .await,
                ),
                RowAction::CancelOrders => cancel_outcome(
                    api::cancel_orders_for_instrument(sent.instrument_id.clone(), token).await,
                ),
            };
            // Settled with the key ACTUALLY SENT -- not re-read, not re-minted.
            let settled =
                action::settle(&mut action_phase.write(), &sent.client_order_id, outcome);
            if settled == action::SettleOutcome::Ignored {
                tracing::error!("a settled action response did not match the call in flight");
            }
        });
    };
```

Arm and disarm, each matching the `#[must_use]` outcome exhaustively:

```rust
    let on_arm = move |(instrument_id, action, ledger_qty): (String, RowAction, String)| {
        match action::arm(&mut action_phase.write(), &instrument_id, action, &ledger_qty) {
            action::ArmOutcome::Armed => {}
            action::ArmOutcome::RefusedInFlight => {
                tracing::error!("arm refused: a broker call is already in flight");
            }
        }
    };

    let on_disarm = move |_: ()| match action::disarm(&mut action_phase.write()) {
        action::DisarmOutcome::Disarmed => {}
        action::DisarmOutcome::RefusedInFlight => {
            tracing::error!("disarm refused: a broker call is already in flight");
        }
    };
```

`tracing::error!` rather than `debug_assert!(false, ..)`: Branch 3's Task 8
found that a `debug_assert` in an event handler **panics the UI mid-order** in a
debug wasm build, which is exactly what `dx serve` produces.

- [ ] **Step 2: Write the two outcome mappers**

Add above the component:

```rust
/// Map a close's [`SubmitOutcome`] onto the panel's [`ActionOutcome`].
///
/// A `Duplicate` is a **success**: core-api's dedup fired and no second order
/// was placed. That is precisely the protection the caller-minted key exists to
/// provide (finding B4-C1) — rendering it as a failure would teach the operator
/// to retry past it.
///
/// `Unreachable` and `Failed` are retryable **with the same key**, so the
/// detail says so. `Refused` on a close is usually the ordinary "nothing
/// closeable" 409.
fn close_outcome(r: Result<SubmitOutcome, ServerFnError>) -> ActionOutcome {
    let Ok(outcome) = r else {
        // An Err means the request itself was refused (the origin guard), which
        // is not retryable.
        return ActionOutcome::Failed {
            code: "refused".into(),
            detail: "The request was refused before it was sent.".into(),
        };
    };
    match outcome {
        SubmitOutcome::Placed { .. } => ActionOutcome::Done,
        SubmitOutcome::Duplicate { prior_status, .. } => ActionOutcome::Attention {
            code: "duplicate".into(),
            detail: format!(
                "Already submitted — no second order was placed. Prior status: {prior_status}."
            ),
        },
        SubmitOutcome::Rejected { violations, .. } => ActionOutcome::Failed {
            code: "rejected".into(),
            detail: violations
                .iter()
                .map(|v| format!("{}: {}", v.code, v.message))
                .collect::<Vec<_>>()
                .join("; "),
        },
        SubmitOutcome::BadClientOrderId { message } => ActionOutcome::Failed {
            code: "bad_client_order_id".into(),
            detail: format!("This client's key minting is broken — escalate. {message}"),
        },
        SubmitOutcome::SessionExpired => ActionOutcome::Failed {
            code: "session_expired".into(),
            detail: "Your session expired. Sign in again.".into(),
        },
        SubmitOutcome::Forbidden => ActionOutcome::Failed {
            code: "forbidden".into(),
            detail: "Refused. Reload the page to pick up a fresh CSRF token.".into(),
        },
        SubmitOutcome::Unavailable => ActionOutcome::Failed {
            code: "unavailable".into(),
            detail: "Trading is disarmed on this deployment.".into(),
        },
        SubmitOutcome::Refused { code } => ActionOutcome::Attention {
            code,
            detail: "The server declined to close — commonly nothing closeable, or the broker \
                     already holds the shares against an earlier close."
                .into(),
        },
        SubmitOutcome::Failed { code } => ActionOutcome::Failed {
            code,
            detail: "The close may or may not have reached the broker. Arm it again — the same \
                     key is reused, so a duplicate cannot place a second order."
                .into(),
        },
        SubmitOutcome::Unreachable => ActionOutcome::Failed {
            code: "unreachable".into(),
            detail: "Could not reach the server. The close may or may not have landed. Arm it \
                     again — the same key is reused."
                .into(),
        },
    }
}

/// Map a cancel's [`CancelOutcome`] onto the panel's [`ActionOutcome`].
fn cancel_outcome(r: Result<CancelOutcome, ServerFnError>) -> ActionOutcome {
    let Ok(outcome) = r else {
        return ActionOutcome::Failed {
            code: "refused".into(),
            detail: "The request was refused before it was sent.".into(),
        };
    };
    match outcome {
        CancelOutcome::Cancelled { canceled, .. } => ActionOutcome::Attention {
            code: "cancelled".into(),
            detail: format!("{canceled} order(s) cancelled."),
        },
        CancelOutcome::NothingToCancel => ActionOutcome::Attention {
            code: "nothing_to_cancel".into(),
            detail: "No resting orders on this instrument.".into(),
        },
        CancelOutcome::PartiallyFailed { canceled, failed } => ActionOutcome::Failed {
            code: "partial_cancel".into(),
            detail: format!(
                "{canceled} cancelled, {failed} REFUSED — those orders are still resting."
            ),
        },
        CancelOutcome::SessionExpired => ActionOutcome::Failed {
            code: "session_expired".into(),
            detail: "Your session expired. Sign in again.".into(),
        },
        CancelOutcome::Forbidden => ActionOutcome::Failed {
            code: "forbidden".into(),
            detail: "Refused. Reload the page to pick up a fresh CSRF token.".into(),
        },
        CancelOutcome::Unavailable => ActionOutcome::Failed {
            code: "unavailable".into(),
            detail: "Unknown instrument, or trading is disarmed on this deployment.".into(),
        },
        CancelOutcome::Failed { code } => ActionOutcome::Failed {
            code,
            detail: "The cancel failed. Orders may still be resting.".into(),
        },
        CancelOutcome::Unreachable => ActionOutcome::Failed {
            code: "unreachable".into(),
            detail: "Could not reach the server. Orders may still be resting.".into(),
        },
    }
}
```

**Read `services/web-ui/src/order/state.rs:263-320` before writing the first
match** and reconcile it against the real variant list — Branch 3 added a
locally-synthesized reload variant that is not returned by
`classify_place_response`. The match must be **exhaustive with no `_` arm**, so
a future variant is a compile error rather than a silent "Failed". Adjust the
arms to the real shape; do not add a catch-all.

- [ ] **Step 3: Mount the panel with its new props**

```rust
                PositionsPanel {
                    rows: ReadSignal::from(position_rows),
                    broker_unavailable: ReadSignal::from(broker_unavailable),
                    loading: ReadSignal::from(positions_loading),
                    phase: ReadSignal::from(action_phase),
                    can_act: ReadSignal::from(can_act),
                    on_arm,
                    on_disarm,
                    on_confirm,
                }
```

- [ ] **Step 4: Verify the four review checks at the source**

```bash
grep -n "action::begin" -B 6 -A 2 services/web-ui/src/screens/trading.rs
grep -n "action::settle" -B 6 -A 4 services/web-ui/src/screens/trading.rs
```

Confirm by eye: no `.await` and no `spawn` precedes `action::begin`; the spawned
block sends `sent.*` and never re-reads a row or the signal; `settle` receives
`&sent.client_order_id`.

- [ ] **Step 5: Verify no `use_server_future` was introduced**

The single most important regression check for this app — see the project memory
"Authed routes didn't hydrate". Any `use_server_future` under `RequireAuth`
reintroduces a hydration crash that leaves every protected route permanently
non-interactive.

```bash
grep -rn "use_server_future" services/web-ui/src/
```

Expected: **no matches.**

- [ ] **Step 6: Regenerate Tailwind**

This task introduces classes the committed sheet may predate (`bg-amber-50`,
`text-red-700`, `bg-red-600`, `bg-slate-600`). Branch 3 shipped an unstyled
order ticket for exactly this reason before it was caught.

Use whatever command the repo already defines — check
`services/web-ui/package.json` and the `Justfile` first rather than inventing
one.

- [ ] **Step 7: Full gate**

```bash
cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

Expected: all exit 0.

- [ ] **Step 8: Commit**

```bash
git add services/web-ui/src/screens/trading.rs services/web-ui/assets/tailwind.css
git commit -m "feat(web-ui): mount per-row close and cancel-orders on /trading

action::begin is the literal first statement of the confirm handler, before any
await or spawn, so a second same-frame confirm is refused. The request sent is
the snapshot begin returned -- never re-read from the row. settle is called
with the key actually sent. A Duplicate renders as a success: the dedup fired
and no second order was placed, which is the whole point of the caller-minted
key."
```

---

## Task 7: documentation and the live verification gate

**Files:**
- Modify: `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md`
- Modify: `services/web-ui/README.md` if it enumerates what the app can do
- Modify: `PLAN.md` (check the Branch 4 box)
- Create: `.superpowers/sdd/b4-live-verification.md`

- [ ] **Step 1: Record finding B4-C1 in the spec**

Add to the spec's findings list, after I9:

```markdown
**B4-C1 — the Close button could double-close a SHORT into a LONG. FIXED** in
Branch 4. `close_position` took no body and passed `supplied_id: None`, so the
close order's `client_order_id` was always server-minted and the
`ON CONFLICT (client_order_id) DO NOTHING` dedup could never fire. On a long
this was incidentally harmless — the broker's `held_for_orders` drives
`qty_available` to zero, so a second close 409s. On a **short** it was not:
`close::closeable_side_qty` deliberately leaves the cover unclamped by
`qty_available` and sizes from the ledger, which does not move until the cover
*fills*, so two covers inside that window each buy the full short and the
position ends up long by the same size with no protective legs. The risk engine
does not catch it — its only net-position rule blocks a *sell* below zero
(`risk/validate.rs:245-246`), not a *buy* above zero. `POST
/positions/{id}/close` now accepts an optional `client_order_id`, and the UI
mints it at arm time so every retry reuses it.
```

Then replace the Branch 4 section with a completed description.

- [ ] **Step 2: Run the live paper verification**

**This branch is not done until this runs.** Every prior branch that skipped a
live check shipped a real bug five rounds of review had missed — the I9 sweep
returned `200 unprotected: []` over a naked long because every reviewer reasoned
inside the ledger's frame, and only a broker has a truth that disagrees.

Setup (from project memory "Local core-api + auth recipe"; **do not use
k3d/Tilt/Docker Compose** — they have stalled agents repeatedly):

```bash
# 1. Postgres
docker run -d --name capy-b4-pg -e POSTGRES_PASSWORD=postgres -p 5433:5432 postgres:16

# 2. core-api with the .env paper credentials, submission armed.
#    NEVER cat .env; NEVER echo a credential.
SUBMIT_ENABLED=true AUTH_ENABLED=false RECONCILE_ENABLED=true cargo run -p core-api

# 3. web-ui
cd services/web-ui && dx serve
```

Rungs, in order. **Crypto is the right instrument** — it fills in the same
session, where an equity may sit unfilled outside RTH.

1. **A long close.** Open a small crypto long via the order ticket. Confirm the
   panel's ledger qty matches. Arm Close, confirm, and verify: one order placed,
   the position flattens, the outcome row reads `Done`.
2. **The idempotency proof — the reason Task 1 exists.** Open another small
   long. Arm Close and confirm, then **immediately** arm and confirm again.
   Verify at the broker (`GET /v2/orders`, curled with the `.env` paper
   credentials) that **only one order** exists for that key — the second must
   return `Duplicate` and place nothing.
3. **Cancel-open-orders with something to cancel.** Place a resting limit order
   far from the market, then arm Cancel orders on that row. Expect
   `canceled: 1, failed: 0`.
4. **Cancel with nothing to cancel.** Repeat on a row with no resting orders.
   Expect `NothingToCancel`, rendered as informational rather than an error.
5. **The staleness refusal.** Arm a Close, then let a fill move the ledger figure
   before confirming. Expect the confirm button disabled and the stale note
   shown.

Record every result — **including anything that surprises you** — in
`.superpowers/sdd/b4-live-verification.md`, with the broker-side evidence. Do
not paste any credential into that file.

- [ ] **Step 3: Leave the account flat**

Close every position opened during verification and cancel every resting order.
Crypto closes need the **slashed** symbol (`BTC/USD`) and **GTC** (DAY is
rejected); position lookups use the slashless form (`BTCUSD`). Verify `0`
positions and `0` open orders before finishing.

- [ ] **Step 4: Commit the docs**

```bash
git add docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md PLAN.md .superpowers/sdd/b4-live-verification.md services/web-ui/README.md
git commit -m "docs: record finding B4-C1 and the Branch 4 live verification"
```

---

## Definition of done

- [ ] `POST /positions/{id}/close` accepts an optional `client_order_id`; both pre-existing callers pinned by test.
- [ ] Only one row can be armed; a re-sort cannot reattach the arm.
- [ ] The close idempotency key is minted at arm time and reused on retry — **proven live**, not only by unit test.
- [ ] A confirm is refused when the ledger figure moved since arming.
- [ ] A 200 cancel response with `failed > 0` renders as an error.
- [ ] No `use_server_future` anywhere under `services/web-ui/src/`.
- [ ] No `<form>`, no `r#type: "submit"`, no `dangerous_inner_html`, no `f64` in the panel.
- [ ] No server error message reaches a screen or a log.
- [ ] `cargo test --workspace`, `fmt --all --check` (run bare), `clippy --workspace --all-targets -- -D warnings`, and the WASM build all exit 0.
- [ ] The live verification ran and its results — including surprises — are recorded.
- [ ] The account is flat.

## Explicitly out of scope

- **Branch 5's admin panic screen.** Separate slice, now unblocked.
- **A close-size preview.** The panel shows `ledger_qty`, but the server acts on
  `min(ledger_qty, broker qty_available)` for a long. Showing the true
  post-clamp size needs a `qty_available` the UI does not currently fetch —
  `GET /positions` returns `qty`, not `qty_available`. Worth its own ticket;
  Task 5's confirm copy is deliberately honest that the server decides.
- **`api::bars` has no auth check.** Pre-existing, flagged for its own ticket.
- **A `forward_get_json::<T>` helper.** Five `#[server]` GET proxies duplicate
  the same ~15-line block; worth DRYing, but not while adding mutating routes.
