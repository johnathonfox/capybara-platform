# SP3 Branch 1 — Security Prerequisites Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Land the safety groundwork the order-path UI depends on — fix a live credential-leak bug in the shipped login screen, make `POST /orders` idempotent from a caller-minted key, and let a client tell "trading disarmed on purpose" from "deployment broken" while always showing whether it is pointed at paper or live.

**Architecture:** Five independent changes, no new screens and no mutating UI. Two additive core-api changes (an optional `client_order_id` field on `OrderRequest`; a new always-mounted `GET /capabilities`), one web-ui bug fix, one web-ui read-only badge/banner consuming `/capabilities`, and one documentation task recording the single-operator invariant and the CSRF decision. Nothing here can place, modify, or cancel an order.

**Tech Stack:** Rust (axum, sqlx, serde, uuid, rust_decimal), Dioxus 0.7.9 fullstack (SSR + WASM), Tailwind v4.

**Spec:** `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md` — Branch 1 section, plus findings C2, I5, L1.

## Global Constraints

- **Additive only.** No proto change, no topic change, no SQL migration, no change to any published schema or golden fixture. `OrderRequest` gains one `#[serde(default)]` field; `GET /capabilities` is a new route. React `web/` is untouched.
- **Money is never a float.** No `f64` anywhere in this branch. Nothing in Branch 1 touches a price or size.
- **One order path.** This branch adds an idempotency key and a read-only capability probe. It adds no new route to the broker and no new way to reach the broker.
- **`client_order_id` and `strategy_id` are metadata.** Neither may influence risk evaluation, sizing, or the order body sent to the broker.
- **No secrets in code, logs, or manifests.** Never log a cookie, a CSRF token, a password, a TOTP code, or `CORE_API_URL`. Error text crossing to the browser is a safe static string; detail is logged server-side only.
- **Fail safe on mode.** An unrecognized broker base URL resolves to `live`, never to `paper`. Showing the cautious badge on an unknown deployment is correct; falsely reassuring the operator is not.
- **WASM stays green every task:** `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`.
- **Lint gate every task:** `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`. Check the bare exit code — never pipe to `tail`/`echo`, which masks it.
- Conventional commits. Stage explicit paths only — **never** `git add -A` or `git add .` (tracked `.env.example` holds real secrets).

---

### Task 1: Fix the login form's missing `prevent_default` (finding L1)

The shipped login screen never cancels the browser's native form submission. A `<form>` with no `action` submits as a GET to the current URL, so the password and TOTP code land in the address bar, browser history, and every access log in front of web-ui. The file's own module doc currently claims the opposite.

Two Dioxus 0.7.9 facts make the fix non-obvious, and both belong in the code comment:
- The rsx `prevent_default` *attribute* is a deprecated no-op (`dioxus-html-0.7.9/src/attribute_groups.rs:219-221`). Only the method on the event works.
- An async event handler is polled once synchronously via `now_or_never` (`dioxus-core-0.7.9/src/events.rs:336-348`). Only work done in that first synchronous slice can still cancel the default action, so the call must precede the first `.await`.

**Files:**
- Modify: `services/web-ui/src/screens/login.rs:1-30`

**Interfaces:**
- Consumes: nothing from earlier tasks.
- Produces: nothing later tasks depend on.

- [ ] **Step 1: Add the call as the first statement of the handler**

In `services/web-ui/src/screens/login.rs`, replace:

```rust
    let on_submit = move |evt: FormEvent| async move {
        error.set(None);
        submitting.set(true);
```

with:

```rust
    let on_submit = move |evt: FormEvent| async move {
        // MUST be the first statement, and MUST precede the first `.await`.
        // Dioxus 0.7.9 polls an async event handler once synchronously
        // (`now_or_never`, dioxus-core-0.7.9/src/events.rs:336-348); only the
        // work done in that first synchronous slice can still cancel the
        // browser's default action. Without this the form natively submits as
        // a GET to the current URL — putting the password and TOTP code in the
        // address bar, browser history, and any access log in front of web-ui.
        // The rsx `prevent_default` *attribute* is a deprecated no-op in 0.7.9
        // (dioxus-html-0.7.9/src/attribute_groups.rs:219-221), so this method
        // call on the event is the only thing that works.
        evt.prevent_default();
        error.set(None);
        submitting.set(true);
```

- [ ] **Step 2: Correct the module doc, which currently overstates the guarantee**

Replace the module doc at `services/web-ui/src/screens/login.rs:1-5`:

```rust
//! The login screen: collects username/password/optional TOTP and forwards
//! them to core-api via the `login` server-function proxy. The password
//! (and TOTP code) are read straight out of the submitted form at submit
//! time and moved into the network call — neither is ever placed in a
//! `use_signal` that outlives the submit handler.
```

with:

```rust
//! The login screen: collects username/password/optional TOTP and forwards
//! them to core-api via the `login` server-function proxy. The password
//! (and TOTP code) are read straight out of the submitted form at submit
//! time and moved into the network call — neither is ever placed in a
//! `use_signal` that outlives the submit handler.
//!
//! The submit handler calls `evt.prevent_default()` as its first statement.
//! That is load-bearing, not decorative: without it the browser's native
//! form submission puts the password and TOTP code in the URL. See the
//! comment on the handler before moving or reordering that line.
```

- [ ] **Step 3: Build both targets**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

Run: `cargo build -p web-ui --no-default-features --features server`
Expected: exit 0.

- [ ] **Step 4: Verify in a real browser**

This behavior cannot be unit-tested — it is a browser default action, not a pure function. Verify it directly and record the result in the task report.

Start core-api and web-ui locally per `services/web-ui/README.md`, load `/login`, type any username/password (real credentials are not needed — a rejected login exercises the same submit path), and submit.

Expected: the address bar still reads `/login` with **no query string**. A URL that becomes `/login?username=...&password=...` means the fix did not take effect.

Report explicitly whether this check ran and what the URL was. If the local stack cannot be started, say so plainly rather than claiming the check passed.

- [ ] **Step 5: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/web-ui/src/screens/login.rs
git commit -m "fix(web-ui): prevent native form submit leaking password into the URL

The login form never called evt.prevent_default(), so the browser
submitted it natively as a GET to the current URL, placing the password
and TOTP code in the address bar, history, and access logs. The rsx
prevent_default attribute is a deprecated no-op in Dioxus 0.7.9; only the
method on the event works, and it must run before the first .await."
```

---

### Task 2: Accept a caller-supplied `client_order_id` (finding C2)

`submit/http.rs:296` reads `supplied_id.unwrap_or_else(order::new_client_order_id)`, but `supplied_id` is `None` at every call site. The `ON CONFLICT (client_order_id) DO NOTHING` dedup in `submit/db.rs:41-43` therefore can never fire for a manual order: a lost 202, a page reload, or a second browser tab each place a second real order.

This task lets the caller mint the key. The value becomes the order's broker client id and the primary key of `order_submissions`, so it is validated to exactly the shape this service mints itself — rejected, never normalized, because the caller must be able to replay the identical string and hit the duplicate branch.

Note the existing duplicate response is **200** with `{"duplicate": true}`, not 202. Every consumer must treat 200-with-duplicate as success.

**Files:**
- Create: `services/core-api/src/submit/client_id.rs`
- Modify: `services/core-api/src/submit/mod.rs` (add `pub mod client_id;`)
- Modify: `services/core-api/src/risk/request.rs:27-70` (add the field)
- Modify: `services/core-api/src/submit/http.rs:233-238` (the `place` handler)
- Test: `services/core-api/src/submit/client_id.rs` (unit tests, same file)
- Test: `services/core-api/src/risk/request.rs` (serde default test, existing `mod tests`)
- Test: `services/core-api/src/risk/validate.rs` (risk-neutrality test, existing `mod tests`)
- Run (do not modify): `services/core-api/tests/submit_db_it.rs:32` — the replay dedup it already covers

**Interfaces:**
- Consumes: `submit::order::new_client_order_id() -> String` (mints `capy-<uuid v4>`), `submit::db::write_ahead(&PgPool, &str, &OrderRequest, Option<&str>) -> Result<WriteAhead, sqlx::Error>`, `submit::http::submit_order(&SubmitState, OrderRequest, Option<String>) -> Response`.
- Produces: `submit::client_id::validate(&str) -> Result<&str, &'static str>` — used by Branch 3's ticket path and by nothing else in Branch 1. `OrderRequest.client_order_id: Option<String>`.

- [ ] **Step 1: Write the failing validator tests**

Create `services/core-api/src/submit/client_id.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_server_minted_id() {
        let id = crate::submit::order::new_client_order_id();
        assert_eq!(validate(&id), Ok(id.as_str()));
    }

    #[test]
    fn returns_the_input_verbatim_never_a_rewrite() {
        let id = "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427";
        assert_eq!(validate(id), Ok(id));
    }

    #[test]
    fn rejects_a_missing_or_wrong_prefix() {
        assert!(validate("1b4e28ba-2fa1-11d2-883f-0016d3cca427").is_err());
        assert!(validate("bot-1b4e28ba-2fa1-11d2-883f-0016d3cca427").is_err());
        assert!(validate("CAPY-1b4e28ba-2fa1-11d2-883f-0016d3cca427").is_err());
    }

    #[test]
    fn rejects_uuid_forms_that_would_not_round_trip() {
        // These all parse as UUIDs but re-render differently, so a replay of
        // the caller's exact string would miss the duplicate branch.
        assert!(validate("capy-1B4E28BA-2FA1-11D2-883F-0016D3CCA427").is_err());
        assert!(validate("capy-{1b4e28ba-2fa1-11d2-883f-0016d3cca427}").is_err());
        assert!(validate("capy-urn:uuid:1b4e28ba-2fa1-11d2-883f-0016d3cca427").is_err());
        assert!(validate("capy-1b4e28ba2fa111d2883f0016d3cca427").is_err());
    }

    #[test]
    fn rejects_the_nil_uuid() {
        assert!(validate("capy-00000000-0000-0000-0000-000000000000").is_err());
    }

    #[test]
    fn rejects_empty_and_junk() {
        assert!(validate("").is_err());
        assert!(validate("capy-").is_err());
        assert!(validate("capy-not-a-uuid").is_err());
        assert!(validate("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427\n").is_err());
        assert!(validate("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427 ").is_err());
        assert!(validate(&format!("capy-{}", "a".repeat(4096))).is_err());
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p core-api client_id`
Expected: FAIL — `cannot find function 'validate' in this scope` (the module is not yet declared, and the function does not exist).

- [ ] **Step 3: Write the validator**

Prepend to `services/core-api/src/submit/client_id.rs`:

```rust
//! Validation for a caller-supplied `client_order_id`.
//!
//! `POST /orders` accepts an optional caller-minted `client_order_id` so a
//! client can make submission idempotent: a lost 202, a page reload, or a
//! second browser tab replaying the same request hits `db::write_ahead`'s
//! `ON CONFLICT (client_order_id) DO NOTHING` and gets back
//! `200 {"duplicate": true}` instead of placing a second live order.
//!
//! The value becomes the order's client id at the broker and the primary key
//! of `order_submissions`, so it is validated to exactly the shape this
//! service mints for itself (`submit::order::new_client_order_id`): the
//! literal prefix `capy-` followed by a lowercase hyphenated UUID. Anything
//! else is rejected rather than normalized — a caller that cannot produce the
//! shape should omit the field and let the server mint one.

/// The prefix every capybara client order id carries.
const PREFIX: &str = "capy-";

/// Validate a caller-supplied `client_order_id`.
///
/// On success returns the input **verbatim**, never a normalized rewrite:
/// the caller has to be able to replay the exact same string and land on the
/// duplicate branch. Uppercase, braced, URN, and unhyphenated UUIDs all parse
/// but re-render differently, so they are rejected instead of silently
/// rewritten into an id the caller would never send again.
///
/// The error is a fixed static string — it is echoed to the client, so it
/// must never interpolate the input or any server-side detail.
pub fn validate(raw: &str) -> Result<&str, &'static str> {
    let Some(uuid_part) = raw.strip_prefix(PREFIX) else {
        return Err("client_order_id must start with `capy-`");
    };
    let parsed = uuid::Uuid::parse_str(uuid_part)
        .map_err(|_| "client_order_id must be `capy-` followed by a UUID")?;
    if parsed.is_nil() {
        return Err("client_order_id must not use the nil UUID");
    }
    if parsed.hyphenated().to_string() != uuid_part {
        return Err("client_order_id UUID must be lowercase hyphenated form");
    }
    Ok(raw)
}
```

Add to `services/core-api/src/submit/mod.rs`, in the existing `pub mod` list, alphabetically:

```rust
pub mod client_id;
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p core-api client_id`
Expected: PASS, 6 tests.

- [ ] **Step 5: Add the field to `OrderRequest`**

In `services/core-api/src/risk/request.rs`, insert immediately after the `strategy_id` field (which ends at line 52) and before the `is_bracket_child` doc comment:

```rust
    /// Caller-supplied idempotency key (optional). When present and
    /// well-formed it becomes this order's `client_order_id`, so a replayed
    /// submission is a no-op that returns `200 {"duplicate": true}` instead
    /// of placing a second live order. Validated in
    /// `submit::client_id::validate` — a malformed value is rejected, never
    /// normalized. Wire-settable metadata: like `strategy_id` it MUST NOT
    /// influence risk evaluation, sizing, or the order body sent to the
    /// broker.
    #[serde(default)]
    pub client_order_id: Option<String>,
```

- [ ] **Step 6: Write the serde and risk-neutrality tests**

Add to the existing `mod tests` in `services/core-api/src/risk/request.rs`:

```rust
    #[test]
    fn client_order_id_defaults_to_none_when_absent() {
        let body = r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market"}"#;
        let req: OrderRequest = serde_json::from_str(body).expect("deserializes");
        assert_eq!(req.client_order_id, None);
    }

    #[test]
    fn client_order_id_deserializes_when_present() {
        let body = r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market",
                       "client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427"}"#;
        let req: OrderRequest = serde_json::from_str(body).expect("deserializes");
        assert_eq!(
            req.client_order_id.as_deref(),
            Some("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427")
        );
    }
```

Add to the existing `mod tests` in `services/core-api/src/risk/validate.rs` — the risk engine must be blind to this field, exactly as it is to `strategy_id`:

```rust
    #[test]
    fn client_order_id_does_not_affect_the_risk_decision() {
        // Reuse whichever accepted-request builder this module's existing
        // tests use; the point is that the ONLY difference between the two
        // requests is the metadata field.
        let mut without = accepted_request();
        without.client_order_id = None;
        let mut with = accepted_request();
        with.client_order_id = Some("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into());

        let ctx = accepted_context();
        let limits = accepted_limits();
        let now_ns = accepted_now_ns();

        assert_eq!(
            evaluate(&without, &ctx, &limits, now_ns),
            evaluate(&with, &ctx, &limits, now_ns),
        );
    }
```

If the existing tests in `validate.rs` do not expose helpers named `accepted_request` / `accepted_context` / `accepted_limits` / `accepted_now_ns`, build the two requests and the context inline using the same construction the neighbouring accepted-case test already uses, and match `evaluate`'s real argument order and arity from its signature at the top of the file. Do not invent a different signature.

- [ ] **Step 7: Run the tests to verify they pass**

Run: `cargo test -p core-api client_order_id`
Expected: PASS, 3 tests.

- [ ] **Step 8: Thread the value through the `place` handler**

In `services/core-api/src/submit/http.rs`, replace the `place` handler (lines 233-238):

```rust
async fn place(
    State(st): State<SubmitState>,
    Json(req): Json<OrderRequest>,
) -> axum::response::Response {
    submit_order(&st, req, None).await
}
```

with:

```rust
/// `POST /orders`. An optional caller-supplied `client_order_id` makes the
/// submission idempotent (`submit::client_id`); a malformed one is rejected
/// up front rather than silently replaced by a server-minted id, because a
/// caller that believes it holds the key would otherwise never be able to
/// replay safely. `close_position` and the admin flatten path deliberately
/// keep passing `None` — they have no caller to mint a key for them.
async fn place(
    State(st): State<SubmitState>,
    Json(req): Json<OrderRequest>,
) -> axum::response::Response {
    let supplied_id = match req.client_order_id.as_deref() {
        None => None,
        Some(raw) => match client_id::validate(raw) {
            Ok(id) => Some(id.to_string()),
            Err(message) => {
                return (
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
        },
    };
    submit_order(&st, req, supplied_id).await
}
```

Add `client_id` to the existing `use crate::submit::{...}` import list at `services/core-api/src/submit/http.rs:31`, keeping it alphabetical:

```rust
use crate::submit::{alpaca::TradingClient, client_id, close, context, db, order, reject};
```

The 422 body keeps the same shape every other rejection uses — `client_order_id`, `status`, `violations[]` — with `client_order_id: null` because there is no valid id to echo. `bad_client_order_id` joins the stable violation-code slugs; it is a request-shape rejection, so unlike a risk violation it is the only entry in the array.

- [ ] **Step 9: Confirm the existing replay test still passes — do not write a new one**

`services/core-api/tests/submit_db_it.rs:32` already covers the DB-layer replay:
`write_ahead_dedups_a_duplicate_client_order_id` writes the same
`client_order_id` twice and asserts `Inserted` then `Duplicate`. That is exactly
the guarantee this task depends on, so **add no duplicate test there.**

Run it against a throwaway Postgres, per that file's own header:

```bash
SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
  cargo test -p core-api --test submit_db_it -- --ignored
```

Expected: PASS. If no database is available, say so in the report — do not
report an un-run `#[ignore]` test as passing.

What this task adds that is *not* covered by that test is the validator (unit
tests, Step 4) and the `place` handler wiring (Step 8). The wiring has no
cheap automated test: `place` needs a full `SubmitState` including a live
broker client. It is exercised for real in Branch 3, the first time the UI
supplies an id. State that limitation in the report rather than implying the
handler path is test-covered.

- [ ] **Step 10: Run the full suite**

Run: `cargo test -p core-api`
Expected: PASS. The DB-gated integration tests are `#[ignore]` and will not run here; that is expected.

- [ ] **Step 11: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/core-api/src/submit/client_id.rs \
        services/core-api/src/submit/mod.rs \
        services/core-api/src/submit/http.rs \
        services/core-api/src/risk/request.rs \
        services/core-api/src/risk/validate.rs
git commit -m "feat(core-api): accept a caller-supplied client_order_id

supplied_id was None at every call site, so the ON CONFLICT dedup could
never fire for a manual order and a lost response, page reload, or second
tab each placed a second live order. POST /orders now accepts an optional
client_order_id validated to the capy-<uuid> shape the service mints
itself, rejected rather than normalized so a replay of the caller's exact
string still hits the duplicate branch. Additive: no migration, and the
field is metadata that never reaches risk or the broker body."
```

---

### Task 3: `GET /capabilities`

`SUBMIT_ENABLED` defaults to false (`submit/config.rs:33`), and when it is off `main.rs:76-107` mounts an empty router — so `GET /orders`, `GET /positions`, `GET /account/equity` and every `/admin/*` route 404. A client cannot distinguish that from a broken deployment. Nothing in the API reveals paper versus live either, though CLAUDE.md #7 makes paper the default and live a values-file promotion.

This route is mounted **unconditionally** — including when the submission arm is off, which is exactly the case it exists to explain.

`submit_enabled` must reflect the real routing outcome, not the env var: `SUBMIT_ENABLED=true` with missing broker dependencies still yields an empty router, and reporting `true` there would be the same lie in a new place.

**Files:**
- Create: `services/core-api/src/capabilities.rs`
- Modify: `services/core-api/src/lib.rs` (add `pub mod capabilities;`)
- Modify: `services/core-api/src/main.rs:76-146`
- Test: `services/core-api/src/capabilities.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `common::config::env_or(&str, &str) -> String`, `crate::auth::session::AuthedUser { username: String, role: String, csrf_token: String }`.
- Produces: `capabilities::mode_for(&str) -> &'static str`, `capabilities::MODE_PAPER`, `capabilities::MODE_LIVE`, `capabilities::CapabilitiesState { submit_enabled: bool, mode: &'static str }`, `capabilities::router(CapabilitiesState) -> Router`. Task 4 consumes the JSON shape `{submit_enabled: bool, admin_available: bool, mode: String}`.

- [ ] **Step 1: Write the failing mode-derivation tests**

Create `services/core-api/src/capabilities.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_paper_host_is_paper() {
        assert_eq!(mode_for("https://paper-api.alpaca.markets"), MODE_PAPER);
        assert_eq!(mode_for("https://paper-api.alpaca.markets/v2"), MODE_PAPER);
        assert_eq!(mode_for("https://paper-api.alpaca.markets:443/v2"), MODE_PAPER);
        assert_eq!(mode_for("https://PAPER-API.ALPACA.MARKETS"), MODE_PAPER);
        assert_eq!(mode_for("paper-api.alpaca.markets"), MODE_PAPER);
    }

    #[test]
    fn the_production_host_is_live() {
        assert_eq!(mode_for("https://api.alpaca.markets"), MODE_LIVE);
        assert_eq!(mode_for("https://api.alpaca.markets/v2"), MODE_LIVE);
    }

    #[test]
    fn anything_unrecognized_is_live_not_paper() {
        // Fail safe: an unknown deployment shows the cautious badge. Never
        // reassure the operator they are on paper when we cannot prove it.
        assert_eq!(mode_for(""), MODE_LIVE);
        assert_eq!(mode_for("not a url"), MODE_LIVE);
        assert_eq!(mode_for("https://localhost:9000"), MODE_LIVE);
    }

    #[test]
    fn a_lookalike_host_is_live() {
        assert_eq!(mode_for("https://paper-api.alpaca.markets.evil.com"), MODE_LIVE);
        assert_eq!(mode_for("https://notpaper-api.alpaca.markets"), MODE_LIVE);
    }

    #[test]
    fn the_paper_host_only_counts_as_the_authority() {
        // The host is what the client talks to. The same string appearing in
        // a path, query, or userinfo must not flip the badge to paper.
        assert_eq!(
            mode_for("https://evil.com/?u=https://paper-api.alpaca.markets"),
            MODE_LIVE
        );
        assert_eq!(
            mode_for("https://paper-api.alpaca.markets@evil.com"),
            MODE_LIVE
        );
    }

    #[test]
    fn userinfo_before_the_paper_host_still_reads_as_paper() {
        assert_eq!(mode_for("https://user@paper-api.alpaca.markets"), MODE_PAPER);
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p core-api capabilities`
Expected: FAIL — the module is not declared and `mode_for` does not exist.

- [ ] **Step 3: Write the module**

Prepend to `services/core-api/src/capabilities.rs`:

```rust
//! `GET /capabilities` — what this deployment can actually do.
//!
//! Exists because `SUBMIT_ENABLED=false` unmounts the entire submission arm
//! (`main.rs`), so `GET /orders`, `GET /positions`, `GET /account/equity` and
//! every `/admin/*` route return 404 — indistinguishable, from a client, from
//! a broken deployment. This route is mounted unconditionally so a client can
//! tell "disarmed on purpose" from "something is wrong", and can show the
//! operator which broker the service is pointed at (CLAUDE.md #7: paper is
//! the default; live is a values-file promotion, never a code branch).
//!
//! Reports no hostnames, URLs, credentials, or counts — only three facts a
//! logged-in operator is entitled to.

use axum::{extract::State, response::IntoResponse, routing::get, Extension, Json, Router};

use crate::auth::session::AuthedUser;

pub const MODE_PAPER: &str = "paper";
pub const MODE_LIVE: &str = "live";

/// Alpaca's paper-trading REST host — the only host that yields `paper`.
const PAPER_HOST: &str = "paper-api.alpaca.markets";

/// Derive the operating mode from the configured Alpaca trading base URL.
///
/// Compares only the URL's **authority** (host, minus any userinfo and port),
/// so the paper host appearing in a path, query string, or userinfo cannot
/// flip the badge.
///
/// Fail-safe by construction: only an exact match on the paper host returns
/// `paper`. Anything unrecognized — a typo, a proxy, an empty string —
/// returns `live`, so an unknown deployment shows the operator the cautious
/// badge rather than falsely reassuring them.
pub fn mode_for(trading_base: &str) -> &'static str {
    let after_scheme = trading_base.splitn(2, "://").last().unwrap_or("");
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplitn(2, '@').next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    if host.eq_ignore_ascii_case(PAPER_HOST) {
        MODE_PAPER
    } else {
        MODE_LIVE
    }
}

/// Resolved at startup from the real routing outcome, not from the env var:
/// `SUBMIT_ENABLED=true` with missing broker dependencies still mounts an
/// empty router, and reporting `true` there would be the same lie this route
/// exists to prevent.
#[derive(Clone)]
pub struct CapabilitiesState {
    pub submit_enabled: bool,
    pub mode: &'static str,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Capabilities {
    pub submit_enabled: bool,
    pub admin_available: bool,
    pub mode: &'static str,
}

pub fn router(state: CapabilitiesState) -> Router {
    Router::new()
        .route("/capabilities", get(capabilities))
        .with_state(state)
}

/// `AuthedUser` is optional because this router is merged into the protected
/// surface, which is only wrapped by `require_auth` when `AUTH_ENABLED` is
/// on. With auth off there is no user to check a role against, so
/// `admin_available` tracks the routes' existence alone — which is the truth
/// in that configuration.
async fn capabilities(
    State(st): State<CapabilitiesState>,
    user: Option<Extension<AuthedUser>>,
) -> impl IntoResponse {
    let is_admin = user.map(|Extension(u)| u.role == "admin").unwrap_or(true);
    Json(Capabilities {
        submit_enabled: st.submit_enabled,
        admin_available: st.submit_enabled && is_admin,
        mode: st.mode,
    })
}
```

Add to `services/core-api/src/lib.rs`, alphabetically among the existing `pub mod` declarations:

```rust
pub mod capabilities;
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p core-api capabilities`
Expected: PASS, 6 tests.

- [ ] **Step 5: Wire it into `main.rs`**

In `services/core-api/src/main.rs`, immediately before the `let submit_router = ...` binding (around line 76), declare the flag:

```rust
    // Tracks the real routing outcome so `GET /capabilities` cannot claim the
    // submission arm is armed when the router that carries it is empty.
    let mut submit_enabled = false;
```

Inside that same expression, in the `Some(cfg) => {` arm — the one that logs `"submission arm ENABLED"` — add as its first statement:

```rust
                    submit_enabled = true;
```

Then, immediately before the `let protected_extra = ...` binding (around line 145):

```rust
    // Capabilities: mounted unconditionally, unlike everything else in the
    // protected surface. A client has to be able to ask "is trading disarmed
    // on purpose?" precisely when the submission arm is absent, and to see
    // paper-vs-live regardless.
    let capabilities_router =
        core_api::capabilities::router(core_api::capabilities::CapabilitiesState {
            submit_enabled,
            mode: core_api::capabilities::mode_for(&common::config::env_or(
                "ALPACA_TRADING_REST_URL",
                "https://paper-api.alpaca.markets",
            )),
        });
```

and extend the `protected_extra` composition:

```rust
    let protected_extra = submit_router
        .merge(strategy_registry_router)
        .merge(leaderboard_router)
        .merge(capabilities_router);
```

- [ ] **Step 6: Verify it compiles and the suite is green**

Run: `cargo test -p core-api`
Expected: PASS.

- [ ] **Step 7: Verify the route responds, both armed and disarmed**

Start core-api locally with `AUTH_ENABLED=false` and `SUBMIT_ENABLED=false`, then:

Run: `curl -s localhost:8080/capabilities`
Expected: `{"submit_enabled":false,"admin_available":false,"mode":"paper"}` — the route answers **while the submission arm is unmounted**, which is the whole point. `mode` is `paper` because `ALPACA_TRADING_REST_URL` defaults to the paper host.

Report the actual body. If the local stack cannot be started, say so rather than asserting the check passed.

- [ ] **Step 8: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/core-api/src/capabilities.rs \
        services/core-api/src/lib.rs \
        services/core-api/src/main.rs
git commit -m "feat(core-api): add GET /capabilities

SUBMIT_ENABLED=false unmounts the whole submission arm, so the order,
position, account, and admin routes 404 — a client cannot tell that from
a broken deployment, and nothing revealed paper vs live. This route is
mounted unconditionally and reports submit_enabled (from the real routing
outcome, not the env var), admin_available, and mode. Mode compares only
the URL authority and fails safe to live on anything unrecognized."
```

---

### Task 4: Paper/live badge and disarmed banner in the nav header

Gives `/capabilities` its consumer. Read-only: no mutation, no new screen, no new route — the badge and banner attach to the existing `NavHeader` that Dashboard and Leaderboard already render.

The mode must never fail open. An error, a 401, or an unrecognized mode string renders a cautious "MODE UNKNOWN" badge, never a reassuring "PAPER".

**Files:**
- Modify: `services/web-ui/src/api.rs` (add `CapabilitiesView` + the `capabilities` server fn)
- Create: `services/web-ui/src/components/capabilities.rs`
- Modify: `services/web-ui/src/components/mod.rs` (declare the module; render in `NavHeader`)
- Test: `services/web-ui/src/components/capabilities.rs` (unit tests, same file)

**Interfaces:**
- Consumes: core-api's `GET /capabilities` JSON `{submit_enabled: bool, admin_available: bool, mode: String}` (Task 3); `crate::server::proxy::forward_get(&str)`; `crate::api::safe_error_kind(&reqwest::Error)`.
- Produces: `api::CapabilitiesView`, `api::capabilities()`, `components::capabilities::{ModeBadge, mode_badge_label, mode_badge_class, disarmed_notice}`.

- [ ] **Step 1: Add the view type and server fn**

Add to `services/web-ui/src/api.rs`, beside the other view types:

```rust
/// core-api's `GET /capabilities` (`services/core-api/src/capabilities.rs`).
/// `mode` is `"paper"` or `"live"`, derived server-side from the configured
/// broker base URL — never from anything the browser supplies. Treat any
/// other value as unknown, not as paper.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct CapabilitiesView {
    pub submit_enabled: bool,
    pub admin_available: bool,
    pub mode: String,
}
```

and the server fn, beside `current_user`:

```rust
/// Proxy `GET /capabilities` to core-api using the forwarded session cookie.
/// Errors are deliberately *not* softened into a default here: the caller
/// must be able to tell "core-api says paper" from "we do not know", because
/// rendering an unknown deployment as paper would reassure an operator who
/// might be pointed at live.
#[server]
pub async fn capabilities() -> Result<CapabilitiesView, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/capabilities")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/capabilities",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("capabilities unavailable"));
    }

    resp.json::<CapabilitiesView>()
        .await
        .map_err(|_| ServerFnError::new("capabilities response was not understood"))
}
```

- [ ] **Step 2: Write the failing presentation tests**

Create `services/web-ui/src/components/capabilities.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_and_live_have_distinct_labels_and_styles() {
        assert_eq!(mode_badge_label(Some("paper")), "PAPER");
        assert_eq!(mode_badge_label(Some("live")), "LIVE");
        assert_ne!(mode_badge_class(Some("paper")), mode_badge_class(Some("live")));
        assert!(mode_badge_class(Some("live")).contains("red"));
    }

    #[test]
    fn an_unknown_mode_never_renders_as_paper() {
        // Failing open here would tell an operator they are on paper when we
        // cannot prove it. Unknown must look like a warning, not like paper.
        for unknown in [None, Some(""), Some("sandbox"), Some("PAPER"), Some("papered")] {
            assert_eq!(mode_badge_label(unknown), "MODE UNKNOWN", "{unknown:?}");
            assert_ne!(
                mode_badge_class(unknown),
                mode_badge_class(Some("paper")),
                "{unknown:?}"
            );
        }
    }

    #[test]
    fn the_disarmed_notice_appears_only_when_trading_is_off() {
        assert!(disarmed_notice(Some(false)).is_some());
        assert_eq!(disarmed_notice(Some(true)), None);
        // Unknown state: say nothing rather than claim trading is disarmed.
        assert_eq!(disarmed_notice(None), None);
    }
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server capabilities`
Expected: FAIL — the module is not declared and the functions do not exist.

- [ ] **Step 4: Write the component and its pure helpers**

Prepend to `services/web-ui/src/components/capabilities.rs`:

```rust
//! The deployment badge: which broker this UI is pointed at, and whether
//! trading is armed. Backed by `api::capabilities`
//! (core-api's `GET /capabilities`).
//!
//! Both helpers below fail safe. An error, an expired session, or a mode
//! string this build does not recognize renders "MODE UNKNOWN" in warning
//! styling — never "PAPER". Telling an operator they are on paper when that
//! cannot be proven is the one wrong answer here (CLAUDE.md #7).

use dioxus::prelude::*;

use crate::api::capabilities;

/// Shared badge geometry; the per-mode colors are appended by
/// `mode_badge_class`.
const BADGE_BASE: &str = "rounded px-2 py-0.5 text-xs font-semibold tracking-wide";

/// The badge text for a mode string, or "MODE UNKNOWN" for absent and
/// unrecognized values. Matching is exact and case-sensitive: core-api emits
/// lowercase `paper`/`live`, and anything else is by definition not a mode
/// this build understands.
pub fn mode_badge_label(mode: Option<&str>) -> &'static str {
    match mode {
        Some("paper") => "PAPER",
        Some("live") => "LIVE",
        _ => "MODE UNKNOWN",
    }
}

/// Tailwind classes for the badge. Live is red because it is the state where
/// a mistake costs real money; unknown is amber because it is a warning, not
/// a resting state.
pub fn mode_badge_class(mode: Option<&str>) -> String {
    let color = match mode {
        Some("paper") => "bg-slate-200 text-slate-700",
        Some("live") => "bg-red-100 text-red-800",
        _ => "bg-amber-100 text-amber-800",
    };
    format!("{BADGE_BASE} {color}")
}

/// The banner text when trading is disarmed, or `None` when it is armed or
/// unknown. An unknown state says nothing: claiming trading is disarmed when
/// it may be armed is its own kind of wrong.
pub fn disarmed_notice(submit_enabled: Option<bool>) -> Option<&'static str> {
    match submit_enabled {
        Some(false) => Some(
            "Trading is disarmed on this deployment — order, position, account, \
             and admin endpoints are unavailable.",
        ),
        _ => None,
    }
}

/// Badge + optional disarmed banner. Suspends on first render like every
/// other data-backed component in this app (`use_server_future(..)?`), and
/// degrades to the unknown badge rather than disappearing on error.
#[component]
pub fn ModeBadge() -> Element {
    let caps = use_server_future(capabilities)?;
    let view = caps().and_then(|r| r.ok());
    let mode = view.as_ref().map(|v| v.mode.clone());
    let submit_enabled = view.as_ref().map(|v| v.submit_enabled);

    rsx! {
        span { class: mode_badge_class(mode.as_deref()), "{mode_badge_label(mode.as_deref())}" }
        if let Some(notice) = disarmed_notice(submit_enabled) {
            div {
                class: "w-full bg-amber-50 px-6 py-2 text-sm text-amber-900",
                role: "status",
                "{notice}"
            }
        }
    }
}
```

Note the `mode_badge_class` tests compare and search the returned `String`; `assert!(...contains("red"))` and `assert_ne!` both work on `String` without change.

Declare the module in `services/web-ui/src/components/mod.rs`, beside `pub mod chart;`:

```rust
pub mod capabilities;
```

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server capabilities`
Expected: PASS, 3 tests.

- [ ] **Step 6: Render it in the nav header**

In `services/web-ui/src/components/mod.rs`, replace `NavHeader`:

```rust
/// Shared top nav for authed screens (Dashboard, Leaderboard): a link to
/// each so a user landing on either can reach the other in one click, plus
/// the deployment badge (paper/live, and a banner when trading is disarmed).
#[component]
pub fn NavHeader() -> Element {
    rsx! {
        nav { class: "flex items-center gap-4 border-b border-slate-200 bg-white px-6 py-3 text-sm font-medium text-slate-600",
            Link { to: Route::Dashboard {}, class: "hover:text-slate-900", "Dashboard" }
            Link { to: Route::Leaderboard {}, class: "hover:text-slate-900", "Leaderboard" }
            span { class: "ml-auto", capabilities::ModeBadge {} }
        }
    }
}
```

Add the import at the top of the same file:

```rust
use crate::components::capabilities;
```

If placing `ModeBadge` inside the `<nav>` puts the disarmed banner in an awkward spot (it renders as a sibling `div`), move the banner out of `ModeBadge` into `NavHeader` directly below the `<nav>` element, keeping `disarmed_notice` as the source of truth for the text and the tests unchanged.

- [ ] **Step 7: Build both targets and run the suite**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 8: Verify in a real browser**

With core-api and web-ui running locally, log in and load `/leaderboard`.

Expected with `SUBMIT_ENABLED=false`: a grey `PAPER` badge on the right of the nav, and the amber disarmed banner below it.
Expected with `SUBMIT_ENABLED=true` and paper credentials: the `PAPER` badge, no banner.

Report what actually rendered. If the local stack cannot be started, say so rather than asserting the check passed.

- [ ] **Step 9: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

```bash
git add services/web-ui/src/api.rs \
        services/web-ui/src/components/capabilities.rs \
        services/web-ui/src/components/mod.rs
git commit -m "feat(web-ui): paper/live badge and disarmed banner

Consumes core-api's GET /capabilities so the UI can tell 'trading
disarmed on purpose' from 'deployment broken', and always shows which
broker it is pointed at. Fails safe: an error, an expired session, or an
unrecognized mode renders MODE UNKNOWN in warning styling, never PAPER."
```

---

### Task 5: CSRF token plumbing and the same-origin guard

Spec Branch 1 item 1. Two independent layers in front of every mutating server function:

1. **Same-origin guard** — reject any request whose `Sec-Fetch-Site` / `Origin` says it did not come from this app. Applies immediately to `login`, the one mutating server fn that exists today.
2. **CSRF token as a body argument** — fetch the session's synchronizer token from core-api's `GET /auth/csrf` and forward it as `x-csrf-token` on mutating proxied requests.

**The token-forwarding half has no caller until Branch 3.** That is a known, accepted cost — the human chose to build it here rather than defer it. Two consequences the implementer must respect: `forward_post_json_csrf` and `use_csrf_token` will be dead code in this branch (annotate, do not delete), and every piece of the logic that *can* be pure must be pure and unit-tested, so the machinery is proven correct now rather than the first time a real order rides on it.

Why a body argument and not a cookie: core-api compares `x-csrf-token` against the **session row's** token (`auth/session.rs:148-156`), not against the `csrf_token` cookie. It is a synchronizer token, so the browser never needs to read a second cookie and `add_response_header`'s insert-not-append behavior never becomes a problem. Finding C1 in the spec explains why the alternative — web-ui fetching the token on the caller's behalf inside the mutating call — is unsafe: `dioxus-fullstack-0.7.9/src/magic.rs:542-551` decodes server-fn bodies with no `Content-Type` check, so a cross-site `text/plain` form post is CORS-simple and gets parsed. **That is exactly what the same-origin guard blocks**, which is why both layers exist and neither is optional.

**Files:**
- Create: `services/web-ui/src/server/origin.rs`
- Modify: `services/web-ui/src/server/mod.rs` (declare the module)
- Modify: `services/web-ui/src/server/proxy.rs` (add `forward_post_json_csrf`)
- Modify: `services/web-ui/src/api.rs` (add `csrf_token` server fn; guard `login`)
- Create: `services/web-ui/src/csrf.rs`
- Modify: `services/web-ui/src/lib.rs` and `services/web-ui/src/main.rs` (declare `mod csrf;` wherever the sibling modules are declared — match the existing pattern in both files)
- Test: `services/web-ui/src/server/origin.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `FullstackContext::current()` → `.parts_mut().headers`; `crate::server::proxy::{forward_get, core_url, core_api_base, inbound_cookie_header, relay_session_cookie, client}`.
- Produces: `server::origin::{Verdict, check, require_same_origin}`, `server::proxy::forward_post_json_csrf(&str, &T, &str)`, `api::csrf_token()`, `csrf::use_csrf_token()`. Branch 3 consumes all of them.

- [ ] **Step 1: Write the failing same-origin tests**

Create `services/web-ui/src/server/origin.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    const OURS: Option<&str> = Some("https://capy.example");

    #[test]
    fn same_origin_fetch_is_allowed_without_any_config() {
        // The common path: a modern browser calling our own server fn. No
        // WEB_UI_PUBLIC_ORIGIN needed.
        assert_eq!(check(Some("same-origin"), None, None), Verdict::Allow);
        assert_eq!(
            check(Some("same-origin"), Some("https://capy.example"), OURS),
            Verdict::Allow
        );
    }

    #[test]
    fn cross_site_and_same_site_are_denied() {
        // same-site is denied too: SameSite=Strict cookies are same-SITE, so a
        // sibling subdomain would otherwise carry a valid session.
        assert!(matches!(check(Some("cross-site"), None, None), Verdict::Deny(_)));
        assert!(matches!(check(Some("same-site"), None, None), Verdict::Deny(_)));
    }

    #[test]
    fn a_top_level_navigation_is_denied() {
        // `none` means a user-typed URL or bookmark. A server function is
        // never invoked that way, so it is a forged request.
        assert!(matches!(check(Some("none"), None, None), Verdict::Deny(_)));
    }

    #[test]
    fn an_unknown_sec_fetch_site_value_is_denied() {
        assert!(matches!(check(Some(""), None, None), Verdict::Deny(_)));
        assert!(matches!(check(Some("Same-Origin"), None, None), Verdict::Deny(_)));
        assert!(matches!(check(Some("whatever"), None, None), Verdict::Deny(_)));
    }

    #[test]
    fn without_sec_fetch_site_a_matching_origin_is_allowed() {
        assert_eq!(check(None, Some("https://capy.example"), OURS), Verdict::Allow);
    }

    #[test]
    fn without_sec_fetch_site_a_mismatched_origin_is_denied() {
        assert!(matches!(check(None, Some("https://evil.example"), OURS), Verdict::Deny(_)));
        assert!(matches!(
            check(None, Some("https://capy.example.evil.com"), OURS),
            Verdict::Deny(_)
        ));
        assert!(matches!(check(None, Some("null"), OURS), Verdict::Deny(_)));
    }

    #[test]
    fn a_request_that_proves_nothing_is_denied() {
        // No Sec-Fetch-Site and no Origin: curl, a script, or a browser too
        // old to be trusted. Deny — every legitimate caller of these server
        // functions is our own page in a modern browser.
        assert!(matches!(check(None, None, OURS), Verdict::Deny(_)));
        assert!(matches!(check(None, None, None), Verdict::Deny(_)));
        // Origin present but we have no configured origin to compare against.
        assert!(matches!(check(None, Some("https://capy.example"), None), Verdict::Deny(_)));
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server origin`
Expected: FAIL — the module is not declared and `check`/`Verdict` do not exist.

- [ ] **Step 3: Write the guard**

Prepend to `services/web-ui/src/server/origin.rs`:

```rust
//! Server-only: reject mutating server-function calls that did not originate
//! from this app.
//!
//! This is the outer of the two layers in front of every mutating server
//! function; core-api's CSRF check is the inner one. It exists because
//! `dioxus-fullstack-0.7.9/src/magic.rs:542-551` decodes a server-function
//! body with `serde_json::from_slice` and **no `Content-Type` check**, so a
//! cross-site `<form enctype="text/plain">` carrying a JSON-shaped body is a
//! CORS-simple request — never preflighted — that web-ui will happily parse.
//! `SameSite=Strict` does not save us: it is same-*site*, not same-*origin*,
//! and `deploy/k8s/base/ingress.yaml` declares no `host:` rule.
//!
//! Deny is the default. Every legitimate caller of these functions is this
//! app's own page in a browser new enough to send `Sec-Fetch-Site`; anything
//! that cannot prove where it came from is refused.
#![cfg(feature = "server")]

use dioxus::prelude::dioxus_fullstack::FullstackContext;
use dioxus::prelude::ServerFnError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// A fixed, non-identifying reason. It is logged, never returned to the
    /// caller — a forged request learns nothing about why it failed.
    Deny(&'static str),
}

/// Pure origin decision.
///
/// `sec_fetch_site` and `origin` are the inbound header values;
/// `expected_origin` is this deployment's public origin
/// (`WEB_UI_PUBLIC_ORIGIN`), which is only consulted on the legacy path.
///
/// `same-site` is denied alongside `cross-site`: the session cookie is
/// `SameSite=Strict`, which a sibling subdomain satisfies, so a same-site
/// request would arrive fully authenticated.
pub fn check(
    sec_fetch_site: Option<&str>,
    origin: Option<&str>,
    expected_origin: Option<&str>,
) -> Verdict {
    match sec_fetch_site {
        Some("same-origin") => Verdict::Allow,
        // Present but not same-origin — cross-site, same-site, none, or a
        // value this build does not know. All refused.
        Some(_) => Verdict::Deny("sec-fetch-site not same-origin"),
        // Legacy path: no Sec-Fetch-Site. Fall back to an exact Origin match,
        // which requires the deployment to have declared its own origin.
        None => match (origin, expected_origin) {
            (Some(o), Some(expected)) if o == expected => Verdict::Allow,
            (Some(_), Some(_)) => Verdict::Deny("origin mismatch"),
            (Some(_), None) => Verdict::Deny("no configured origin to compare"),
            (None, _) => Verdict::Deny("no origin evidence"),
        },
    }
}

/// Read the inbound headers and enforce [`check`]. Call this as the first
/// statement of every mutating `#[server]` function.
///
/// The error crossing back to the browser is a fixed string with no detail:
/// the reason goes to the server log only.
pub fn require_same_origin(function: &'static str) -> Result<(), ServerFnError> {
    let (sec_fetch_site, origin) = match FullstackContext::current() {
        Some(ctx) => {
            let parts = ctx.parts_mut();
            let get = |name: &str| {
                parts
                    .headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
            };
            (get("sec-fetch-site"), get("origin"))
        }
        // No request context at all (SSR pre-render, a direct call in a test
        // harness). Nothing to prove, so nothing is allowed.
        None => (None, None),
    };

    let expected = std::env::var("WEB_UI_PUBLIC_ORIGIN")
        .ok()
        .filter(|s| !s.is_empty());

    match check(
        sec_fetch_site.as_deref(),
        origin.as_deref(),
        expected.as_deref(),
    ) {
        Verdict::Allow => Ok(()),
        Verdict::Deny(reason) => {
            // `reason` is one of this module's own static strings and the
            // function name is a literal — neither interpolates a header
            // value, so a forged Origin can never be reflected into the log.
            tracing::warn!(function, reason, "rejected cross-origin server-fn call");
            Err(ServerFnError::new("request rejected"))
        }
    }
}
```

Declare it in `services/web-ui/src/server/mod.rs`, beside `pub mod proxy;`:

```rust
pub mod origin;
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server origin`
Expected: PASS, 7 tests.

- [ ] **Step 5: Apply the guard to `login`**

In `services/web-ui/src/api.rs`, add as the **first statement** of the `login` server fn body, before the `LoginBody` declaration:

```rust
    // Layer one: this call must have come from our own page. core-api cannot
    // help here — `POST /auth/login` is a public route, never wrapped by
    // `require_auth`, so it carries no CSRF check of its own.
    crate::server::origin::require_same_origin("login")?;
```

- [ ] **Step 6: Add the CSRF-forwarding proxy helper**

In `services/web-ui/src/server/proxy.rs`, add beside `forward_post_json`:

```rust
/// `POST path` with a JSON `body` on core-api, forwarding the inbound session
/// cookie **and** the caller's CSRF token as `x-csrf-token`.
///
/// Use this for every mutating request behind core-api's `require_auth`;
/// `forward_post_json` is for public routes only. core-api compares the
/// header against the session row's token
/// (`core-api/src/auth/session.rs:148-156`), so the token travels as a
/// server-fn body argument from the page — the browser never reads the
/// `csrf_token` cookie and no second `Set-Cookie` is ever relayed.
///
/// Never logs `body` or `csrf_token`.
#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).
pub async fn forward_post_json_csrf<T>(
    path: &str,
    body: &T,
    csrf_token: &str,
) -> Result<reqwest::Response, reqwest::Error>
where
    T: serde::Serialize + ?Sized,
{
    let mut req = client()
        .post(core_url(&core_api_base(), path))
        .json(body)
        .header("x-csrf-token", csrf_token);
    if let Some(cookie) = inbound_cookie_header() {
        req = req.header(COOKIE, cookie);
    }
    let resp = req.send().await?;
    relay_session_cookie(resp.headers());
    Ok(resp)
}
```

Do not add a fallback that sends the request without the header if the token is not a valid header value — a mutating request with no CSRF token must fail, not proceed.

- [ ] **Step 7: Add the token-fetch server fn**

In `services/web-ui/src/api.rs`, beside `current_user`:

```rust
/// Fetch this session's CSRF token from core-api's `GET /auth/csrf`.
///
/// The token is a *synchronizer* token — core-api checks it against the
/// session row, not against a cookie — so it is safe to hand to the page and
/// pass back as an argument to a mutating server function. It is NOT safe for
/// a mutating server function to call this itself on the caller's behalf:
/// that would supply the correct token for a forged request and core-api's
/// check could never fail (spec finding C1). Fetch it here, pass it in there.
#[server]
pub async fn csrf_token() -> Result<String, ServerFnError> {
    #[derive(Deserialize)]
    struct CsrfResp {
        csrf_token: String,
    }

    let resp = crate::server::proxy::forward_get("/auth/csrf")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/auth/csrf",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("csrf token unavailable"));
    }

    // Never logged, never rendered — it goes into page state and comes back
    // as a server-fn argument.
    Ok(resp
        .json::<CsrfResp>()
        .await
        .map_err(|_| ServerFnError::new("csrf response was not understood"))?
        .csrf_token)
}
```

- [ ] **Step 8: Add the page-state hook**

Create `services/web-ui/src/csrf.rs`:

```rust
//! Page-state access to the session's CSRF token.
//!
//! Fetched once per page via SSR and passed *into* mutating server functions
//! as an argument. A mutating server function must never call
//! `api::csrf_token` itself — see that function's doc and spec finding C1.

use dioxus::prelude::*;

use crate::api::csrf_token;

/// The session's CSRF token, or `None` while it is loading or if it could not
/// be fetched. A screen with `None` must disable its mutating controls rather
/// than submit without a token: core-api would reject the request anyway, and
/// a disabled control says so before the user commits to an action.
#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).
pub fn use_csrf_token() -> Option<String> {
    let token = use_server_future(csrf_token).ok()?;
    token().and_then(|r| r.ok())
}
```

Declare `mod csrf;` in **both** `services/web-ui/src/lib.rs` and `services/web-ui/src/main.rs`, matching how the sibling modules are declared in each — read both files first; they differ, and a module declared in only one will fail to build for the other target.

`use_server_future` returns a suspended `Result`; if `.ok()?` does not typecheck against 0.7.9's actual return type, adapt the body to that type rather than changing the signature — callers need `Option<String>`.

- [ ] **Step 9: Build both targets and run the suite**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0. The server-only modules must not appear in the WASM build — `origin.rs` is `#![cfg(feature = "server")]` and the `#[server]` macro handles the rest.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 10: Verify the guard actually blocks a forged call**

Start web-ui locally. Find the login server function's generated endpoint path from the browser devtools Network tab during a normal login, then replay it without a browser origin:

```bash
curl -si -X POST 'http://localhost:8080/<the server fn path>' \
  -H 'Content-Type: application/json' \
  -d '{"username":"x","password":"x","totp":null}'
```

Expected: rejected — no `Sec-Fetch-Site`, no `Origin`, so `check` returns `Deny("no origin evidence")` and the response is the generic `request rejected` error, **not** a login attempt. Confirm the server log shows the warning with `function="login"`.

Then confirm a real browser login still works end to end. A guard that blocks legitimate logins is worse than the hole it closes — if the browser path breaks, stop and report rather than loosening the rules to make it pass.

Report both results. If the local stack cannot be started, say so rather than asserting the checks passed.

- [ ] **Step 11: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. The two `#[allow(dead_code)]` annotations are deliberate and carry a comment naming the branch that will consume them.

```bash
git add services/web-ui/src/server/origin.rs \
        services/web-ui/src/server/mod.rs \
        services/web-ui/src/server/proxy.rs \
        services/web-ui/src/api.rs \
        services/web-ui/src/csrf.rs \
        services/web-ui/src/lib.rs \
        services/web-ui/src/main.rs
git commit -m "feat(web-ui): same-origin guard and CSRF token plumbing

Dioxus decodes server-fn bodies with no Content-Type check, so a
cross-site text/plain form post is CORS-simple and gets parsed, and
SameSite=Strict is same-site not same-origin. require_same_origin denies
by default and now fronts login, which core-api cannot protect because
POST /auth/login is a public route with no CSRF check of its own.

The token half — csrf_token(), use_csrf_token(), and
forward_post_json_csrf() — has no caller until Branch 3's order ticket
and is marked dead_code until then. The token is a synchronizer token
checked against the session row, so it travels as a server-fn argument
from the page; a mutating server fn fetching it itself would supply the
correct token for a forged request (spec finding C1)."
```

---

### Task 6: Record the single-operator invariant and the CSRF decision

Two assumptions currently live only as passing comments or, worse, as a warning that describes a workaround the design has since rejected. Both are load-bearing enough that a future contributor needs to find them where the binding rules live.

`services/web-ui/src/server/proxy.rs:51-62` warns that a future mutating proxy must relay a second `Set-Cookie` and thread `x-csrf-token`. The SP3 design rejected that approach outright: core-api compares the header against the **session row's** token (`auth/session.rs:148-156`), making it a synchronizer token, so the token can travel as a server-fn body argument and no second cookie is ever needed. The warning is replaced by the decision, not worked around.

**Files:**
- Modify: `CLAUDE.md` (Non-negotiable principles)
- Modify: `services/gateway/src/snapshot.rs:1-3`
- Modify: `services/web-ui/src/server/proxy.rs:38-62`

**Interfaces:**
- Consumes: nothing. Produces: nothing. Documentation only — no code paths change.

- [ ] **Step 1: Add the invariant to CLAUDE.md**

In `CLAUDE.md`, under "Non-negotiable principles", append after item 8:

```markdown
9. **Single operator.** The platform runs one broker account and one trading
   operator. Orders, positions, and account equity are account-level broker
   facts: they are never partitioned per user, and any UI that shows them
   shows them account-wide, labeled as such. A second operator is a design
   change — it needs a sub-ledger reconciled against broker truth — not a
   feature flag.
```

- [ ] **Step 2: Point the gateway's snapshot assumption at the rule**

In `services/gateway/src/snapshot.rs`, replace the module doc:

```rust
//! Assemble the `snapshot` message from the LVC for a subscription: the latest
//! quote (or crypto mid) for each subscribed instrument, plus all orders and
//! positions (single operator — everything belongs to the one user).
```

with:

```rust
//! Assemble the `snapshot` message from the LVC for a subscription: the latest
//! quote (or crypto mid) for each subscribed instrument, plus all orders and
//! positions.
//!
//! Orders and positions are sent in full, unfiltered by who is asking, because
//! the platform is single-operator by design: they are account-level broker
//! facts on one broker account, not per-user rows (CLAUDE.md principle #9).
//! This is an invariant to uphold, not an oversight to fix — adding a second
//! operator means adding a sub-ledger reconciled against broker truth, and
//! this function would be one of the places that has to change.
```

- [ ] **Step 3: Replace the stale CSRF warning in the web-ui proxy**

In `services/web-ui/src/server/proxy.rs`, replace the final paragraph of the `relay_session_cookie` doc comment — the block beginning "CSRF is enforced by core-api's `require_auth`" and ending "or the forwarded request will 403." — with:

```rust
/// CSRF is enforced by core-api's `require_auth` only on unsafe HTTP methods
/// (POST/PUT/PATCH/DELETE). `POST /auth/login` is exempt because it is a
/// public route (never wrapped by `require_auth`); `GET /auth/me` and
/// `GET /capabilities` are exempt because GET is a safe method. All three
/// therefore work with a session-cookie-only relay.
///
/// A mutating proxy does **not** need a second cookie relayed here — see
/// `forward_post_json_csrf` below. core-api compares the `x-csrf-token`
/// header against the *session row's* token
/// (`core-api/src/auth/session.rs:148-156`), not against the cookie — it is a
/// synchronizer token, not a double-submit cookie. So the token travels from
/// the page into the mutating server function as a body argument, and that
/// function sets the header on the outbound request. The browser never needs
/// to read the `csrf_token` cookie, and `add_response_header`'s
/// insert-not-append behavior never becomes a problem. See
/// `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md`
/// (decision 1 and finding C1) for why the alternative — having web-ui fetch
/// the token itself on the caller's behalf — is unsafe.
```

- [ ] **Step 4: Verify nothing broke**

Run: `cargo test --workspace`
Expected: PASS. These are comment-only edits; a failure means something else was touched.

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0.

- [ ] **Step 5: Commit**

```bash
git add CLAUDE.md \
        services/gateway/src/snapshot.rs \
        services/web-ui/src/server/proxy.rs
git commit -m "docs: record the single-operator invariant and the CSRF decision

Single-operator was an assumption living in a parenthetical in the
gateway snapshot builder; it is now CLAUDE.md principle #9, because it is
the reason orders and positions are never partitioned per user. The
web-ui proxy's warning about relaying a second Set-Cookie is replaced by
the SP3 decision it was superseded by: core-api checks the CSRF header
against the session row, so the token travels as a body argument and no
second cookie is ever needed."
```

---

## Resolved: CSRF plumbing stays in Branch 1

I proposed deferring the CSRF token plumbing to Branch 3, on the grounds that Branch 1's only mutating server fn is `login` — a *public* core-api route, exempt from `require_auth` and therefore from CSRF — so the token half would ship with no caller.

**The human reviewed that and chose to build it in Branch 1 as specced.** Task 5 does so.

What that means for reviewers, stated plainly so it is not re-litigated per-task:

- `forward_post_json_csrf` and `use_csrf_token` are **deliberately dead code** in this branch, annotated with the branch that consumes them. A reviewer flagging them as YAGNI is describing an accepted trade-off, not a defect — do not dispatch a fix that deletes them.
- The same-origin guard is **not** dead: it fronts `login` immediately, and `login` is the one place core-api cannot help, because a public route carries no CSRF check of its own.
- The compensating requirement is that the logic be pure and tested now (`check` has seven unit tests) rather than first exercised when a real order depends on it.

## Not in this branch

- Typed WS order/position frames, the gateway subscription-filter fix (I1), the snapshot race (I2), the enum fallback (I7) — Branch 2.
- The order ticket, the geometry recompute, the `time_in_force` derivation (I4) — Branch 3.
- Close / Cancel-open-orders — Branch 4.
- Admin panic — Branch 5, blocked on I9 (cancel-all before flatten-all leaves every bot position with no broker-side protection, violating CLAUDE.md #6).
- The three-disagreeing-positions problem (I3): surfaced in Branch 2, where positions are first displayed.
