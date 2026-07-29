# SP3 Branch 3 — The Order Ticket Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the Dioxus UI its first order-placing surface — a review-then-confirm ticket that mints its own idempotency key, shows the operator exactly what will be sent (including the crypto time-in-force the server silently coerces), and cannot place two orders from one intent.

**Architecture:** Eight tasks. The first is a **spike** that empirically proves random id generation works in the WASM build, because everything downstream depends on a client-minted `client_order_id` and the `uuid` crate's feature graph does not obviously supply a random source on `wasm32-unknown-unknown`. Then the pure, WASM-safe core lands bottom-up in `services/web-ui/src/order/` — wire mirror, geometry, draft validation, state machine — each fully unit-tested before any UI exists. Then the single mutating `#[server]` function, then the ticket component, then mounting it on `/trading` and placing a real paper order.

**Tech Stack:** Rust, Dioxus 0.7.9 fullstack (SSR + WASM), `rust_decimal`, `uuid`, serde, Tailwind v4. Server side: axum, reqwest (via the existing `server::proxy`).

**Spec:** `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md` — the Branch 3 section, the "UI component architecture" section, and findings C1, C2, I4, I5.

**Research:** `.superpowers/sdd/b3-research.md` — verbatim source excerpts and file:line citations, verified against HEAD `b149352`. **That file is the primary source. Where it and any older design doc disagree, the research file wins** — it was checked against the code that actually merged.

## Settled decisions — do not re-open

These seven were decided before this plan was written. They are recorded here so no task re-litigates them.

1. **The client mints `client_order_id`, and the WASM capability is PROVEN FIRST.**
   `services/web-ui` does not depend on `uuid` at all today. The workspace pin is
   `uuid = { version = "1", features = ["v4"] }` (root `Cargo.toml:59`), and
   `uuid` 1.23.4 declares its `getrandom` dependency under
   `cfg(not(all(target_arch = "wasm32", any(target_os = "unknown", target_os = "none"))))`
   — i.e. **not for our browser target at all**. Task 1 is a spike whose whole
   job is to settle this with an actual
   `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`,
   not an assumption. Preferred approach: enable the appropriate backend feature
   for the wasm target (`uuid/js`, which is `uuid`'s WebCrypto path). Documented
   fallback, written out in full in Task 1: generate the id from
   `web_sys::window().crypto().get_random_values_with_u8_array()`, which is
   browser-native and adds no new random-source dependency.
   **If neither works, ESCALATE — do not silently move minting to the server.**
   Server-side minting destroys the replay guarantee that is the entire point:
   the client must be able to re-send the *identical* id after a lost response.

2. **The ticket REMINTS `client_order_id` on every draft edit.** Carried from
   Branch 1's review and re-confirmed by the `HAZARD` comment at
   `services/core-api/src/submit/http.rs:392-406`: the `WriteAhead::Duplicate`
   branch echoes the prior order stored for that key **without comparing the
   replayed request body**. Reusing a key across a changed body therefore
   returns a 200 success response describing a *different* order while the new
   one is never placed. This plan satisfies the rule *by construction*: the
   `OrderDraft` never stores an id at all. An id is minted inside
   `state::review`, at the Editing → Reviewing transition, and lives only inside
   the `ReviewedOrder` snapshot. Any edit returns the ticket to `Editing`, which
   discards that snapshot; re-reviewing mints a fresh id. The id is reused for
   exactly one thing: a byte-identical retry of a request whose outcome was
   `Failed` or `Unreachable`. Task 5 pins both halves with tests.

3. **Follow the code Branch 2 actually merged, not any older design doc's
   prediction.** Branch 2 shipped a simpler shape than the pre-Branch-2 UI
   design doc described:
   - Pure merge logic lives in `services/web-ui/src/trading/{blotter,positions}.rs`.
     There is **no** `components/trading/` directory.
   - The whole `/trading` screen is one file, `services/web-ui/src/screens/trading.rs`
     (546 lines including tests), with `PositionsPanel` and `OrdersBlotter` as
     inline `#[component]` fns.
   - `OrderUpdate` / `PositionUpdate` live in `crates/contracts/src/ws.rs`,
     shared with the gateway, along with `canonical_side` / `canonical_status`
     and the `OrderSide` enum. **Reuse `contracts::ws::OrderSide`** — this plan
     does not define a second side type.
   - Three separate `use_server_future` seed calls (`api::orders`,
     `api::positions`, `api::ledger_positions`), not one aggregator.
   - `trading/blotter.rs::merge_orders` is a **`ts_ns`-comparison** merge (the
     greater `ts_ns` wins, ties preferring live), which is stricter than the old
     doc's "live always wins". **Any Branch 3 code touching those rows must match
     it.** This branch adds no such code — see decision 7.

4. **`time_in_force` is DERIVED and displayed, never merely validated (finding I4).**
   `services/core-api/src/risk/validate.rs:95-100` checks only that
   `time_in_force` is non-empty. `services/core-api/src/submit/order.rs:33-38`
   then **silently coerces crypto to `"gtc"`** on the way to Alpaca, and the
   pre-mapping value is what gets echoed into `order_submissions.request`, so
   the coercion is invisible in the audit trail too. The review panel must show
   what will **actually** be sent, including that coercion, with an explicit
   note naming it. Reviewing "BTC-USD.X market DAY" while a GTC order rests
   overnight is a direct repeat of the LESSONS rule *never trust stated numbers*.
   This plan goes one step further than "display it": the request body carries
   the **derived** value, so the DB echo tells the truth as well.

5. **Branch 1's CSRF plumbing gets its first real consumer here, and the
   `AUTH_ENABLED=false` case is handled deliberately.** `csrf::use_csrf_token`
   and `server::proxy::forward_post_json_csrf` are both marked
   `#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).`
   This branch makes them live and removes those annotations. Every mutating
   `#[server]` fn calls `crate::server::origin::require_same_origin("<name>")?`
   as its **literal first statement**, before reading anything else from the
   request, exactly as `api::login` does (`api.rs:73`).

   **The `AUTH_ENABLED=false` behavior, decided here so no implementer has to:**
   with auth disabled, core-api never invokes the auth router
   (`main.rs:197-200`), so `/auth/csrf` 404s and `use_csrf_token()` returns
   `None` **forever** — and core-api enforces no CSRF check on `POST /orders`
   in that mode either. Therefore **a missing CSRF token MUST NOT disable
   submission.** `api::place_order` takes `csrf_token: Option<String>` and
   forwards `unwrap_or_default()` (the empty string) as `x-csrf-token`; a
   deployment that requires a token rejects that with a 403, which the ticket
   surfaces explicitly as `SubmitOutcome::Forbidden`. The ticket renders a
   non-blocking warning line when the token is absent and leaves the button
   live. Rationale: the client cannot distinguish "loading", "fetch failed",
   and "no token exists in this deployment" from the `None` alone; the server
   is the authority on whether a token is required, and failing loudly at the
   server beats a button that is permanently dead in dev and CI. Sending a
   request without a token can never itself cause harm — the same-origin guard
   still runs, and core-api still refuses it wherever it matters.

6. **The pure core lives in `services/web-ui/src/order/`** — `id.rs`
   (idempotency key), `request.rs` (wire mirror), `geometry.rs` (recomputed
   review numbers in `Decimal`), `ticket.rs` (draft + advisory validation + TIF
   derivation), `state.rs` (Editing → Reviewing → Submitting → Settled, plus the
   response classifier). All pure, all unit-tested, all WASM-safe: no I/O, no
   clock, no browser API, no `#[cfg]` seams except the one inside `id.rs` if the
   Task 1 fallback is taken.

   **`geometry.rs`'s module doc MUST state that it is a SIBLING of
   `crates/promotion/src/geometry.rs`, not a parent.** That module recomputes
   side-symmetric **percentages** — its load-bearing test
   `short_and_long_specs_recompute_identically`
   (`crates/promotion/src/geometry.rs:407-415`) proves a long and a short with
   identical `(stop_loss_pct, take_profit_pct)` produce byte-identical metrics,
   because a percentage move is direction-free. This module recomputes
   direction-dependent **absolute prices**, where a 100/110/95 triple means
   opposite things long vs. short — the server's own side-aware inversion check
   (`risk/validate.rs:215-242`) is the proof. Unifying them would either break
   the promotion gate's side-symmetry invariant or produce wrong signs here. The
   doc says so, and a test pins the asymmetry.

7. **`merge.rs` is deliberately NOT written.** The spec listed it as
   "`merge.rs` (seed ⊕ live)", but Branch 2 already shipped that merge in
   `services/web-ui/src/trading/blotter.rs`, and it is a `ts_ns`-comparison
   merge. Injecting an optimistic "pending" row for a just-submitted order would
   require fabricating a client-side `ts_ns`; a fabricated timestamp in the
   future would suppress the real `order.update` frame when it arrives, and one
   in the past would make the row invisible. The blotter picks the order up from
   the websocket the moment core-api accepts it, which is the correct source.
   No optimistic row, no `merge.rs`.

8. **Order classes are restricted to simple (`""`) and `"bracket"`.** `"oto"`,
   `"oco"` and `"otoco"` are out of scope. This is not arbitrary: the server's
   `bracket_legs` validator runs only for `{"bracket","oco","otoco"}` and
   **deliberately excludes `"oto"`** (`risk/validate.rs:49-51`, pinned by
   `oto_stop_only_enter_is_not_rejected_by_bracket_validation`), so a client that
   validated an `oto` stop leg would be **stricter than the server** — the one
   direction this branch's validation rule forbids. Excluding `oto` removes the
   exception rather than documenting it.

## Global Constraints

Every task's requirements implicitly include this section.

- **Money is never a float.** Prices and sizes are decimal strings on the wire
  and `rust_decimal::Decimal` for the geometry recompute. **Display rounding
  NEVER feeds the request body — the wire carries the user's original strings**
  (whitespace-trimmed, never reformatted, never rounded). The only sanctioned
  `f64` in web-ui is `services/web-ui/src/components/chart.rs`, which this
  screen does not use. `web-ui` depends on `rust_decimal` but **not**
  `rust_decimal_macros`, so tests construct decimals with
  `Decimal::from_str("...").unwrap()`, never `dec!`.
- **Parse money exactly the way the server does.** The server's
  `risk/validate.rs::money_str` (lines 25-33) is
  `Decimal::from_str(s)` with `d > Decimal::ZERO`. Client-side validation uses
  the same `FromStr` parse on the same string it is about to send. Using a
  stricter parser (`from_str_exact`) would reject values the server accepts —
  a false reject, which is the failure mode this branch must not have.
- **One order path.** Every order still flows gateway → OMS → risk → Alpaca.
  This branch adds a UI and an idempotency key; it adds **no new route to the
  broker**. `POST /orders` is the only endpoint it calls.
- **Additive only.** No proto change, no topic rename, no SQL migration, no
  mutation of a published schema or an existing golden fixture. No change to
  `services/core-api` at all — Branch 1 already added the optional
  `client_order_id` field this branch consumes. React `web/` untouched.
- **Both build targets green every task:**
  - `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
  - `cargo test -p web-ui --no-default-features --features server`
- **Lint gate every task:** `cargo fmt --all --check` and
  `cargo clippy --workspace --all-targets -- -D warnings`. **Check the BARE
  exit code.** Never pipe either to `tail`, `head`, or `echo` — the pipe's exit
  status masks the command's, and a fmt-dirty commit has reached `main` in this
  repo exactly that way.
- **SSR safety.** Any browser-only capability is isolated behind a paired
  `#[cfg(feature = "web")]` / `#[cfg(not(feature = "web"))]` pair of free
  functions with the **same signature**, both called **unconditionally** from
  the component body, so hook-call order is identical within whichever build
  compiled. `services/web-ui/src/screens/trading.rs:62-72` and
  `services/web-ui/src/screens/dashboard.rs:56-88` are the existing examples;
  follow them rather than inventing a third seam.
- **Re-render isolation.** Quotes tick continuously and Dioxus signals subscribe
  at whole-signal granularity. Every consumer of orders/positions sits behind a
  `use_memo` whose output derives `PartialEq`. `ReadSignal<T>` goes down to
  children; `EventHandler<T>` comes up. **Never hand a writable `Signal` to a
  child.**
- **The double-submit guard is a SYNCHRONOUS read-and-set of the phase at the
  top of the handler, BEFORE the first `.await` or `spawn`.** A `disabled:`
  attribute alone takes effect only after a re-render, so two clicks in one
  frame both see an enabled button. Dioxus 0.7.9 polls an async event handler
  once synchronously via `now_or_never`, so only work done in that first
  synchronous slice is guaranteed to have happened before a second click can
  land.
- **Confirm buttons are `r#type: "button"` with an explicit `onclick`.** A
  `type="submit"` confirm would let Enter-Enter place a live order straight from
  a text field.
- **The reviewed order is snapshotted BY VALUE**, and every input disables while
  reviewing, so the user cannot edit after reviewing and confirm something they
  never saw. The submit handler reads the snapshot out of the phase, never out
  of the live draft.
- **Client validation is advisory and must never be MORE PERMISSIVE than the
  server in the sense that matters here: it must never REJECT what the server
  would accept.** A false accept costs a round trip; a false reject blocks a
  legitimate trade, which is worse. Task 4 includes a table test asserting this
  directionally against the server's real rules, transcribed from research
  section A5.
- **422 renders EVERY violation.** The risk engine is not fail-fast:
  `risk/validate.rs::evaluate` (lines 55-70) pushes into one `Vec<Violation>`
  across every validator and `submit_order` echoes the **full** array
  (`http.rs:451-453`). `multiple_violations_are_all_reported`
  (`validate.rs:710-719`) pins a 3-violation reject from one bad request.
  Nothing is truncated to "the first error".
- **The 200 `{"duplicate": true}` response is SUCCESS**, not an error. Every
  consumer treats it so, and it is styled like a success, not like a failure.
- **`violation.message` renders as a text node. No `dangerous_inner_html`
  anywhere on this screen. Rejection messages do not auto-dismiss.**
- **Every row `for` is keyed on `order_id` / `instrument_id`, never an index.**
  The one list without a natural id (violations) is keyed on
  `"{code}:{message}"`, which is stable and never reorders.
- **Error bodies from core-api are surfaced by CODE, never by internal detail.**
  The generic `{"error": ...}` envelope can carry `"map: {MapError}"` or
  `"place_order: ..."`, which embed internal state; those never cross to the
  browser. Violation `message` strings are different — they are operator-facing
  risk explanations and are shown verbatim as text nodes.
- **No secrets in code, logs, or manifests.** `forward_post_json_csrf` never
  logs `body` or `csrf_token`; nothing this branch adds may log a request body,
  a token, or a cookie.
- Conventional commits. **Stage explicit paths only — never `git add -A` or
  `git add .`** (tracked `.env.example` holds real secrets).

---

### Task 1: SPIKE — prove random `client_order_id` minting works in the WASM build

**This task exists to settle a build-time question empirically before anything depends on the answer.** Every later task assumes the browser can mint a `capy-<uuid>` idempotency key. Research section F16 established that `services/web-ui` does not depend on `uuid` at all today, and that `uuid` 1.23.4 declares `getrandom` only for **non**-`wasm32-unknown-unknown` targets. Reading the manifest is not proof either way; running the project's own WASM build gate is.

The exact shape the server accepts is narrow (`services/core-api/src/submit/client_id.rs:29-42`): the literal prefix `capy-` followed by a **lowercase, hyphenated, standard-form** UUID that is not nil. Uppercase, braced, URN, and unhyphenated forms all parse as valid UUIDs and are all **rejected**, because they would re-render differently on replay and the caller could never reproduce the exact string that makes the duplicate branch fire. `Uuid::new_v4().hyphenated().to_string()` produces exactly the accepted shape.

`is_valid_client_order_id` mirrors the server's `validate` so the ticket can prove its own minter is correct in a unit test rather than discovering a mismatch as a `bad_client_order_id` 422 in front of an operator.

**Files:**
- Modify: `services/web-ui/Cargo.toml` (add the `uuid` dependency; extend the `web` feature)
- Create: `services/web-ui/src/order/mod.rs`
- Create: `services/web-ui/src/order/id.rs`
- Modify: `services/web-ui/src/lib.rs` (declare `pub mod order;`)
- Test: `services/web-ui/src/order/id.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `uuid::Uuid` (new dependency).
- Produces, used by Task 5:
  - `crate::order::id::CLIENT_ORDER_ID_PREFIX: &str` (`"capy-"`)
  - `crate::order::id::new_client_order_id() -> String`
  - `crate::order::id::is_valid_client_order_id(raw: &str) -> bool`

- [ ] **Step 1: Add the dependency and wire the wasm random-source feature**

In `services/web-ui/Cargo.toml`, add after the `contracts = { ... }` block's `# NOTE:` comment and before `serde = { workspace = true }`:

```toml
# Client-minted idempotency keys (order::id). Shares the workspace pin so the
# browser mints byte-identical ids to core-api's own
# `submit::order::new_client_order_id`. See the `web` feature below for the
# wasm32-unknown-unknown random source, which uuid does NOT supply by default.
uuid = { workspace = true }
```

Then extend the `web` feature list — replace:

```toml
web = [
    "dioxus/web",
    "dep:gloo-net",
    "dep:gloo-timers",
    "dep:futures-util",
    "dep:web-sys",
    "dep:js-sys",
]
```

with:

```toml
web = [
    "dioxus/web",
    "dep:gloo-net",
    "dep:gloo-timers",
    "dep:futures-util",
    "dep:web-sys",
    "dep:js-sys",
    # REQUIRED, not optional. uuid 1.23.4 declares its getrandom dependency
    # under cfg(not(all(target_arch = "wasm32", any(target_os = "unknown",
    # target_os = "none")))) — i.e. NOT for the browser target — and its
    # wasm32-unknown-unknown rng module emits a hard `compile_error!` unless
    # one of `js`, `rng-getrandom`, or `rng-rand` is enabled. `js` is the
    # WebCrypto path (crypto.getRandomValues via wasm-bindgen); it needs no
    # RUSTFLAGS, unlike getrandom 0.3+'s wasm_js backend. On a native build
    # this feature is inert: wasm-bindgen/js-sys are declared only under the
    # wasm32 target, so enabling it there activates nothing.
    "uuid/js",
]
```

- [ ] **Step 2: Write the failing tests**

Create `services/web-ui/src/order/id.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minted_id_has_the_exact_shape_core_api_accepts() {
        // `capy-` + a lowercase hyphenated UUID = 5 + 36 characters.
        let id = new_client_order_id();
        assert!(id.starts_with(CLIENT_ORDER_ID_PREFIX), "{id}");
        assert_eq!(id.len(), 41, "{id}");
        assert_eq!(id.matches('-').count(), 5, "prefix hyphen + 4 UUID hyphens: {id}");
        assert_eq!(id, id.to_ascii_lowercase(), "must be lowercase: {id}");
        assert!(is_valid_client_order_id(&id), "{id}");
    }

    #[test]
    fn two_mints_are_different() {
        // The whole point of the key: a second intent must never collide with
        // a first one, or core-api's duplicate branch would swallow a real,
        // different order.
        let a = new_client_order_id();
        let b = new_client_order_id();
        assert_ne!(a, b);
    }

    #[test]
    fn the_validator_accepts_a_known_good_id() {
        assert!(is_valid_client_order_id(
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427"
        ));
    }

    #[test]
    fn the_validator_rejects_a_missing_or_wrong_prefix() {
        // Mirrors core-api/src/submit/client_id.rs's own tests exactly.
        assert!(!is_valid_client_order_id(
            "1b4e28ba-2fa1-11d2-883f-0016d3cca427"
        ));
        assert!(!is_valid_client_order_id(
            "bot-1b4e28ba-2fa1-11d2-883f-0016d3cca427"
        ));
        assert!(!is_valid_client_order_id(
            "CAPY-1b4e28ba-2fa1-11d2-883f-0016d3cca427"
        ));
    }

    #[test]
    fn the_validator_rejects_uuid_forms_that_would_not_round_trip() {
        // These all parse as UUIDs but re-render differently, so a replay of
        // the exact string would MISS core-api's duplicate branch and place a
        // second live order.
        assert!(!is_valid_client_order_id(
            "capy-1B4E28BA-2FA1-11D2-883F-0016D3CCA427"
        ));
        assert!(!is_valid_client_order_id(
            "capy-{1b4e28ba-2fa1-11d2-883f-0016d3cca427}"
        ));
        assert!(!is_valid_client_order_id(
            "capy-urn:uuid:1b4e28ba-2fa1-11d2-883f-0016d3cca427"
        ));
        assert!(!is_valid_client_order_id(
            "capy-1b4e28ba2fa111d2883f0016d3cca427"
        ));
    }

    #[test]
    fn the_validator_rejects_the_nil_uuid_and_junk() {
        assert!(!is_valid_client_order_id(
            "capy-00000000-0000-0000-0000-000000000000"
        ));
        assert!(!is_valid_client_order_id(""));
        assert!(!is_valid_client_order_id("capy-"));
        assert!(!is_valid_client_order_id("capy-not-a-uuid"));
        assert!(!is_valid_client_order_id(
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427 "
        ));
        assert!(!is_valid_client_order_id(
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427\n"
        ));
    }
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server order::id`
Expected: FAIL — `error[E0433]: failed to resolve: use of undeclared crate or module 'order'`; the module is not declared and neither `new_client_order_id` nor `is_valid_client_order_id` exists.

- [ ] **Step 4: Write the module**

Prepend to `services/web-ui/src/order/id.rs`:

```rust
//! The client-minted idempotency key.
//!
//! `POST /orders` accepts an optional caller-supplied `client_order_id`. When
//! the client mints it, a lost 202, a page reload, or a second tab replaying
//! the same request hits `db::write_ahead`'s
//! `ON CONFLICT (client_order_id) DO NOTHING` and gets back
//! `200 {"duplicate": true}` instead of placing a second live order. That
//! replay guarantee only exists if the **client** holds the key: a
//! server-minted id is a different id on every attempt, so a retry after a
//! lost response is a second real order (spec finding C2).
//!
//! **The accepted shape is narrow.** `core-api/src/submit/client_id.rs`
//! requires the literal prefix `capy-` followed by a UUID that round-trips
//! through `Uuid::hyphenated().to_string()` byte-for-byte, and is not nil.
//! Uppercase, braced (`{...}`), URN (`urn:uuid:...`) and unhyphenated forms
//! all parse as valid UUIDs and are all **rejected**, because they re-render
//! differently and the caller could never reproduce the exact string that
//! makes the duplicate branch fire. [`is_valid_client_order_id`] mirrors that
//! validator so a mismatch shows up as a failing unit test here rather than as
//! a `bad_client_order_id` 422 in front of an operator.
//!
//! **WASM.** `Uuid::new_v4()` needs a random source, and `uuid` supplies none
//! for `wasm32-unknown-unknown` unless a backend feature is enabled — see the
//! `uuid/js` entry in this crate's `web` feature. The build gate
//! (`cargo build -p web-ui --no-default-features --features web --target
//! wasm32-unknown-unknown`) is what proves this module works in the browser;
//! a passing native unit test does not.

use uuid::Uuid;

/// The prefix every capybara client order id carries. Must match
/// `core-api/src/submit/client_id.rs::PREFIX`.
pub const CLIENT_ORDER_ID_PREFIX: &str = "capy-";

/// Mint a fresh idempotency key.
///
/// Byte-identical in shape to core-api's own
/// `submit::order::new_client_order_id` (`format!("capy-{}", Uuid::new_v4())`).
/// Call this **once per distinct order intent** — see
/// `crate::order::state::review`, which is the only caller. Re-minting on
/// every edit is a hard requirement: core-api's duplicate branch echoes the
/// prior order for a reused key *without comparing request bodies*, so a key
/// reused across a changed order returns a success response describing a
/// different order while the new one is silently never placed.
pub fn new_client_order_id() -> String {
    format!("{}{}", CLIENT_ORDER_ID_PREFIX, Uuid::new_v4().hyphenated())
}

/// Whether `raw` is a shape `core-api/src/submit/client_id.rs::validate` would
/// accept. A mirror, not a re-derivation — if that function ever changes, this
/// one and its tests change with it.
pub fn is_valid_client_order_id(raw: &str) -> bool {
    let Some(uuid_part) = raw.strip_prefix(CLIENT_ORDER_ID_PREFIX) else {
        return false;
    };
    let Ok(parsed) = Uuid::parse_str(uuid_part) else {
        return false;
    };
    if parsed.is_nil() {
        return false;
    }
    // The round-trip check is the load-bearing one: it is what rejects the
    // uppercase/braced/URN/unhyphenated forms that parse fine but would not
    // replay to the same string.
    parsed.hyphenated().to_string() == uuid_part
}
```

Create `services/web-ui/src/order/mod.rs`:

```rust
//! The order ticket's pure core: everything the ticket decides, in plain
//! functions over plain data.
//!
//! No rsx, no signals, no I/O, no clock, no browser API — so the rules that
//! decide what an operator sees, what gets sent to the broker, and whether a
//! second click can place a second order are unit-tested rather than inferred
//! from a rendered page. Every module here compiles for
//! `wasm32-unknown-unknown`.
//!
//! - [`id`]: the client-minted `client_order_id` (the idempotency key).
//! - [`request`]: the `POST /orders` body, mirroring core-api's
//!   `risk::request::OrderRequest` field-for-field.
//! - [`geometry`]: the review panel's recomputed numbers, in `Decimal`.
//!   A **sibling** of `crates/promotion/src/geometry.rs`, never a parent —
//!   read that module's doc before touching either.
//! - [`ticket`]: the editable draft, its advisory validation, and the
//!   `time_in_force` derivation (spec finding I4).
//! - [`state`]: Editing → Reviewing → Submitting → Settled, the synchronous
//!   double-submit guard, and the response classifier.
//!
//! The screen that consumes all of it is `crate::components::order_ticket`,
//! mounted by `crate::screens::trading`.

pub mod id;
```

In `services/web-ui/src/lib.rs`, add the declaration between `pub mod csrf;` and `pub mod screens;`:

```rust
pub mod order;
```

The `order/mod.rs` doc above deliberately describes all five modules even
though only `id` exists yet — the list is written once rather than edited in
five separate commits. The `[`request`]`-style intra-doc links resolve as Tasks
2-5 land; unresolved ones are a `cargo doc` lint only and do not affect
`cargo build`, `cargo test`, or `cargo clippy`, none of which run rustdoc.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server order::id`
Expected: PASS, 6 tests.

- [ ] **Step 6: THE SPIKE — prove it builds for the browser**

This is the step the whole task exists for. Do not skip it, do not infer the result, and do not proceed to Task 2 until it exits 0.

Run: `rustup target add wasm32-unknown-unknown`
Expected: exit 0 (already-installed prints `component 'rust-std' for target ... is up to date`).

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

**If it fails with uuid's `compile_error!`** (`to use 'uuid' on 'wasm32-unknown-unknown', specify a source of randomness using one of the 'js', 'rng-getrandom', or 'rng-rand' features`), the `uuid/js` entry did not reach the dependency — re-check that it is inside the `web` feature list in `services/web-ui/Cargo.toml` and that the build command actually passes `--features web`.

**If it fails for any other reason, take the documented fallback below.** Do not invent a third approach, and do not move minting to the server.

- [ ] **Step 7: FALLBACK ONLY — browser-native `crypto.getRandomValues`**

**Skip this step entirely if Step 6 exited 0.** It is written out in full so that an implementer who needs it is not left designing under pressure.

This replaces `uuid`'s random source with the browser's own WebCrypto, which `web-ui` already has a precedent for reaching (`ws/socket.rs`, `screens/dashboard.rs:78`). `uuid` is still used for *parsing* in `is_valid_client_order_id`, which needs no randomness on any target.

First, revert the feature entry: remove `"uuid/js",` from the `web` feature list in `services/web-ui/Cargo.toml`, and add `"Crypto"` to `web-sys`'s feature list — replace:

```toml
web-sys = { version = "0.3", default-features = false, features = [
    "Window",
    "Location",
], optional = true }
```

with:

```toml
web-sys = { version = "0.3", default-features = false, features = [
    "Window",
    "Location",
    # order::id's fallback random source: crypto.getRandomValues. Browser
    # native, so it adds no new random-source dependency to the bundle.
    "Crypto",
], optional = true }
```

Then replace `new_client_order_id` in `services/web-ui/src/order/id.rs` with this `#[cfg]` pair — **same signature, both unconditionally compiled in their own build**, matching the seam convention used by `screens/trading.rs::use_live`:

```rust
/// Mint a fresh idempotency key. Browser build: 16 bytes from WebCrypto,
/// stamped with the RFC 4122 version-4 and variant bits and formatted as the
/// lowercase hyphenated form core-api requires.
#[cfg(feature = "web")]
pub fn new_client_order_id() -> String {
    let mut bytes = [0u8; 16];
    let filled = web_sys::window()
        .and_then(|w| w.crypto().ok())
        .map(|c| c.get_random_values_with_u8_array(&mut bytes).is_ok())
        .unwrap_or(false);
    // No WebCrypto means no idempotency key can be minted. Returning a
    // guessable or constant id would be far worse than failing: a colliding
    // key makes core-api's duplicate branch swallow a real, different order.
    // The caller (`order::state::review`) surfaces the empty string as a
    // refusal to review, so the operator is told rather than misled.
    if !filled {
        return String::new();
    }
    // RFC 4122: version 4 in the high nibble of byte 6, variant 10xx in the
    // two high bits of byte 8.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{}{}",
        CLIENT_ORDER_ID_PREFIX,
        uuid::Uuid::from_bytes(bytes).hyphenated()
    )
}

/// Mint a fresh idempotency key. Server/test build: `uuid`'s own v4, which is
/// backed by `getrandom` on every non-wasm target.
#[cfg(not(feature = "web"))]
pub fn new_client_order_id() -> String {
    format!("{}{}", CLIENT_ORDER_ID_PREFIX, Uuid::new_v4().hyphenated())
}
```

Add this test to the `tests` module (it pins the one behavior the fallback introduces):

```rust
    #[test]
    fn an_id_that_could_not_be_minted_is_empty_and_invalid() {
        // The fallback returns "" when WebCrypto is unavailable. Whatever
        // path produced it, an empty id must never validate — a caller that
        // treated "" as a usable key would send a request core-api rejects
        // with bad_client_order_id, or worse, collide with another "".
        assert!(!is_valid_client_order_id(""));
    }
```

Then re-run Step 6's build. **If it still fails, STOP and escalate.** Do not move minting to the server: that would silently destroy the replay guarantee this branch is built on, and the failure would only surface as a duplicated live order.

- [ ] **Step 8: Run the full web-ui suite on both targets**

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

- [ ] **Step 9: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Run each bare — never piped to `tail`/`head`/`echo`, which masks the exit code.

```bash
git add services/web-ui/Cargo.toml \
        services/web-ui/src/lib.rs \
        services/web-ui/src/order/mod.rs \
        services/web-ui/src/order/id.rs \
        Cargo.lock
git commit -m "feat(web-ui): client-minted client_order_id, proven in the WASM build

The order ticket's idempotency key must be minted by the CLIENT: a
server-minted id is a different id on every attempt, so a retry after a
lost 202 is a second real order (spec finding C2). That requires a random
source in the browser, and uuid declares getrandom only for non-wasm
targets -- its wasm32-unknown-unknown rng module is a hard compile_error
without one of js/rng-getrandom/rng-rand. The web feature now enables
uuid/js (WebCrypto via wasm-bindgen, no RUSTFLAGS needed), and the wasm
build gate is what proves it rather than a native unit test.

is_valid_client_order_id mirrors core-api/src/submit/client_id.rs so a
shape mismatch fails here instead of as a bad_client_order_id 422."
```

---

### Task 2: `order/request.rs` — the `POST /orders` wire mirror

The exact body core-api's `place` handler deserializes is
`services/core-api/src/risk/request.rs:27-82`. This is its client-side mirror.

Three things about it are not obvious and are all load-bearing:

1. **It does not derive `Default`.** The server's copy does, because the server
   constructs partial requests internally (`close_position` uses
   `..Default::default()`). A *defaulted order request* on the client is never
   meaningful — a request with an empty instrument, empty side, and no size is
   not a starting point, it is a bug that compiles. The editable starting point
   is `order::ticket::OrderDraft::blank`, which is a different type.

2. **Absent optional fields are OMITTED KEYS, never `null`.** In particular the
   stop-loss leg's `limit_price`: `build_alpaca_order`
   (`services/core-api/src/submit/order.rs:66-72`) omits that key rather than
   sending `null` when it is `None`, because a `null` there once crashed every
   plain-stop bracket (LESSONS §2, commit f60e356). Mirroring the omission
   exactly is what keeps a plain stop a plain stop.

3. **It carries no `strategy_id` and no bypass flags.** `strategy_id` is
   bot-runtime attribution; a manual ticket omits it and the server defaults it
   to `None`. `is_bracket_child` and `is_emergency` are
   `#[serde(default, skip_deserializing)]` server-side, so a wire body can
   never set them — there is nothing to mirror.

`client_order_id` is a plain `String` here, not an `Option<String>`: this
client always supplies one. The server's field is optional because
`close_position` and the admin flatten path pass `None`.

**Files:**
- Create: `services/web-ui/src/order/request.rs`
- Modify: `services/web-ui/src/order/mod.rs` (declare `pub mod request;`)
- Test: `services/web-ui/src/order/request.rs` (unit tests, same file)

**Interfaces:**
- Consumes: nothing from earlier tasks.
- Produces, used by Tasks 4, 5, 6 and 7:
  - `crate::order::request::TakeProfit { limit_price: String }`
  - `crate::order::request::StopLoss { stop_price: String, limit_price: Option<String> }`
  - `crate::order::request::OrderRequest { instrument_id: String, side: String, order_type: String, order_class: String, qty: Option<String>, notional: Option<String>, limit_price: Option<String>, stop_price: Option<String>, take_profit: Option<TakeProfit>, stop_loss: Option<StopLoss>, time_in_force: String, client_order_id: String }`
  - All three derive `Debug, Clone, PartialEq, Eq, Serialize, Deserialize`.

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/order/request.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn market_buy() -> OrderRequest {
        OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            order_class: String::new(),
            qty: Some("10".into()),
            notional: None,
            limit_price: None,
            stop_price: None,
            take_profit: None,
            stop_loss: None,
            time_in_force: "day".into(),
            client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
        }
    }

    #[test]
    fn a_simple_request_omits_every_absent_field_rather_than_sending_null() {
        let v = serde_json::to_value(market_buy()).unwrap();
        let obj = v.as_object().expect("an object");
        for absent in [
            "notional",
            "limit_price",
            "stop_price",
            "take_profit",
            "stop_loss",
            "order_class",
        ] {
            assert!(
                !obj.contains_key(absent),
                "{absent} must be omitted, not null: {v}"
            );
        }
        assert_eq!(obj.len(), 6, "exactly the six present fields: {v}");
    }

    #[test]
    fn money_and_size_are_strings_on_the_wire() {
        // CLAUDE.md principle #4. A JSON number here would be a float in
        // every consumer that parses it loosely.
        let v = serde_json::to_value(market_buy()).unwrap();
        assert_eq!(v["qty"], "10");
        assert!(v["qty"].is_string());
        assert_eq!(v["instrument_id"], "AAPL.US");
        assert_eq!(v["side"], "buy");
        assert_eq!(v["order_type"], "market");
        assert_eq!(v["time_in_force"], "day");
        assert_eq!(v["client_order_id"], "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427");
    }

    #[test]
    fn a_plain_stop_bracket_leg_omits_limit_price_it_never_sends_null() {
        // LESSONS f60e356: a null limit_price on the stop leg once crashed
        // every plain-stop bracket. core-api's build_alpaca_order omits the
        // key (submit/order.rs:66-72); this mirror must too, or the plain
        // stop stops being a plain stop the moment it reaches the broker.
        let mut req = market_buy();
        req.order_class = "bracket".into();
        req.take_profit = Some(TakeProfit {
            limit_price: "110".into(),
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "95".into(),
            limit_price: None,
        });

        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["order_class"], "bracket");
        assert_eq!(v["take_profit"]["limit_price"], "110");
        assert_eq!(v["stop_loss"]["stop_price"], "95");
        let leg = v["stop_loss"].as_object().expect("stop_loss object");
        assert!(
            !leg.contains_key("limit_price"),
            "plain stop must omit limit_price entirely: {v}"
        );
        assert_eq!(leg.len(), 1);
    }

    #[test]
    fn a_stop_limit_bracket_leg_does_carry_its_limit_price() {
        // The other half: when the operator DID ask for a stop-limit exit,
        // the key must be present. Omitting it would silently downgrade the
        // exit to a plain stop.
        let mut req = market_buy();
        req.order_class = "bracket".into();
        req.take_profit = Some(TakeProfit {
            limit_price: "110".into(),
        });
        req.stop_loss = Some(StopLoss {
            stop_price: "95".into(),
            limit_price: Some("94.50".into()),
        });

        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["stop_loss"]["limit_price"], "94.50");
    }

    #[test]
    fn a_notional_order_carries_notional_and_omits_qty() {
        let mut req = market_buy();
        req.qty = None;
        req.notional = Some("500".into());
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["notional"], "500");
        assert!(!v.as_object().unwrap().contains_key("qty"));
    }

    #[test]
    fn a_request_round_trips() {
        // The server function passes this type across the wire in BOTH
        // directions (browser -> web-ui server fn -> core-api), so it must
        // deserialize into exactly what was serialized.
        let mut req = market_buy();
        req.order_type = "stop_limit".into();
        req.limit_price = Some("101.25".into());
        req.stop_price = Some("101".into());
        let json = serde_json::to_string(&req).unwrap();
        let back: OrderRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server order::request`
Expected: FAIL — `cannot find type 'OrderRequest' in this scope` (and `TakeProfit`, `StopLoss`); the module is not declared.

- [ ] **Step 3: Write the module**

Prepend to `services/web-ui/src/order/request.rs`:

```rust
//! The `POST /orders` request body, mirroring core-api's
//! `risk::request::OrderRequest` (`services/core-api/src/risk/request.rs:27-82`)
//! field-for-field.
//!
//! **No `Default`.** The server's copy derives it because the server builds
//! partial requests internally (`close_position` uses `..Default::default()`).
//! A defaulted order request on the client is never meaningful — empty
//! instrument, empty side, no size — so it is not offered. The editable
//! starting point is [`crate::order::ticket::OrderDraft::blank`], a different
//! type with a different job.
//!
//! **Absent means omitted, never `null`.** Every optional field carries
//! `skip_serializing_if = "Option::is_none"`, and `order_class` is skipped when
//! empty. The load-bearing case is [`StopLoss::limit_price`]: core-api's
//! `submit::order::build_alpaca_order` (lines 66-72) omits that key rather than
//! sending `null` when the leg is a plain stop, because a `null` there once
//! crashed every plain-stop bracket (docs/legacy/LESSONS.md §2, f60e356).
//!
//! **Money is never a float** (CLAUDE.md principle #4): every price and size
//! below is a decimal string, carrying the operator's own digits verbatim.
//! Nothing in the ticket's display path — rounding, formatting, the `Decimal`
//! geometry recompute — ever writes back into these fields.
//!
//! Deliberately absent: `strategy_id` (bot-runtime attribution; a manual
//! ticket omits it and the server defaults it to `None`), and
//! `is_bracket_child` / `is_emergency`, which are `skip_deserializing`
//! server-side and can never be set from a wire body at all.

use serde::{Deserialize, Serialize};

/// A bracket take-profit leg: a `limit` order at the profit target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeProfit {
    pub limit_price: String,
}

/// A bracket stop-loss leg. `limit_price` is **optional**, and `None` is a
/// valid plain-stop leg that must serialize as an *absent key* — see the
/// module doc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopLoss {
    pub stop_price: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
}

/// A proposed order. Exactly one of `qty` / `notional` is set — the server
/// rejects both and neither with `BadSize` (`risk/validate.rs:104-117`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRequest {
    pub instrument_id: String,
    /// `"buy"` or `"sell"`.
    pub side: String,
    /// `"market"`, `"limit"`, `"stop"`, or `"stop_limit"`.
    pub order_type: String,
    /// `""` (simple) or `"bracket"`. The ticket does not offer `oto`, `oco`,
    /// or `otoco` — see the plan's settled decision 8.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub order_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notional: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit: Option<TakeProfit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_loss: Option<StopLoss>,
    /// The **derived** time in force, not the operator's raw choice (spec
    /// finding I4). `submit::order::build_alpaca_order` coerces crypto to
    /// `"gtc"` on the way to Alpaca but stores the pre-mapping value in
    /// `order_submissions.request`, so sending the derived value is what makes
    /// the audit echo match what the broker was actually told. See
    /// [`crate::order::ticket::derive_time_in_force`].
    pub time_in_force: String,
    /// The client-minted idempotency key. A plain `String`, not an `Option`:
    /// this client always supplies one. (The server's field is optional
    /// because `close_position` and the admin flatten path pass `None`.)
    pub client_order_id: String,
}
```

Add to `services/web-ui/src/order/mod.rs`, after `pub mod id;`:

```rust
pub mod request;
```

Nothing else changes in that file. Its module doc, written in Task 1, already
describes all five modules — the doc list was written whole so it does not have
to be edited five times; only the `pub mod` declarations are added as each
module lands.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server order::request`
Expected: PASS, 6 tests.

- [ ] **Step 5: Build both targets**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 6: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

```bash
git add services/web-ui/src/order/request.rs \
        services/web-ui/src/order/mod.rs
git commit -m "feat(web-ui): POST /orders wire mirror for the order ticket

Mirrors core-api's risk::request::OrderRequest field-for-field. Three
deliberate differences: no Default derive (a defaulted order request is
never meaningful on the client -- the editable starting point is
OrderDraft), client_order_id is a required String because this client
always mints one, and there is no strategy_id or bypass flag to mirror.

Absent optionals serialize as OMITTED KEYS, never null. The load-bearing
case is the stop-loss leg's limit_price: build_alpaca_order omits it for a
plain stop because a null there once crashed every plain-stop bracket
(LESSONS f60e356)."
```

---

### Task 3: `order/geometry.rs` — the recomputed review numbers, in `Decimal`

The legacy lesson this module exists for: **never trust model-stated or
operator-stated numbers — recompute every derived metric and gate on the
recomputed value.** The review panel must not simply echo back what the
operator typed; it must show risk per unit, reward per unit, the risk/reward
ratio, an estimated notional, and a worst-case loss that were all *derived* from
the prices in the request.

**This module is a SIBLING of `crates/promotion/src/geometry.rs`, never a
parent, and the two must never be "unified".** That module recomputes
`risk_reward = take_profit_pct / stop_loss_pct` from a strategy spec's
**percentages**, and its load-bearing test
`short_and_long_specs_recompute_identically` (lines 407-415) proves a long and a
short with identical percentages produce **byte-identical** metrics — because a
percentage move is direction-free (a 4% stop is a 4% stop either way). This
module recomputes from **absolute prices**, where direction genuinely matters:
entry 100 / take-profit 110 / stop 95 is a sane long and an inverted short. The
server's own side-aware inversion check (`risk/validate.rs:215-242`, `buy`
requires `take_profit > stop_loss`, `sell` requires `take_profit < stop_loss`)
is the proof that absolute-price geometry is not side-symmetric. Unifying the
two would either break the promotion gate's symmetry invariant or put the wrong
sign on the ticket's risk/reward. A test in this file pins the asymmetry as the
mirror image of promotion's symmetry test.

`contracts::ws::OrderSide` is reused rather than redefined — it already exists,
is WASM-safe, has no `Unknown` variant, and parses both wire vocabularies.

**Files:**
- Create: `services/web-ui/src/order/geometry.rs`
- Modify: `services/web-ui/src/order/mod.rs` (declare `pub mod geometry;`)
- Test: `services/web-ui/src/order/geometry.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `contracts::ws::OrderSide` (already in the tree from Branch 2), `rust_decimal::Decimal`.
- Produces, used by Task 5 and rendered by Task 7:
  - `crate::order::geometry::parse_money(raw: &str) -> Option<Decimal>`
  - `crate::order::geometry::BracketPrices { entry: Decimal, take_profit: Decimal, stop_loss: Decimal }`
  - `crate::order::geometry::RecomputedGeometry { risk_per_unit: Decimal, reward_per_unit: Decimal, risk_reward: Option<Decimal>, inverted: bool }`
  - `crate::order::geometry::recompute(side: OrderSide, p: &BracketPrices) -> RecomputedGeometry`
  - `crate::order::geometry::max_loss(risk_per_unit: Decimal, qty: Decimal) -> Decimal`
  - `crate::order::geometry::estimated_notional(qty: Decimal, reference: Decimal) -> Decimal`

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/order/geometry.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// web-ui does not depend on `rust_decimal_macros`, so there is no `dec!`.
    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).expect("a decimal")
    }

    fn long_prices() -> BracketPrices {
        BracketPrices {
            entry: d("100"),
            take_profit: d("110"),
            stop_loss: d("95"),
        }
    }

    #[test]
    fn a_long_bracket_recomputes_risk_reward_and_ratio() {
        let g = recompute(OrderSide::Buy, &long_prices());
        assert_eq!(g.risk_per_unit, d("5"));
        assert_eq!(g.reward_per_unit, d("10"));
        assert_eq!(g.risk_reward, Some(d("2")));
        assert!(!g.inverted);
    }

    #[test]
    fn a_short_bracket_recomputes_the_mirror_image() {
        // The same shape, flipped: entry 100, target BELOW at 90, stop ABOVE
        // at 105.
        let g = recompute(
            OrderSide::Sell,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("90"),
                stop_loss: d("105"),
            },
        );
        assert_eq!(g.risk_per_unit, d("5"));
        assert_eq!(g.reward_per_unit, d("10"));
        assert_eq!(g.risk_reward, Some(d("2")));
        assert!(!g.inverted);
    }

    #[test]
    fn identical_absolute_prices_do_not_recompute_identically_for_a_long_and_a_short() {
        // THE SIBLING TEST. crates/promotion/src/geometry.rs has the exact
        // opposite invariant: `short_and_long_specs_recompute_identically`
        // proves a long and a short with the same PERCENTAGES produce
        // byte-identical metrics, because a percentage move is direction-free.
        // Absolute prices are not. If someone ever "unifies" these two
        // modules, this assertion is what fails first — and it is failing on
        // purpose.
        let p = long_prices();
        let as_long = recompute(OrderSide::Buy, &p);
        let as_short = recompute(OrderSide::Sell, &p);
        assert_ne!(as_long, as_short);
        // Concretely: the same triple is a sane long and an inverted short.
        assert!(!as_long.inverted);
        assert!(as_short.inverted);
        assert_eq!(as_short.risk_per_unit, d("-5"));
        assert_eq!(as_short.reward_per_unit, d("-10"));
    }

    #[test]
    fn inverted_geometry_is_flagged_per_side_matching_the_servers_rule() {
        // core-api risk/validate.rs:215-242 — buy requires take_profit >
        // stop_loss, sell requires take_profit < stop_loss. Equality counts
        // as inverted on both sides there, so it does here.
        let inverted_long = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("90"),
                stop_loss: d("95"),
            },
        );
        assert!(inverted_long.inverted);

        let equal_legs = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("95"),
                stop_loss: d("95"),
            },
        );
        assert!(equal_legs.inverted);

        let inverted_short = recompute(
            OrderSide::Sell,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("110"),
                stop_loss: d("105"),
            },
        );
        assert!(inverted_short.inverted);
    }

    #[test]
    fn a_zero_width_stop_yields_no_ratio_instead_of_panicking() {
        // Decimal division by zero PANICS. A stop at the entry price is a
        // thing an operator can type, and a panic on a render path takes the
        // whole screen down mid-order.
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("110"),
                stop_loss: d("100"),
            },
        );
        assert_eq!(g.risk_per_unit, d("0"));
        assert_eq!(g.risk_reward, None);
    }

    #[test]
    fn a_negative_risk_yields_no_ratio_rather_than_a_misleading_one() {
        // Stop on the wrong side of entry. A ratio computed from a negative
        // risk would render as a negative number an operator might read as
        // "small risk". Better to show nothing and let `inverted` and the raw
        // per-unit numbers speak.
        let g = recompute(
            OrderSide::Buy,
            &BracketPrices {
                entry: d("100"),
                take_profit: d("110"),
                stop_loss: d("105"),
            },
        );
        assert_eq!(g.risk_per_unit, d("-5"));
        assert_eq!(g.risk_reward, None);
    }

    #[test]
    fn max_loss_and_estimated_notional_scale_by_quantity() {
        assert_eq!(max_loss(d("5"), d("10")), d("50"));
        assert_eq!(max_loss(d("0.5"), d("0.001")), d("0.0005"));
        assert_eq!(estimated_notional(d("10"), d("100.26")), d("1002.60"));
    }

    #[test]
    fn parse_money_matches_the_servers_parser() {
        // core-api risk/validate.rs:25-33 uses Decimal::from_str with no
        // trimming and no exactness check. Being STRICTER here would reject
        // values the server accepts -- a false reject, which blocks a
        // legitimate trade.
        assert_eq!(parse_money("100"), Some(d("100")));
        assert_eq!(parse_money("0.00010000"), Some(d("0.00010000")));
        assert_eq!(parse_money("-3"), Some(d("-3")));
        assert_eq!(parse_money("0"), Some(d("0")));
        assert_eq!(parse_money(""), None);
        assert_eq!(parse_money("abc"), None);
        assert_eq!(parse_money("1,000"), None);
        // No trimming: the caller trims once, at the point the string is
        // built, so validation and the wire see the same bytes.
        assert_eq!(parse_money(" 100"), None);
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server order::geometry`
Expected: FAIL — `cannot find function 'recompute' in this scope`, `cannot find type 'BracketPrices' in this scope`; the module is not declared.

- [ ] **Step 3: Write the module**

Prepend to `services/web-ui/src/order/geometry.rs`:

```rust
//! The order ticket's recomputed review numbers.
//!
//! The legacy lesson (docs/legacy/LESSONS.md): **never trust stated numbers.**
//! The review panel does not echo what the operator typed — it shows risk per
//! unit, reward per unit, a risk/reward ratio, an estimated notional, and a
//! worst-case loss recomputed here from the prices that are actually about to
//! be sent.
//!
//! # This module is a SIBLING of `crates/promotion/src/geometry.rs`, not a child
//!
//! Do not unify them. They share a principle (recompute, never trust) and
//! nothing else:
//!
//! - `promotion::geometry` recomputes from a strategy spec's **percentages**
//!   (`Exit.stop_loss_pct`, `Exit.take_profit_pct`), and is **deliberately
//!   side-symmetric**: its test `short_and_long_specs_recompute_identically`
//!   proves a long and a short with identical percentages produce
//!   byte-identical metrics, because a percentage move is direction-free.
//! - This module recomputes from **absolute prices** (`limit_price`,
//!   `take_profit.limit_price`, `stop_loss.stop_price`), where direction is
//!   everything: entry 100 / target 110 / stop 95 is a sane long and an
//!   inverted short. core-api's own side-aware check
//!   (`risk/validate.rs:215-242`) is the server-side proof.
//!
//! Merging them would either break the promotion gate's symmetry invariant or
//! put the wrong sign on the ticket's risk/reward. The test
//! `identical_absolute_prices_do_not_recompute_identically_for_a_long_and_a_short`
//! below is the guard rail, and it fails on purpose.
//!
//! # Money
//!
//! Every value here is a `rust_decimal::Decimal`, never an `f64` (CLAUDE.md
//! principle #4). These decimals exist **only to be displayed**: nothing
//! computed in this module is ever written back into
//! [`crate::order::request::OrderRequest`], which carries the operator's own
//! digits verbatim.

use std::str::FromStr;

use contracts::ws::OrderSide;
use rust_decimal::Decimal;

/// Parse a money string exactly the way core-api's risk engine does
/// (`risk/validate.rs::money_str`, lines 25-33): plain `Decimal::from_str`,
/// no trimming, no exactness check.
///
/// Matching the server's parser is a correctness requirement, not tidiness. A
/// stricter parser here (say `from_str_exact`, which errors past 28 decimal
/// places instead of rounding) would reject values the server accepts, and a
/// client that blocks a legitimate order is worse than one that lets a bad
/// order cost a round trip.
///
/// Whitespace is *not* trimmed here. The caller trims once, where the string
/// destined for the wire is built ([`crate::order::ticket::to_request`]), so
/// validation and the wire always see the same bytes.
pub fn parse_money(raw: &str) -> Option<Decimal> {
    Decimal::from_str(raw).ok()
}

/// The three absolute prices a bracket's geometry is computed from.
///
/// `entry` is the price the operator can actually name: the limit price for a
/// `limit`/`stop_limit` order, or the stop price for a `stop`. A `market`
/// order has no such price, so it has no geometry — see
/// [`crate::order::state::review`], which produces `None` rather than
/// inventing a reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BracketPrices {
    pub entry: Decimal,
    pub take_profit: Decimal,
    pub stop_loss: Decimal,
}

/// Review numbers derived from [`BracketPrices`]. Every field is
/// direction-dependent; see the module doc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecomputedGeometry {
    /// Distance from entry to the stop, **signed in the direction of the
    /// trade**. Negative means the stop is on the wrong side of the entry,
    /// which is shown rather than hidden.
    pub risk_per_unit: Decimal,
    /// Distance from entry to the target, signed the same way.
    pub reward_per_unit: Decimal,
    /// `reward / risk`, or `None` when risk is zero or negative. `None` is
    /// deliberate: `Decimal` division by zero panics, and a ratio computed
    /// from a negative risk renders as a negative number an operator could
    /// misread as "small risk".
    pub risk_reward: Option<Decimal>,
    /// True when the legs are on the wrong sides for this direction. Mirrors
    /// core-api's `bracket_legs` check exactly, including treating equal legs
    /// as inverted: `buy` needs `take_profit > stop_loss`, `sell` needs
    /// `take_profit < stop_loss`.
    pub inverted: bool,
}

/// Recompute a bracket's geometry for one side.
pub fn recompute(side: OrderSide, p: &BracketPrices) -> RecomputedGeometry {
    let (risk_per_unit, reward_per_unit) = match side {
        OrderSide::Buy => (p.entry - p.stop_loss, p.take_profit - p.entry),
        OrderSide::Sell => (p.stop_loss - p.entry, p.entry - p.take_profit),
    };
    let inverted = match side {
        OrderSide::Buy => p.take_profit <= p.stop_loss,
        OrderSide::Sell => p.take_profit >= p.stop_loss,
    };
    let risk_reward = if risk_per_unit > Decimal::ZERO {
        reward_per_unit.checked_div(risk_per_unit)
    } else {
        None
    };
    RecomputedGeometry {
        risk_per_unit,
        reward_per_unit,
        risk_reward,
        inverted,
    }
}

/// Worst case at the stop, for the whole position. Signed the same way
/// [`RecomputedGeometry::risk_per_unit`] is.
pub fn max_loss(risk_per_unit: Decimal, qty: Decimal) -> Decimal {
    risk_per_unit * qty
}

/// `qty * reference_price`. Advisory only: the server estimates notional the
/// same way (`risk/validate.rs::size_limits`) but with a richer reference-price
/// precedence that includes the live quote mid, which the browser does not
/// have. A number shown here can therefore differ from the one the server's
/// size caps are applied to, and it is labelled "estimated" in the UI for
/// exactly that reason.
pub fn estimated_notional(qty: Decimal, reference: Decimal) -> Decimal {
    qty * reference
}
```

Add to `services/web-ui/src/order/mod.rs`, after `pub mod id;`:

```rust
pub mod geometry;
```

(Keep the declarations alphabetical: `geometry`, `id`, `request`.)

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server order::geometry`
Expected: PASS, 8 tests.

- [ ] **Step 5: Build both targets**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 6: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

```bash
git add services/web-ui/src/order/geometry.rs \
        services/web-ui/src/order/mod.rs
git commit -m "feat(web-ui): recomputed order-ticket geometry in Decimal

Never trust stated numbers (LESSONS): the review panel shows risk per
unit, reward per unit, R:R, estimated notional and max loss recomputed
from the prices about to be sent, not echoed back from the form.

This is a SIBLING of crates/promotion/src/geometry.rs, never a parent, and
the module doc says so. That one recomputes side-symmetric PERCENTAGES and
proves it with short_and_long_specs_recompute_identically; this one
recomputes direction-dependent ABSOLUTE prices, and pins the opposite
invariant with a test asserting a long and a short do NOT agree on the
same triple. Unifying them would break one or the other.

Division by zero panics on Decimal, so a zero-width or wrong-side stop
yields no ratio rather than taking the screen down mid-order."
```

---

### Task 4: `order/ticket.rs` — the draft, its advisory validation, and the derived `time_in_force`

Three jobs in one module because they are one concern: what the operator is
editing, whether it looks sendable, and what will actually be sent.

**The instrument list comes from the registry, not from a hand-maintained
const.** `contracts::registry::Registry::load_default()` parses an
`include_str!`-embedded copy of `contracts/registry/instruments.yaml` — no
filesystem, no network, pure parsing, and `crates/contracts` is already a
`default-features = false` dependency of web-ui precisely so it works in the
browser. That gives the ticket all **5** instruments (`AAPL.US`, `SPY.US`,
`SOXL.US`, `BTC-USD.X`, `ETH-USD.X`) plus each one's `asset_class`, which the
time-in-force derivation needs. Note that `screens/dashboard.rs:31`'s
`INSTRUMENTS` const is a hand-maintained 3-instrument subset used for the
websocket subscribe list; the ticket deliberately does **not** use it.

**`time_in_force` is DERIVED, not merely validated (spec finding I4).**
`risk/validate.rs:95-100` checks only that it is non-empty.
`submit/order.rs:33-38` then silently rewrites it to `"gtc"` for any crypto
instrument on the way to Alpaca — and the value stored in
`order_submissions.request` is the **pre-mapping** one, so the coercion is
invisible in the audit trail too. Reviewing "BTC-USD.X market DAY" and then
having a GTC order rest overnight is exactly the *never trust stated numbers*
failure. So: the derivation happens here, the review panel shows the effective
value with an explicit note, **and the request body carries the derived value**
so the DB echo tells the truth as well.

**Validation is advisory and must never reject what the server would accept.**
It mirrors `well_formed` (`risk/validate.rs:74-170`) and `bracket_legs`
(`:175-243`) and **nothing else**. `marketability`, `freshness`, `size_limits`
and `shortability` all depend on server-only state — the live quote, the market
calendar, `max_quote_age_ns`, `ctx.limits`, the broker's shortable flag — and
are deliberately not mirrored. Order classes are restricted to `""` and
`"bracket"` (settled decision 8), which removes the one case where mirroring
would have made the client stricter than the server.

**Files:**
- Create: `services/web-ui/src/order/ticket.rs`
- Modify: `services/web-ui/src/order/mod.rs` (declare `pub mod ticket;`)
- Test: `services/web-ui/src/order/ticket.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `crate::order::request::{OrderRequest, StopLoss, TakeProfit}` (Task 2), `crate::order::geometry::parse_money` (Task 3), `contracts::registry::{AssetClass, Registry}`.
- Produces, used by Tasks 5 and 7:
  - `crate::order::ticket::InstrumentChoice { id: String, asset_class: AssetClass }`
  - `crate::order::ticket::instrument_choices() -> Vec<InstrumentChoice>`
  - `crate::order::ticket::SizeMode` (enum `Qty` / `Notional`, `Copy`)
  - `crate::order::ticket::OrderDraft { instrument_id, side, order_type, bracket, size_mode, size, limit_price, stop_price, take_profit_price, stop_loss_price, stop_loss_limit_price, requested_tif }`
  - `crate::order::ticket::OrderDraft::blank(instrument_id: &str) -> OrderDraft`
  - `crate::order::ticket::DraftIssue { field: &'static str, message: String }`
  - `crate::order::ticket::validate_draft(d: &OrderDraft, choices: &[InstrumentChoice]) -> Vec<DraftIssue>`
  - `crate::order::ticket::DerivedTif { effective: String, coerced_from: Option<String> }`
  - `crate::order::ticket::derive_time_in_force(asset_class: AssetClass, requested: &str) -> DerivedTif`
  - `crate::order::ticket::to_request(d: &OrderDraft, tif: &DerivedTif, client_order_id: String) -> OrderRequest`
  - `crate::order::ticket::{ORDER_TYPES, SIDES, TIME_IN_FORCES}` (`&[&str]`, for the form's `<select>`s)

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/order/ticket.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn choices() -> Vec<InstrumentChoice> {
        instrument_choices()
    }

    fn equity_market_buy() -> OrderDraft {
        OrderDraft {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            bracket: false,
            size_mode: SizeMode::Qty,
            size: "10".into(),
            limit_price: String::new(),
            stop_price: String::new(),
            take_profit_price: String::new(),
            stop_loss_price: String::new(),
            stop_loss_limit_price: String::new(),
            requested_tif: "day".into(),
        }
    }

    #[test]
    fn the_instrument_list_is_the_registry_not_a_hardcoded_subset() {
        // screens/dashboard.rs's INSTRUMENTS const is a hand-maintained
        // 3-of-5 subset for the websocket subscribe list. The ticket must
        // offer everything core-api will accept, and must know each one's
        // asset class for the time-in-force derivation.
        let c = choices();
        assert_eq!(c.len(), 5, "{c:?}");
        let ids: Vec<&str> = c.iter().map(|i| i.id.as_str()).collect();
        assert!(ids.contains(&"AAPL.US"));
        assert!(ids.contains(&"SPY.US"));
        assert!(ids.contains(&"SOXL.US"));
        assert!(ids.contains(&"BTC-USD.X"));
        assert!(ids.contains(&"ETH-USD.X"));
        let btc = c.iter().find(|i| i.id == "BTC-USD.X").expect("BTC");
        assert_eq!(btc.asset_class, AssetClass::Crypto);
        let aapl = c.iter().find(|i| i.id == "AAPL.US").expect("AAPL");
        assert_eq!(aapl.asset_class, AssetClass::UsEquity);
    }

    #[test]
    fn crypto_time_in_force_is_derived_to_gtc_and_the_coercion_is_reported() {
        // Spec finding I4. submit/order.rs:33-38 rewrites this silently on
        // the way to Alpaca. The ticket must be able to SAY so.
        let t = derive_time_in_force(AssetClass::Crypto, "day");
        assert_eq!(t.effective, "gtc");
        assert_eq!(t.coerced_from.as_deref(), Some("day"));
    }

    #[test]
    fn crypto_gtc_is_not_reported_as_a_coercion() {
        let t = derive_time_in_force(AssetClass::Crypto, "gtc");
        assert_eq!(t.effective, "gtc");
        assert_eq!(t.coerced_from, None);
    }

    #[test]
    fn equity_time_in_force_passes_through_untouched() {
        for requested in ["day", "gtc"] {
            let t = derive_time_in_force(AssetClass::UsEquity, requested);
            assert_eq!(t.effective, requested);
            assert_eq!(t.coerced_from, None);
        }
    }

    #[test]
    fn a_valid_market_draft_produces_no_issues() {
        assert_eq!(validate_draft(&equity_market_buy(), &choices()), vec![]);
    }

    #[test]
    fn to_request_carries_the_derived_time_in_force_not_the_requested_one() {
        // So order_submissions.request echoes what the broker was actually
        // told, closing the audit gap finding I4 names.
        let mut d = equity_market_buy();
        d.instrument_id = "BTC-USD.X".into();
        d.size = "0.001".into();
        d.requested_tif = "day".into();
        let tif = derive_time_in_force(AssetClass::Crypto, &d.requested_tif);
        let req = to_request(&d, &tif, "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into());
        assert_eq!(req.time_in_force, "gtc");
    }

    #[test]
    fn to_request_trims_whitespace_and_otherwise_sends_the_operators_digits_verbatim() {
        // Trimming is normalization of an input field, not rounding of money.
        // It happens ONCE, here, so validation and the wire see identical
        // bytes -- the server does not trim (risk/validate.rs::money_str), so
        // an untrimmed value would validate here and be rejected there.
        let mut d = equity_market_buy();
        d.size = "  0.00010000  ".into();
        let tif = derive_time_in_force(AssetClass::UsEquity, "day");
        let req = to_request(&d, &tif, "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into());
        assert_eq!(req.qty.as_deref(), Some("0.00010000"));
    }

    #[test]
    fn to_request_sends_only_the_price_fields_the_order_type_uses() {
        let mut d = equity_market_buy();
        d.order_type = "limit".into();
        d.limit_price = "100".into();
        // Left over in the form from a previous order-type selection; it must
        // not reach the wire, where a stray unparseable value would be a
        // Malformed violation on an otherwise fine order.
        d.stop_price = "junk".into();
        let tif = derive_time_in_force(AssetClass::UsEquity, "day");
        let req = to_request(&d, &tif, "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into());
        assert_eq!(req.limit_price.as_deref(), Some("100"));
        assert_eq!(req.stop_price, None);
    }

    #[test]
    fn a_notional_draft_sends_notional_and_no_qty() {
        let mut d = equity_market_buy();
        d.size_mode = SizeMode::Notional;
        d.size = "500".into();
        let tif = derive_time_in_force(AssetClass::UsEquity, "day");
        let req = to_request(&d, &tif, "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into());
        assert_eq!(req.notional.as_deref(), Some("500"));
        assert_eq!(req.qty, None);
    }

    #[test]
    fn a_bracket_draft_sends_both_legs_and_omits_an_absent_stop_limit() {
        let mut d = equity_market_buy();
        d.order_type = "limit".into();
        d.limit_price = "100".into();
        d.bracket = true;
        d.take_profit_price = "110".into();
        d.stop_loss_price = "95".into();
        let tif = derive_time_in_force(AssetClass::UsEquity, "day");
        let req = to_request(&d, &tif, "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into());
        assert_eq!(req.order_class, "bracket");
        assert_eq!(
            req.take_profit,
            Some(TakeProfit {
                limit_price: "110".into()
            })
        );
        assert_eq!(
            req.stop_loss,
            Some(StopLoss {
                stop_price: "95".into(),
                limit_price: None,
            })
        );
    }

    #[test]
    fn a_non_bracket_draft_sends_no_order_class_and_no_legs() {
        let mut d = equity_market_buy();
        // Values left in the bracket fields from a toggled-off bracket must
        // not leak onto the wire.
        d.take_profit_price = "110".into();
        d.stop_loss_price = "95".into();
        let tif = derive_time_in_force(AssetClass::UsEquity, "day");
        let req = to_request(&d, &tif, "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into());
        assert_eq!(req.order_class, "");
        assert_eq!(req.take_profit, None);
        assert_eq!(req.stop_loss, None);
    }

    #[test]
    fn validation_flags_every_problem_at_once_never_just_the_first() {
        // The server is not fail-fast (risk/validate.rs::evaluate) and
        // neither is this: an operator fixing one field at a time, one round
        // trip at a time, is how a fat-finger survives to the broker.
        let mut d = equity_market_buy();
        d.instrument_id = "NOPE.US".into();
        d.side = "long".into();
        d.size = String::new();
        let issues = validate_draft(&d, &choices());
        assert!(issues.len() >= 3, "{issues:?}");
        assert!(issues.iter().any(|i| i.field == "instrument_id"));
        assert!(issues.iter().any(|i| i.field == "side"));
        assert!(issues.iter().any(|i| i.field == "size"));
    }

    /// One row of the directional table below: a draft, and whether core-api's
    /// SHAPE validators (`well_formed` + `bracket_legs`) would reject it.
    struct Case {
        name: &'static str,
        draft: OrderDraft,
        server_rejects: bool,
    }

    fn directional_cases() -> Vec<Case> {
        let base = equity_market_buy();
        let with = |f: &dyn Fn(&mut OrderDraft)| {
            let mut d = base.clone();
            f(&mut d);
            d
        };
        vec![
            Case {
                name: "plain equity market buy",
                draft: base.clone(),
                server_rejects: false,
            },
            Case {
                name: "crypto market buy, fractional qty",
                draft: with(&|d| {
                    d.instrument_id = "BTC-USD.X".into();
                    d.size = "0.001".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "notional buy",
                draft: with(&|d| {
                    d.size_mode = SizeMode::Notional;
                    d.size = "500".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "sell (shortability is server-only state, shape is fine)",
                draft: with(&|d| d.side = "sell".into()),
                server_rejects: false,
            },
            Case {
                name: "limit order with a price",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "stop_limit with both prices",
                draft: with(&|d| {
                    d.order_type = "stop_limit".into();
                    d.limit_price = "101".into();
                    d.stop_price = "100".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "sane long bracket",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                    d.stop_loss_price = "95".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "sane long bracket with a stop-limit exit",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                    d.stop_loss_price = "95".into();
                    d.stop_loss_limit_price = "94.5".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "sane short bracket",
                draft: with(&|d| {
                    d.side = "sell".into();
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "90".into();
                    d.stop_loss_price = "105".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "many decimal places (server's from_str rounds, it does not reject)",
                draft: with(&|d| d.size = "0.000000000000000000000000000001".into()),
                server_rejects: false,
            },
            // --- cases the server DOES reject on shape ---
            Case {
                name: "unknown instrument",
                draft: with(&|d| d.instrument_id = "NOPE.US".into()),
                server_rejects: true,
            },
            Case {
                name: "bad side",
                draft: with(&|d| d.side = "long".into()),
                server_rejects: true,
            },
            Case {
                name: "bad order type",
                draft: with(&|d| d.order_type = "trailing_stop".into()),
                server_rejects: true,
            },
            Case {
                name: "no size at all",
                draft: with(&|d| d.size = String::new()),
                server_rejects: true,
            },
            Case {
                name: "zero size",
                draft: with(&|d| d.size = "0".into()),
                server_rejects: true,
            },
            Case {
                name: "negative size",
                draft: with(&|d| d.size = "-1".into()),
                server_rejects: true,
            },
            Case {
                name: "unparseable size",
                draft: with(&|d| d.size = "ten".into()),
                server_rejects: true,
            },
            Case {
                name: "limit order with no limit price",
                draft: with(&|d| d.order_type = "limit".into()),
                server_rejects: true,
            },
            Case {
                name: "stop order with no stop price",
                draft: with(&|d| d.order_type = "stop".into()),
                server_rejects: true,
            },
            Case {
                name: "stop_limit missing both prices",
                draft: with(&|d| d.order_type = "stop_limit".into()),
                server_rejects: true,
            },
            Case {
                name: "limit price present but not positive",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "0".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "bracket with no take profit",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.stop_loss_price = "95".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "bracket with no stop loss",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "bracket stop-limit leg present but not positive",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                    d.stop_loss_price = "95".into();
                    d.stop_loss_limit_price = "-1".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "inverted long bracket",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "90".into();
                    d.stop_loss_price = "95".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "inverted short bracket",
                draft: with(&|d| {
                    d.side = "sell".into();
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                    d.stop_loss_price = "105".into();
                }),
                server_rejects: true,
            },
        ]
    }

    #[test]
    fn client_validation_never_rejects_what_the_server_would_accept() {
        // THE DIRECTIONAL RULE. Client validation is advisory. A false accept
        // costs one round trip; a false reject blocks a legitimate trade with
        // no way around it, which is worse. So: client_rejects => the server
        // would have rejected too.
        //
        // `server_rejects` is transcribed from risk/validate.rs's well_formed
        // (:74-170) and bracket_legs (:175-243) -- the only two validators
        // whose inputs the browser has. marketability, freshness, size_limits
        // and shortability all depend on server-only state and are NOT
        // mirrored, so the server may additionally reject a case marked
        // false; that direction is allowed and is not what this asserts.
        let choices = choices();
        for case in directional_cases() {
            let issues = validate_draft(&case.draft, &choices);
            if !issues.is_empty() {
                assert!(
                    case.server_rejects,
                    "client rejected a draft the server accepts ({}): {issues:?}",
                    case.name
                );
            }
        }
    }

    #[test]
    fn client_validation_catches_every_shape_error_the_server_would() {
        // The complement. Not a safety requirement -- a missed one only costs
        // a round trip -- but if this drifts, the ticket has stopped being
        // useful and the operator finds out from a 422 instead of from the
        // form.
        let choices = choices();
        for case in directional_cases() {
            if case.server_rejects {
                assert!(
                    !validate_draft(&case.draft, &choices).is_empty(),
                    "client accepted a draft the server rejects ({})",
                    case.name
                );
            }
        }
    }

    #[test]
    fn a_blank_draft_is_editable_not_sendable() {
        // OrderRequest deliberately has no Default; OrderDraft deliberately
        // has a blank. The blank must not validate -- it has no size.
        let d = OrderDraft::blank("AAPL.US");
        assert_eq!(d.instrument_id, "AAPL.US");
        assert_eq!(d.side, "buy");
        assert_eq!(d.order_type, "market");
        assert!(!d.bracket);
        assert!(!validate_draft(&d, &choices()).is_empty());
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server order::ticket`
Expected: FAIL — `cannot find type 'OrderDraft' in this scope`, `cannot find function 'validate_draft' in this scope`; the module is not declared.

- [ ] **Step 3: Write the module**

Prepend to `services/web-ui/src/order/ticket.rs`:

```rust
//! The editable order draft, its advisory validation, and the derived
//! `time_in_force`.
//!
//! # Validation is advisory, and never stricter than the server
//!
//! [`validate_draft`] mirrors exactly two of core-api's validators —
//! `well_formed` (`risk/validate.rs:74-170`) and `bracket_legs` (`:175-243`) —
//! because those are the only two whose inputs the browser has. It
//! deliberately does **not** mirror `marketability`, `freshness`,
//! `size_limits`, or `shortability`: those need the live quote, the market
//! calendar, `max_quote_age_ns`, `ctx.limits`, and the broker's shortable
//! flag, none of which exist client-side. The server stays authoritative.
//!
//! The direction of the guarantee matters. A false **accept** here costs one
//! round trip. A false **reject** blocks a legitimate trade with no way
//! around it. So this module may be more permissive than the server and must
//! never be less. The test
//! `client_validation_never_rejects_what_the_server_would_accept` asserts it
//! against a table transcribed from the server's own rules.
//!
//! Order classes are restricted to `""` and `"bracket"`. `oco`/`otoco` are
//! simply not offered, and `oto` is excluded specifically because the server's
//! `is_bracket_class` (`:49-51`) leaves `oto` legs *unvalidated* — mirroring
//! them would make this module stricter than the server, the one thing it may
//! not be.
//!
//! # `time_in_force` is derived, not just validated (spec finding I4)
//!
//! `risk/validate.rs:95-100` only checks that it is non-empty.
//! `submit/order.rs:33-38` then rewrites it to `"gtc"` for any crypto
//! instrument on the way to Alpaca, **silently**, and stores the pre-mapping
//! value in `order_submissions.request` — so the coercion is invisible in the
//! audit trail as well as on screen. [`derive_time_in_force`] computes the
//! effective value and reports the coercion, the review panel shows it, and
//! [`to_request`] puts the derived value on the wire so the DB echo matches
//! what the broker was actually told.
//!
//! # Money
//!
//! Every price and size is carried as the operator's own string. The only
//! transformation is `trim()`, applied once in [`to_request`] — whitespace
//! normalization of an input field, never rounding. Validation runs on the
//! same trimmed strings [`to_request`] emits, so the client and the server
//! parse identical bytes (the server does not trim: `risk/validate.rs:25-33`).

use contracts::registry::{AssetClass, Registry};
use rust_decimal::Decimal;

use crate::order::geometry::parse_money;
use crate::order::request::{OrderRequest, StopLoss, TakeProfit};

/// The sides `risk/validate.rs::well_formed` accepts.
pub const SIDES: &[&str] = &["buy", "sell"];
/// The order types `risk/validate.rs::ORDER_TYPES` accepts.
pub const ORDER_TYPES: &[&str] = &["market", "limit", "stop", "stop_limit"];
/// The time-in-force values the ticket offers. The server checks presence
/// only; Alpaca is the authority on which are legal for a given order, and
/// crypto is coerced to `gtc` regardless — see [`derive_time_in_force`].
pub const TIME_IN_FORCES: &[&str] = &["day", "gtc"];

/// One selectable instrument, with the asset class the TIF derivation needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstrumentChoice {
    pub id: String,
    pub asset_class: AssetClass,
}

/// Every instrument core-api will accept, from the registry embedded in
/// `crates/contracts` at build time.
///
/// No I/O: `Registry::load_default` parses an `include_str!`-embedded copy of
/// `contracts/registry/instruments.yaml`, which is why this works in the
/// browser. Sorted by id so the `<select>` order is stable across renders.
///
/// An empty result means the embedded registry failed to parse, which CI
/// (`just contracts`) makes impossible in practice. It degrades to "no
/// instrument is selectable", so [`validate_draft`] reports an unknown
/// instrument and the ticket refuses to review — never to a silently
/// unvalidated instrument id.
///
/// **Deploy skew** is the one real risk: this list is baked into the WASM
/// bundle, so a web-ui and a core-api built from different commits can
/// disagree about which instruments exist. That is operational, not
/// structural, and it fails safe — a stale bundle offers an instrument
/// core-api rejects with `unknown_instrument`.
pub fn instrument_choices() -> Vec<InstrumentChoice> {
    let Ok(registry) = Registry::load_default() else {
        return Vec::new();
    };
    let mut out: Vec<InstrumentChoice> = registry
        .iter()
        .map(|i| InstrumentChoice {
            id: i.id.clone(),
            asset_class: i.asset_class,
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Whether the size field means a share/coin quantity or a dollar amount.
/// `risk/validate.rs` requires exactly one of `qty`/`notional`, so this is a
/// mode rather than two independent fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeMode {
    Qty,
    Notional,
}

/// What the operator is editing.
///
/// Every field is a `String` because every field is a text input or a select
/// value; parsing happens in [`validate_draft`] and nowhere else. There is
/// **no `client_order_id` here on purpose** — the idempotency key is minted at
/// the Editing → Reviewing transition ([`crate::order::state::review`]) and
/// lives only inside the `ReviewedOrder` snapshot, so an edit cannot carry a
/// stale key forward. See the plan's settled decision 2 and the `HAZARD`
/// comment at `core-api/src/submit/http.rs:392-406`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderDraft {
    pub instrument_id: String,
    pub side: String,
    pub order_type: String,
    /// True for `order_class: "bracket"`. The ticket offers no other class.
    pub bracket: bool,
    pub size_mode: SizeMode,
    pub size: String,
    pub limit_price: String,
    pub stop_price: String,
    pub take_profit_price: String,
    pub stop_loss_price: String,
    /// Optional. Empty means a **plain stop** exit, which is valid and must
    /// never become a `null` on the wire (LESSONS f60e356).
    pub stop_loss_limit_price: String,
    /// What the operator asked for. What will actually be sent is
    /// [`derive_time_in_force`]'s output.
    pub requested_tif: String,
}

impl OrderDraft {
    /// An empty, editable starting point. Deliberately not a `Default` impl on
    /// [`OrderRequest`]: a defaulted *request* is never meaningful, but a
    /// blank *draft* is exactly what an operator starts from. It has no size,
    /// so it does not validate.
    pub fn blank(instrument_id: &str) -> OrderDraft {
        OrderDraft {
            instrument_id: instrument_id.to_string(),
            side: "buy".into(),
            order_type: "market".into(),
            bracket: false,
            size_mode: SizeMode::Qty,
            size: String::new(),
            limit_price: String::new(),
            stop_price: String::new(),
            take_profit_price: String::new(),
            stop_loss_price: String::new(),
            stop_loss_limit_price: String::new(),
            requested_tif: "day".into(),
        }
    }
}

/// One advisory problem with a draft. `field` names the input to attach it to;
/// `message` is shown as a text node, never as HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftIssue {
    pub field: &'static str,
    pub message: String,
}

fn issue(field: &'static str, message: impl Into<String>) -> DraftIssue {
    DraftIssue {
        field,
        message: message.into(),
    }
}

/// A positive decimal, parsed exactly as the server parses it.
fn positive(raw: &str) -> Option<Decimal> {
    parse_money(raw).filter(|d| *d > Decimal::ZERO)
}

/// The effective `time_in_force` and, when they differ, the value the operator
/// asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedTif {
    /// What will actually be sent, and what Alpaca will actually apply.
    pub effective: String,
    /// `Some(requested)` when the effective value is not what was asked for.
    /// The review panel must say so — see spec finding I4.
    pub coerced_from: Option<String>,
}

/// Derive the time in force core-api will actually use.
///
/// `submit::order::build_alpaca_order` (`submit/order.rs:33-38`):
///
/// ```text
/// // Crypto is always GTC regardless of what the caller asked for.
/// let tif = if inst.asset_class == AssetClass::Crypto { "gtc" } else { req.time_in_force.as_str() };
/// ```
///
/// Pinned server-side by `crypto_uses_slashed_symbol_and_forces_gtc`
/// (`submit/order.rs:98-108`), which sends `"day"` for a crypto order and
/// asserts the mapped Alpaca body carries `"gtc"`.
pub fn derive_time_in_force(asset_class: AssetClass, requested: &str) -> DerivedTif {
    let requested = requested.trim();
    match asset_class {
        AssetClass::Crypto => DerivedTif {
            effective: "gtc".into(),
            coerced_from: if requested == "gtc" {
                None
            } else {
                Some(requested.to_string())
            },
        },
        AssetClass::UsEquity => DerivedTif {
            effective: requested.to_string(),
            coerced_from: None,
        },
    }
}

/// Every advisory problem with a draft — all of them, never just the first.
/// The server is not fail-fast either (`risk/validate.rs::evaluate` collects
/// into one `Vec`), and an operator fixing one field per round trip is how a
/// fat-finger survives long enough to reach the broker.
///
/// Validates exactly the strings [`to_request`] will emit, so a draft that
/// passes here and a request that reaches core-api are parsing identical bytes.
pub fn validate_draft(d: &OrderDraft, choices: &[InstrumentChoice]) -> Vec<DraftIssue> {
    let mut out = Vec::new();

    let instrument_id = d.instrument_id.trim();
    let choice = choices.iter().find(|c| c.id == instrument_id);
    if choice.is_none() {
        out.push(issue(
            "instrument_id",
            format!("unknown instrument {instrument_id:?}"),
        ));
    }

    let side = d.side.trim();
    if !SIDES.contains(&side) {
        out.push(issue("side", format!("side must be buy or sell, got {side:?}")));
    }

    let order_type = d.order_type.trim();
    if !ORDER_TYPES.contains(&order_type) {
        out.push(issue(
            "order_type",
            format!("unknown order type {order_type:?}"),
        ));
    }

    // Presence only, matching `well_formed`. The effective value is what gets
    // checked, because that is what gets sent.
    if let Some(c) = choice {
        if derive_time_in_force(c.asset_class, &d.requested_tif)
            .effective
            .is_empty()
        {
            out.push(issue("requested_tif", "time in force is required"));
        }
    }

    let size = d.size.trim();
    let size_label = match d.size_mode {
        SizeMode::Qty => "quantity",
        SizeMode::Notional => "notional",
    };
    if size.is_empty() {
        out.push(issue("size", format!("{size_label} is required")));
    } else if positive(size).is_none() {
        out.push(issue(
            "size",
            format!("{size_label} must be a positive decimal"),
        ));
    }

    let limit_price = d.limit_price.trim();
    let stop_price = d.stop_price.trim();
    let wants_limit = matches!(order_type, "limit" | "stop_limit");
    let wants_stop = matches!(order_type, "stop" | "stop_limit");
    if wants_limit {
        if limit_price.is_empty() {
            out.push(issue(
                "limit_price",
                format!("{order_type} order requires a limit price"),
            ));
        } else if positive(limit_price).is_none() {
            out.push(issue(
                "limit_price",
                "limit price must be a positive decimal",
            ));
        }
    }
    if wants_stop {
        if stop_price.is_empty() {
            out.push(issue(
                "stop_price",
                format!("{order_type} order requires a stop price"),
            ));
        } else if positive(stop_price).is_none() {
            out.push(issue("stop_price", "stop price must be a positive decimal"));
        }
    }

    if d.bracket {
        let tp = d.take_profit_price.trim();
        let sl = d.stop_loss_price.trim();
        let sl_limit = d.stop_loss_limit_price.trim();
        let tp_value = positive(tp);
        let sl_value = positive(sl);
        if tp.is_empty() {
            out.push(issue(
                "take_profit_price",
                "a bracket requires a take-profit price",
            ));
        } else if tp_value.is_none() {
            out.push(issue(
                "take_profit_price",
                "take-profit price must be a positive decimal",
            ));
        }
        if sl.is_empty() {
            out.push(issue(
                "stop_loss_price",
                "a bracket requires a stop-loss price",
            ));
        } else if sl_value.is_none() {
            out.push(issue(
                "stop_loss_price",
                "stop-loss price must be a positive decimal",
            ));
        }
        // Optional: absent is a valid PLAIN STOP exit and is never an error
        // (LESSONS f60e356). Only a present-and-not-positive value is.
        if !sl_limit.is_empty() && positive(sl_limit).is_none() {
            out.push(issue(
                "stop_loss_limit_price",
                "stop-loss limit price, when given, must be a positive decimal",
            ));
        }
        // Side-aware geometry, mirroring `bracket_legs` (:215-242): only when
        // both legs parse positive and the side is one this build knows, so a
        // malformed side is not reported twice.
        if let (Some(target), Some(stop)) = (tp_value, sl_value) {
            let inverted = match side {
                "buy" => target <= stop,
                "sell" => target >= stop,
                _ => false,
            };
            if inverted {
                out.push(issue(
                    "take_profit_price",
                    format!(
                        "{side} bracket geometry inverted: take-profit {target} vs stop-loss {stop}"
                    ),
                ));
            }
        }
    }

    out
}

/// Build the request body from a draft.
///
/// Trims every value once, here, so validation and the wire see identical
/// bytes. Emits only the price fields the order type actually uses, so a value
/// left behind by a since-changed order type cannot reach core-api and turn an
/// otherwise fine order into a `Malformed` rejection. Carries the **derived**
/// time in force (spec finding I4).
pub fn to_request(d: &OrderDraft, tif: &DerivedTif, client_order_id: String) -> OrderRequest {
    let size = d.size.trim().to_string();
    let order_type = d.order_type.trim().to_string();
    let some_if_present = |s: &str| {
        let t = s.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    };

    let (qty, notional) = match d.size_mode {
        SizeMode::Qty => (some_if_present(&size), None),
        SizeMode::Notional => (None, some_if_present(&size)),
    };

    let limit_price = if matches!(order_type.as_str(), "limit" | "stop_limit") {
        some_if_present(&d.limit_price)
    } else {
        None
    };
    let stop_price = if matches!(order_type.as_str(), "stop" | "stop_limit") {
        some_if_present(&d.stop_price)
    } else {
        None
    };

    let (order_class, take_profit, stop_loss) = if d.bracket {
        (
            "bracket".to_string(),
            some_if_present(&d.take_profit_price).map(|limit_price| TakeProfit { limit_price }),
            some_if_present(&d.stop_loss_price).map(|stop_price| StopLoss {
                stop_price,
                limit_price: some_if_present(&d.stop_loss_limit_price),
            }),
        )
    } else {
        (String::new(), None, None)
    };

    OrderRequest {
        instrument_id: d.instrument_id.trim().to_string(),
        side: d.side.trim().to_string(),
        order_type,
        order_class,
        qty,
        notional,
        limit_price,
        stop_price,
        take_profit,
        stop_loss,
        time_in_force: tif.effective.clone(),
        client_order_id,
    }
}
```

Add to `services/web-ui/src/order/mod.rs`, keeping the declarations alphabetical:

```rust
pub mod ticket;
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server order::ticket`
Expected: PASS, 16 tests.

- [ ] **Step 5: Build both targets**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0. This is the first task that pulls `contracts::registry` into the WASM bundle; if `serde_yaml` were not WASM-safe, this is where it would surface.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 6: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

```bash
git add services/web-ui/src/order/ticket.rs \
        services/web-ui/src/order/mod.rs
git commit -m "feat(web-ui): order draft, advisory validation, derived time-in-force

time_in_force is DERIVED, not just validated (finding I4). risk/validate.rs
checks presence only and submit/order.rs then silently coerces crypto to
gtc on the way to Alpaca, storing the PRE-mapping value in
order_submissions.request -- so the coercion is invisible both on screen
and in the audit trail. derive_time_in_force computes the effective value
and reports the coercion, and to_request puts the derived value on the
wire so the DB echo matches what the broker was told.

Validation mirrors well_formed and bracket_legs and nothing else:
marketability/freshness/size_limits/shortability all need server-only
state. It may be more permissive than the server and must never be less --
a false accept costs a round trip, a false reject blocks a real trade -- so
a table test transcribed from the server's rules asserts
client_rejects => server_rejects. oto/oco/otoco are not offered, which
removes the one case where mirroring would have made the client stricter.

The instrument list comes from the embedded registry (all 5), not from
dashboard.rs's hand-maintained 3-instrument subscribe const."
```

---

### Task 5: `order/state.rs` — the phase machine, the remint rule, the double-submit guard, and the response classifier

The safety core of the branch. Four things live here, and they are one module
because they are one invariant: *one intent produces at most one live order.*

1. **[`review`] is the only place a `client_order_id` is minted.** The draft
   never holds one. Every Editing → Reviewing transition mints a fresh key, so
   an edit cannot carry a stale key forward — which matters because
   `submit/http.rs:392-406`'s duplicate branch echoes the prior order for a
   reused key **without comparing request bodies**, so a key reused across a
   changed order returns a 200 describing a *different* order while the new one
   is never placed.

2. **[`begin_submit`] is the synchronous double-submit guard.** It is a
   read-and-set on the phase: it moves `Reviewing → Submitting` and hands back
   the snapshot, or returns `None`. The caller runs it as the first statement of
   the click handler, **before any `.await` or `spawn`**. A `disabled:`
   attribute alone is not enough — it only takes effect after a re-render, so
   two clicks in one animation frame both see an enabled button.

3. **The reviewed order is a snapshot by value.** `begin_submit` returns the
   `ReviewedOrder` stored *in the phase*, not anything read from the live draft.
   Combined with disabling the inputs while reviewing, that is what makes
   "the operator confirmed exactly what they saw" true rather than hoped for.

4. **[`classify_place_response`] turns core-api's five response shapes into one
   typed outcome**, so no render path parses JSON and no internal error detail
   can leak to the browser.

The one sanctioned id reuse is a **byte-identical retry**: `begin_submit` also
transitions out of a `Settled` phase whose outcome is `Failed` or `Unreachable`,
reusing the same `ReviewedOrder` and therefore the same key. That is exactly the
case core-api's duplicate branch exists for — a 502 from `place_order` marks the
submission `failed` but the order **may** have reached Alpaca, so resending the
identical key is the only safe retry.

**Files:**
- Create: `services/web-ui/src/order/state.rs`
- Modify: `services/web-ui/src/order/mod.rs` (declare `pub mod state;`)
- Test: `services/web-ui/src/order/state.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `crate::order::id::new_client_order_id` (Task 1), `crate::order::request::OrderRequest` (Task 2), `crate::order::geometry::{BracketPrices, RecomputedGeometry, estimated_notional, max_loss, parse_money, recompute}` (Task 3), `crate::order::ticket::{DerivedTif, DraftIssue, InstrumentChoice, OrderDraft, derive_time_in_force, to_request, validate_draft}` (Task 4), `contracts::registry::AssetClass`, `contracts::ws::OrderSide`.
- Produces, used by Tasks 6, 7 and 8:
  - `crate::order::state::ReviewedOrder { request: OrderRequest, tif: DerivedTif, asset_class: AssetClass, geometry: Option<RecomputedGeometry>, estimated_notional: Option<Decimal>, max_loss: Option<Decimal> }`
  - `crate::order::state::review(d: &OrderDraft, choices: &[InstrumentChoice]) -> Result<ReviewedOrder, Vec<DraftIssue>>`
  - `crate::order::state::TicketPhase` (`Editing` / `Reviewing(ReviewedOrder)` / `Submitting(ReviewedOrder)` / `Settled { reviewed, outcome }`)
  - `crate::order::state::begin_submit(phase: &mut TicketPhase) -> Option<ReviewedOrder>`
  - `crate::order::state::settle(phase: &mut TicketPhase, outcome: SubmitOutcome)`
  - `crate::order::state::back_to_edit(phase: &mut TicketPhase)`
  - `crate::order::state::Violation { code: String, message: String }`
  - `crate::order::state::SubmitOutcome` (see the enum below) with `is_success()` and `is_same_id_retryable()`
  - `crate::order::state::classify_place_response(status: u16, body: &str) -> SubmitOutcome`

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/order/state.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::ticket::{instrument_choices, SizeMode};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).expect("a decimal")
    }

    fn bracket_draft() -> OrderDraft {
        OrderDraft {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            bracket: true,
            size_mode: SizeMode::Qty,
            size: "10".into(),
            limit_price: "100".into(),
            stop_price: String::new(),
            take_profit_price: "110".into(),
            stop_loss_price: "95".into(),
            stop_loss_limit_price: String::new(),
            requested_tif: "day".into(),
        }
    }

    fn reviewed() -> ReviewedOrder {
        review(&bracket_draft(), &instrument_choices()).expect("a valid draft")
    }

    #[test]
    fn reviewing_mints_a_valid_client_order_id() {
        let r = reviewed();
        assert!(
            crate::order::id::is_valid_client_order_id(&r.request.client_order_id),
            "{}",
            r.request.client_order_id
        );
    }

    #[test]
    fn reviewing_the_same_draft_twice_mints_two_different_ids() {
        // THE REMINT RULE (plan settled decision 2). core-api's duplicate
        // branch (submit/http.rs:392-406) echoes the PRIOR order for a reused
        // key WITHOUT comparing request bodies, so a key reused across a
        // changed order returns a 200 describing a different order while the
        // new one is silently never placed. The draft holds no id at all, so
        // every review is a fresh key by construction -- including a review of
        // a draft that happens to be unchanged.
        let a = reviewed();
        let b = reviewed();
        assert_ne!(a.request.client_order_id, b.request.client_order_id);
    }

    #[test]
    fn an_invalid_draft_does_not_review_and_returns_every_issue() {
        let mut draft = bracket_draft();
        draft.size = String::new();
        draft.take_profit_price = "90".into(); // inverted for a long
        let issues = review(&draft, &instrument_choices()).expect_err("must not review");
        assert!(issues.len() >= 2, "{issues:?}");
    }

    #[test]
    fn a_reviewed_order_recomputes_its_geometry_rather_than_echoing_the_form() {
        let r = reviewed();
        let g = r.geometry.expect("bracket geometry");
        assert_eq!(g.risk_per_unit, d("5"));
        assert_eq!(g.reward_per_unit, d("10"));
        assert_eq!(g.risk_reward, Some(d("2")));
        assert!(!g.inverted);
        assert_eq!(r.max_loss, Some(d("50")));
        assert_eq!(r.estimated_notional, Some(d("1000")));
    }

    #[test]
    fn a_market_order_has_no_geometry_rather_than_an_invented_reference_price() {
        // A market order names no price. Inventing one -- a last trade, a
        // quote the browser does not have -- would put a number on the review
        // panel that no rule derived.
        let mut draft = bracket_draft();
        draft.order_type = "market".into();
        draft.limit_price = String::new();
        draft.bracket = false;
        draft.take_profit_price = String::new();
        draft.stop_loss_price = String::new();
        let r = review(&draft, &instrument_choices()).expect("valid");
        assert_eq!(r.geometry, None);
        assert_eq!(r.estimated_notional, None);
        assert_eq!(r.max_loss, None);
    }

    #[test]
    fn a_reviewed_crypto_order_carries_and_reports_the_gtc_coercion() {
        // Spec finding I4, end to end through the review snapshot.
        let mut draft = bracket_draft();
        draft.instrument_id = "BTC-USD.X".into();
        draft.size = "0.001".into();
        draft.requested_tif = "day".into();
        let r = review(&draft, &instrument_choices()).expect("valid");
        assert_eq!(r.asset_class, AssetClass::Crypto);
        assert_eq!(r.tif.effective, "gtc");
        assert_eq!(r.tif.coerced_from.as_deref(), Some("day"));
        assert_eq!(r.request.time_in_force, "gtc");
    }

    #[test]
    fn the_double_submit_guard_lets_exactly_one_click_through() {
        // THE GUARD. Two clicks in one animation frame both see an enabled
        // button, because `disabled:` only takes effect after a re-render.
        // This is a synchronous read-and-set, so the second call observes the
        // first one's write and gets nothing.
        let mut phase = TicketPhase::Reviewing(reviewed());
        let first = begin_submit(&mut phase);
        let second = begin_submit(&mut phase);
        assert!(first.is_some());
        assert!(second.is_none(), "a second click must place nothing");
        assert!(matches!(phase, TicketPhase::Submitting(_)));
    }

    #[test]
    fn the_guard_hands_back_the_snapshot_from_the_phase_not_a_live_draft() {
        let r = reviewed();
        let key = r.request.client_order_id.clone();
        let mut phase = TicketPhase::Reviewing(r);
        let taken = begin_submit(&mut phase).expect("the snapshot");
        assert_eq!(taken.request.client_order_id, key);
    }

    #[test]
    fn nothing_can_be_submitted_from_editing() {
        let mut phase = TicketPhase::Editing;
        assert!(begin_submit(&mut phase).is_none());
        assert!(matches!(phase, TicketPhase::Editing));
    }

    #[test]
    fn a_failed_submission_may_be_retried_with_the_identical_key() {
        // The ONE sanctioned id reuse. A 502 from place_order marks the
        // submission failed but the order MAY have reached Alpaca
        // (submit/http.rs:475-479), so resending the identical key is the only
        // safe retry: core-api's ON CONFLICT dedup turns it into a 200
        // duplicate instead of a second live order.
        let r = reviewed();
        let key = r.request.client_order_id.clone();
        let mut phase = TicketPhase::Settled {
            reviewed: r,
            outcome: SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
        };
        let retried = begin_submit(&mut phase).expect("retryable");
        assert_eq!(
            retried.request.client_order_id, key,
            "a retry MUST reuse the key, or the duplicate branch cannot fire"
        );
        assert!(matches!(phase, TicketPhase::Submitting(_)));
    }

    #[test]
    fn a_rejected_or_placed_submission_is_not_retryable() {
        // Retrying a rejection with the same key would hit the duplicate
        // branch and return the OLD rejection, hiding whatever the operator
        // actually just asked for. Retrying a success would be worse.
        for outcome in [
            SubmitOutcome::Rejected {
                client_order_id: Some("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into()),
                violations: vec![Violation {
                    code: "bad_size".into(),
                    message: "qty must be a positive decimal".into(),
                }],
            },
            SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            },
            SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "submitted".into(),
                broker_order_id: Some("b-1".into()),
            },
            SubmitOutcome::SessionExpired,
            SubmitOutcome::Forbidden,
            SubmitOutcome::Unavailable,
        ] {
            let mut phase = TicketPhase::Settled {
                reviewed: reviewed(),
                outcome: outcome.clone(),
            };
            assert!(
                begin_submit(&mut phase).is_none(),
                "must not be retryable: {outcome:?}"
            );
        }
    }

    #[test]
    fn settling_only_applies_to_a_submission_in_flight() {
        let mut phase = TicketPhase::Submitting(reviewed());
        settle(
            &mut phase,
            SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            },
        );
        assert!(matches!(phase, TicketPhase::Settled { .. }));

        // A late response arriving after the operator left the phase must not
        // resurrect an outcome panel over a fresh draft.
        let mut editing = TicketPhase::Editing;
        settle(&mut editing, SubmitOutcome::Unreachable);
        assert!(matches!(editing, TicketPhase::Editing));
    }

    #[test]
    fn going_back_to_edit_discards_the_reviewed_snapshot_and_its_key() {
        let mut phase = TicketPhase::Reviewing(reviewed());
        back_to_edit(&mut phase);
        assert!(matches!(phase, TicketPhase::Editing));
    }

    #[test]
    fn a_202_is_placed() {
        let o = classify_place_response(
            202,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","broker_order_id":"b-1","status":"submitted"}"#,
        );
        assert_eq!(
            o,
            SubmitOutcome::Placed {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                broker_order_id: "b-1".into(),
            }
        );
        assert!(o.is_success());
    }

    #[test]
    fn a_200_duplicate_is_success_not_an_error() {
        // core-api returns 200 {"duplicate": true} when the write-ahead
        // ON CONFLICT fires -- i.e. this exact request was already submitted
        // and NO second order was placed. That is the idempotency key working
        // as designed. Every consumer treats it as success.
        let o = classify_place_response(
            200,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","status":"submitted","broker_order_id":"b-1","duplicate":true}"#,
        );
        assert_eq!(
            o,
            SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "submitted".into(),
                broker_order_id: Some("b-1".into()),
            }
        );
        assert!(o.is_success());
    }

    #[test]
    fn a_duplicate_preserves_the_prior_status_verbatim_including_a_bad_one() {
        // The duplicate body's `status` is the PRIOR submission's status, and
        // it can be "rejected" or "failed". The REQUEST succeeded (nothing was
        // double-placed) but the prior ORDER may not have, and the operator
        // has to be able to see which. broker_order_id is null when the prior
        // attempt never reached the broker.
        let o = classify_place_response(
            200,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","status":"rejected","broker_order_id":null,"duplicate":true}"#,
        );
        assert_eq!(
            o,
            SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "rejected".into(),
                broker_order_id: None,
            }
        );
    }

    #[test]
    fn a_422_carries_every_violation_never_just_the_first() {
        // risk/validate.rs::evaluate is not fail-fast; submit_order echoes the
        // FULL array (http.rs:451-453) and
        // multiple_violations_are_all_reported pins a 3-violation reject.
        let o = classify_place_response(
            422,
            r#"{"client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427","status":"rejected","violations":[
                {"code":"bad_size","message":"qty must be a positive decimal"},
                {"code":"missing_price","message":"limit order requires limit_price"},
                {"code":"bad_bracket_leg","message":"bracket requires stop_loss.stop_price"}]}"#,
        );
        match o {
            SubmitOutcome::Rejected {
                client_order_id,
                violations,
            } => {
                assert_eq!(
                    client_order_id.as_deref(),
                    Some("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427")
                );
                assert_eq!(violations.len(), 3);
                assert_eq!(violations[0].code, "bad_size");
                assert_eq!(violations[2].message, "bracket requires stop_loss.stop_price");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    #[test]
    fn a_malformed_client_order_id_is_its_own_outcome_not_a_risk_rejection() {
        // submit/http.rs:315-326 is a SEPARATE branch, before write-ahead
        // runs, with client_order_id null and the literal code
        // bad_client_order_id (which is not a ViolationCode variant). It means
        // this client's own minting is broken -- a bug to escalate, not an
        // order to fix.
        let o = classify_place_response(
            422,
            r#"{"client_order_id":null,"status":"rejected","violations":[{"code":"bad_client_order_id","message":"client_order_id must start with `capy-`"}]}"#,
        );
        assert_eq!(
            o,
            SubmitOutcome::BadClientOrderId {
                message: "client_order_id must start with `capy-`".into()
            }
        );
        assert!(!o.is_success());
        assert!(!o.is_same_id_retryable());
    }

    #[test]
    fn transport_and_auth_failures_map_to_distinct_outcomes() {
        assert_eq!(classify_place_response(401, ""), SubmitOutcome::SessionExpired);
        assert_eq!(classify_place_response(403, ""), SubmitOutcome::Forbidden);
        assert_eq!(classify_place_response(404, ""), SubmitOutcome::Unavailable);
        assert_eq!(
            classify_place_response(409, r#"{"error":"nothing closeable"}"#),
            SubmitOutcome::Refused {
                code: "conflict".into()
            }
        );
        assert_eq!(
            classify_place_response(400, r#"{"error":"map: no alpaca venue"}"#),
            SubmitOutcome::Refused {
                code: "bad_request".into()
            }
        );
    }

    #[test]
    fn a_5xx_is_failed_and_retryable_with_the_same_key() {
        // A 502 marks the submission failed server-side but the order MAY
        // have reached Alpaca. Same-key retry is the only safe response.
        let o = classify_place_response(502, r#"{"error":"place_order: timeout"}"#);
        assert_eq!(
            o,
            SubmitOutcome::Failed {
                code: "bad_gateway".into()
            }
        );
        assert!(o.is_same_id_retryable());
        assert!(classify_place_response(500, "").is_same_id_retryable());
    }

    #[test]
    fn no_internal_error_detail_ever_reaches_the_outcome() {
        // The generic core-api envelope embeds internal state: "map:
        // {MapError}", "write_ahead: ...", "place_order: ...". Those can name
        // hosts, symbols, and driver errors. Only a fixed code crosses.
        for (status, body) in [
            (400, r#"{"error":"map: unknown venue for CORE-API-INTERNAL"}"#),
            (500, r#"{"error":"write_ahead: pool timed out at 10.0.0.5:5432"}"#),
            (502, r#"{"error":"place_order: https://paper-api.example/v2/orders 429"}"#),
        ] {
            let rendered = format!("{:?}", classify_place_response(status, body));
            assert!(!rendered.contains("CORE-API-INTERNAL"), "{rendered}");
            assert!(!rendered.contains("10.0.0.5"), "{rendered}");
            assert!(!rendered.contains("paper-api.example"), "{rendered}");
        }
    }

    #[test]
    fn an_unreadable_body_never_downgrades_an_acceptance_to_a_failure() {
        // A 202 IS an acceptance whether or not we could parse the ids out of
        // it. Reporting it as a failure would invite a retry the operator does
        // not need -- harmless with the idempotency key, but a lie on screen.
        let o = classify_place_response(202, "not json at all");
        assert!(matches!(o, SubmitOutcome::Placed { .. }));
        assert!(o.is_success());
    }

    #[test]
    fn an_unparseable_422_still_reports_a_rejection_rather_than_nothing() {
        let o = classify_place_response(422, "not json at all");
        match o {
            SubmitOutcome::Rejected { violations, .. } => assert_eq!(violations.len(), 1),
            other => panic!("expected Rejected, got {other:?}"),
        }
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server order::state`
Expected: FAIL — `cannot find type 'TicketPhase' in this scope`, `cannot find function 'begin_submit' in this scope`; the module is not declared.

- [ ] **Step 3: Write the module**

Prepend to `services/web-ui/src/order/state.rs`:

```rust
//! The ticket's phase machine, the double-submit guard, and the classifier
//! that turns core-api's responses into one typed outcome.
//!
//! Everything here exists to make one sentence true: **one operator intent
//! produces at most one live order.**
//!
//! # The remint rule
//!
//! [`review`] is the only place a `client_order_id` is minted, and
//! [`crate::order::ticket::OrderDraft`] holds none — so every Editing →
//! Reviewing transition produces a fresh key and no edit can carry a stale one
//! forward. That is not tidiness. `core-api/src/submit/http.rs:392-406` carries
//! a `HAZARD` comment on the `WriteAhead::Duplicate` arm: it echoes the prior
//! row stored for a key **without verifying the replayed request matches it**,
//! so a client that reuses a key across a *changed* order gets a 200 describing
//! the earlier order while its new order is silently never placed. A key may be
//! reused for exactly one thing: a byte-identical retry — see
//! [`SubmitOutcome::is_same_id_retryable`].
//!
//! # The double-submit guard
//!
//! [`begin_submit`] is a **synchronous read-and-set**. Callers run it as the
//! first statement of the confirm handler, before any `.await` or `spawn`. A
//! `disabled:` attribute is not a guard: it only takes effect after a
//! re-render, so two clicks landing in one animation frame both see an enabled
//! button. Dioxus 0.7.9 polls an async event handler once synchronously
//! (`now_or_never`), so only work in that first slice is guaranteed to have
//! happened before a second click can be processed.
//!
//! [`begin_submit`] also returns the [`ReviewedOrder`] **stored in the phase**
//! — never anything re-read from the live draft. Together with disabling every
//! input while reviewing, that is what makes "the operator confirmed exactly
//! what they saw" a property of the code rather than a hope.
//!
//! # Outcomes
//!
//! [`classify_place_response`] is the single place a core-api response body is
//! parsed. Two rules it enforces:
//!
//! - **`200 {"duplicate": true}` is SUCCESS.** It means the write-ahead's
//!   `ON CONFLICT (client_order_id) DO NOTHING` fired: this exact request was
//!   already submitted and **no second order was placed**. That is the
//!   idempotency key doing its job. (The body's `status` field is the *prior*
//!   submission's status and can be `rejected` or `failed`; it is preserved
//!   verbatim so the operator can see which, but the *request* still succeeded.)
//! - **No internal detail crosses.** core-api's generic `{"error": ...}`
//!   envelope embeds server state (`"map: {MapError}"`, `"write_ahead: ..."`,
//!   `"place_order: ..."`) that can name hosts, DSNs and vendor URLs. Only a
//!   fixed code reaches the browser. Violation `message` strings are the
//!   exception and are deliberate: they are operator-facing risk explanations,
//!   rendered as text nodes.

// NOTE: no `use std::str::FromStr;` here. Nothing in this module parses a
// decimal directly — `geometry::parse_money` does it — and an import used only
// by the test module would trip `unused_imports` under `-D warnings` in the
// non-test build. The test module imports it for its own `d()` helper.

use contracts::registry::AssetClass;
use contracts::ws::OrderSide;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::order::geometry::{
    estimated_notional, max_loss, parse_money, recompute, BracketPrices, RecomputedGeometry,
};
use crate::order::id::new_client_order_id;
use crate::order::request::OrderRequest;
use crate::order::ticket::{
    derive_time_in_force, to_request, validate_draft, DerivedTif, DraftIssue, InstrumentChoice,
    OrderDraft,
};

/// A frozen, reviewed order: exactly what will be sent, plus the numbers the
/// review panel derived from it.
///
/// Snapshotted **by value** at the Editing → Reviewing transition and never
/// recomputed from the draft afterwards, so the request that goes to the broker
/// is byte-for-byte the one the operator read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewedOrder {
    /// The request body, including the minted `client_order_id`.
    pub request: OrderRequest,
    /// The effective time in force and any coercion (spec finding I4).
    pub tif: DerivedTif,
    /// Carried so the review panel can explain *why* a coercion happened.
    pub asset_class: AssetClass,
    /// `None` for an order with no bracket or no nameable entry price.
    pub geometry: Option<RecomputedGeometry>,
    /// `qty * entry`. `None` for a notional order or one with no entry price.
    pub estimated_notional: Option<Decimal>,
    /// `risk_per_unit * qty`. `None` whenever `geometry` is.
    pub max_loss: Option<Decimal>,
}

/// The one price in the request an operator actually named. `market` orders
/// name none, and no reference price is invented for them — a number on the
/// review panel that no rule derived is exactly the "stated number" this
/// branch refuses to show.
fn entry_price(request: &OrderRequest) -> Option<Decimal> {
    let raw = match request.order_type.as_str() {
        "limit" | "stop_limit" => request.limit_price.as_deref(),
        "stop" => request.stop_price.as_deref(),
        _ => None,
    }?;
    parse_money(raw)
}

/// Validate a draft, mint a fresh idempotency key, and freeze the result.
///
/// `Err` carries **every** advisory issue, not just the first — see
/// [`validate_draft`].
pub fn review(
    d: &OrderDraft,
    choices: &[InstrumentChoice],
) -> Result<ReviewedOrder, Vec<DraftIssue>> {
    let issues = validate_draft(d, choices);
    if !issues.is_empty() {
        return Err(issues);
    }
    // Validation passed, so the instrument is known.
    let Some(choice) = choices.iter().find(|c| c.id == d.instrument_id.trim()) else {
        return Err(vec![DraftIssue {
            field: "instrument_id",
            message: "unknown instrument".into(),
        }]);
    };

    let client_order_id = new_client_order_id();
    if !crate::order::id::is_valid_client_order_id(&client_order_id) {
        // Only reachable if the browser has no usable random source (see
        // `order::id`). Refusing to review is the correct failure: submitting
        // without a usable idempotency key would give up the replay guarantee
        // silently, and a constant or guessable key would make core-api's
        // duplicate branch swallow a real, different order.
        return Err(vec![DraftIssue {
            field: "instrument_id",
            message: "could not generate an order id in this browser; \
                      reload the page, and if it persists do not place orders here"
                .into(),
        }]);
    }

    let tif = derive_time_in_force(choice.asset_class, &d.requested_tif);
    let request = to_request(d, &tif, client_order_id);

    let entry = entry_price(&request);
    let qty = request.qty.as_deref().and_then(parse_money);
    let geometry = match (
        entry,
        request.take_profit.as_ref(),
        request.stop_loss.as_ref(),
        OrderSide::from_wire(&request.side),
    ) {
        (Some(entry), Some(tp), Some(sl), Some(side)) => {
            match (parse_money(&tp.limit_price), parse_money(&sl.stop_price)) {
                (Some(take_profit), Some(stop_loss)) => Some(recompute(
                    side,
                    &BracketPrices {
                        entry,
                        take_profit,
                        stop_loss,
                    },
                )),
                _ => None,
            }
        }
        _ => None,
    };

    Ok(ReviewedOrder {
        estimated_notional: match (qty, entry) {
            (Some(q), Some(e)) => Some(estimated_notional(q, e)),
            _ => None,
        },
        max_loss: match (geometry.as_ref(), qty) {
            (Some(g), Some(q)) => Some(max_loss(g.risk_per_unit, q)),
            _ => None,
        },
        geometry,
        asset_class: choice.asset_class,
        tif,
        request,
    })
}

/// One risk-engine violation, as echoed in a 422 body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    /// One of the 11 `ViolationCode` slugs (`submit/reject.rs::code_str`), or
    /// the literal `bad_client_order_id`.
    pub code: String,
    /// Operator-facing text from the risk engine. Rendered as a **text node**,
    /// never as HTML.
    pub message: String,
}

/// What came back from `POST /orders`, with every internal detail stripped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmitOutcome {
    /// 202: accepted and sent to the broker.
    Placed {
        client_order_id: String,
        broker_order_id: String,
    },
    /// 200 `{"duplicate": true}`: this exact request was already submitted and
    /// **no second order was placed**. A success. `prior_status` is the
    /// earlier submission's status and may itself be `rejected` or `failed`.
    Duplicate {
        client_order_id: String,
        prior_status: String,
        /// `None` when the prior attempt never reached the broker.
        broker_order_id: Option<String>,
    },
    /// 422 from the risk engine. **Every** violation, never just the first.
    Rejected {
        client_order_id: Option<String>,
        violations: Vec<Violation>,
    },
    /// 422 from the pre-write-ahead `client_order_id` check. This client's own
    /// minting is broken — a bug to escalate, not an order to correct.
    BadClientOrderId { message: String },
    /// 401.
    SessionExpired,
    /// 403 — a CSRF or role refusal. Surfaced explicitly, never swallowed.
    Forbidden,
    /// 404 — trading is disarmed on this deployment, or the route is absent
    /// (spec finding I5: `SUBMIT_ENABLED=false` unmounts the whole router).
    Unavailable,
    /// 400/409 — refused by core-api for a reason carried as a code only.
    Refused { code: String },
    /// 5xx. The order **may** still have reached the broker: `submit_order`
    /// marks the submission `failed` and returns 502 on *any* `place_order`
    /// error, including a timeout. Retry with the identical key.
    Failed { code: String },
    /// The server function itself could not reach core-api. Same posture as
    /// [`SubmitOutcome::Failed`]: the request may or may not have landed.
    Unreachable,
}

impl SubmitOutcome {
    /// Whether the submission resolved without placing a second order.
    /// [`SubmitOutcome::Duplicate`] counts — that is the idempotency key
    /// working as designed.
    pub fn is_success(&self) -> bool {
        matches!(
            self,
            SubmitOutcome::Placed { .. } | SubmitOutcome::Duplicate { .. }
        )
    }

    /// Whether resending the **identical** request with the **same** key is
    /// the right move.
    ///
    /// Only for outcomes where the order's fate is genuinely unknown. A
    /// rejection is not retryable: the same key would hit the duplicate branch
    /// and return the *old* rejection, hiding whatever the operator just
    /// changed. A success is obviously not retryable.
    pub fn is_same_id_retryable(&self) -> bool {
        matches!(
            self,
            SubmitOutcome::Failed { .. } | SubmitOutcome::Unreachable
        )
    }
}

/// Where the ticket is. Each variant that carries a [`ReviewedOrder`] carries
/// the **same** snapshot forward, so nothing can be substituted between the
/// review the operator read and the request that is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketPhase {
    /// Editing the draft. Nothing is minted, nothing is frozen.
    Editing,
    /// A frozen order is on screen for confirmation. Inputs are disabled.
    Reviewing(ReviewedOrder),
    /// In flight. The guard has already fired; no second submission is possible.
    Submitting(ReviewedOrder),
    /// Resolved. The outcome does not auto-dismiss.
    Settled {
        reviewed: ReviewedOrder,
        outcome: SubmitOutcome,
    },
}

/// The synchronous double-submit guard: read the phase and set it in one
/// uninterrupted step, returning the snapshot to send.
///
/// Call this as the **first statement** of the confirm handler, before any
/// `.await` or `spawn`. `None` means "do nothing" — either nothing is under
/// review, a submission is already in flight, or the settled outcome is not
/// one a same-key retry is valid for.
///
/// The `Settled` arm is the **one sanctioned id reuse**: it resends the exact
/// same `ReviewedOrder`, and therefore the exact same `client_order_id`, which
/// is precisely what makes core-api's duplicate branch fire instead of placing
/// a second live order.
pub fn begin_submit(phase: &mut TicketPhase) -> Option<ReviewedOrder> {
    let reviewed = match phase {
        TicketPhase::Reviewing(r) => r.clone(),
        TicketPhase::Settled { reviewed, outcome } if outcome.is_same_id_retryable() => {
            reviewed.clone()
        }
        _ => return None,
    };
    *phase = TicketPhase::Submitting(reviewed.clone());
    Some(reviewed)
}

/// Record the outcome of the submission that is in flight.
///
/// A no-op unless the ticket is actually `Submitting`, so a late response that
/// arrives after the operator has moved on cannot resurrect an outcome panel
/// over a fresh draft.
pub fn settle(phase: &mut TicketPhase, outcome: SubmitOutcome) {
    if let TicketPhase::Submitting(reviewed) = phase {
        *phase = TicketPhase::Settled {
            reviewed: reviewed.clone(),
            outcome,
        };
    }
}

/// Return to editing, discarding the reviewed snapshot **and its key**. The
/// next review mints a fresh one.
pub fn back_to_edit(phase: &mut TicketPhase) {
    *phase = TicketPhase::Editing;
}

/// Turn a `POST /orders` status + body into one typed outcome. The only place
/// a core-api response body is parsed.
pub fn classify_place_response(status: u16, body: &str) -> SubmitOutcome {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let string_at = |key: &str| {
        json.get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };

    match status {
        202 => SubmitOutcome::Placed {
            // A 202 is an acceptance whether or not the body could be read.
            // Downgrading it to a failure would invite a retry the operator
            // does not need and put a lie on screen.
            client_order_id: string_at("client_order_id").unwrap_or_default(),
            broker_order_id: string_at("broker_order_id").unwrap_or_default(),
        },
        200 if json.get("duplicate").and_then(|v| v.as_bool()) == Some(true) => {
            SubmitOutcome::Duplicate {
                client_order_id: string_at("client_order_id").unwrap_or_default(),
                prior_status: string_at("status").unwrap_or_default(),
                broker_order_id: string_at("broker_order_id"),
            }
        }
        // core-api returns 200 on this route only for the duplicate branch.
        // Anything else is unrecognized, and the order's fate is unknown --
        // same posture as a 5xx, so a same-key retry stays available.
        200 => SubmitOutcome::Failed {
            code: "unexpected_200".into(),
        },
        422 => {
            let violations: Vec<Violation> = json
                .get("violations")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|v| Violation {
                            code: v
                                .get("code")
                                .and_then(|c| c.as_str())
                                .unwrap_or("unknown")
                                .to_string(),
                            message: v
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or_default()
                                .to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            if let Some(v) = violations.iter().find(|v| v.code == "bad_client_order_id") {
                return SubmitOutcome::BadClientOrderId {
                    message: v.message.clone(),
                };
            }
            if violations.is_empty() {
                // A 422 we could not parse is still a rejection. Reporting it
                // as "no violations" would render an empty rejection panel.
                return SubmitOutcome::Rejected {
                    client_order_id: string_at("client_order_id"),
                    violations: vec![Violation {
                        code: "unreadable_rejection".into(),
                        message: "The order was rejected, but the reason could not be read."
                            .into(),
                    }],
                };
            }
            SubmitOutcome::Rejected {
                client_order_id: string_at("client_order_id"),
                violations,
            }
        }
        401 => SubmitOutcome::SessionExpired,
        403 => SubmitOutcome::Forbidden,
        404 => SubmitOutcome::Unavailable,
        400 => SubmitOutcome::Refused {
            code: "bad_request".into(),
        },
        409 => SubmitOutcome::Refused {
            code: "conflict".into(),
        },
        502 => SubmitOutcome::Failed {
            code: "bad_gateway".into(),
        },
        s if (500..600).contains(&s) => SubmitOutcome::Failed {
            code: "server_error".into(),
        },
        _ => SubmitOutcome::Refused {
            code: "unexpected_status".into(),
        },
    }
}
```

Add to `services/web-ui/src/order/mod.rs`, keeping the declarations alphabetical:

```rust
pub mod state;
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server order::state`
Expected: PASS, 21 tests.

- [ ] **Step 5: Build both targets**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 6: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

```bash
git add services/web-ui/src/order/state.rs \
        services/web-ui/src/order/mod.rs
git commit -m "feat(web-ui): ticket phase machine, remint rule, double-submit guard

review() is the only place a client_order_id is minted and OrderDraft holds
none, so every Editing->Reviewing transition mints a fresh key by
construction. That is required, not tidy: submit/http.rs's duplicate branch
echoes the prior order for a reused key WITHOUT comparing request bodies,
so a key reused across a changed order returns a 200 describing a different
order while the new one is never placed.

begin_submit is a SYNCHRONOUS read-and-set -- a disabled: attribute only
takes effect after a re-render, so two clicks in one frame both see an
enabled button. It returns the snapshot stored in the phase, never anything
re-read from the live draft. Its one sanctioned id reuse is a
byte-identical retry of a Failed/Unreachable submission, which is exactly
what core-api's ON CONFLICT dedup exists for after an ambiguous 502.

classify_place_response is the only place a core-api body is parsed: 200
{duplicate:true} is SUCCESS, a 422 keeps EVERY violation, and no internal
error detail crosses to the browser."
```

---

### Task 6: `api::place_order` — the branch's one mutating server function

The first mutating `#[server]` fn in this app after `login`, and the first real
consumer of Branch 1's CSRF plumbing. Both `csrf::use_csrf_token` and
`server::proxy::forward_post_json_csrf` are annotated
`#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).`
This task removes the annotation on `forward_post_json_csrf`, which gains its
caller here. `use_csrf_token`'s annotation comes off in Task 8, where *its*
caller lands — removing it earlier would only mean two commits both claiming to
be the moment it went live.

**Two independent layers guard this function, and the order matters.**

- **Layer one, `require_same_origin`, is the literal first statement**, before
  the body is read or anything else happens. `dioxus-fullstack-0.7.9`'s
  `magic.rs:542-551` decodes a server-fn body with `serde_json::from_slice` and
  **no `Content-Type` check**, so a cross-site `<form enctype="text/plain">`
  carrying a JSON-shaped body is a CORS-simple request — never preflighted —
  that web-ui will happily parse. `SameSite=Strict` does not save us: it is
  same-*site*, not same-*origin*. `api::login` does the same thing at
  `api.rs:73`; follow it exactly.
- **Layer two is core-api's own CSRF check**, fed by the token the page passes
  in as a body argument. web-ui must **never** fetch the token itself on the
  caller's behalf — that would supply the correct token *for a forged request*
  and core-api's check could never fail (spec finding C1).

**The `AUTH_ENABLED=false` branch, decided in settled decision 5.** With auth
disabled, core-api never mounts the auth router (`main.rs:197-200`), so
`/auth/csrf` 404s and `use_csrf_token()` returns `None` **forever** — while
core-api simultaneously enforces no CSRF check on `POST /orders`. So `csrf_token`
is an `Option<String>` and `None` forwards an **empty** `x-csrf-token` header
rather than blocking the request. A deployment that does require a token rejects
that with 403, which the ticket surfaces explicitly as
`SubmitOutcome::Forbidden`. Gating submission on `csrf_token.is_some()` instead
would leave the button permanently dead in every dev and CI deployment, for a
request the server would have accepted.

**Files:**
- Modify: `services/web-ui/src/api.rs` (add `csrf_header_value` and `place_order` at the end of the file, before the `bars_tests` module)
- Modify: `services/web-ui/src/server/proxy.rs:124` (remove the `#[allow(dead_code)]`)
- Test: `services/web-ui/src/api.rs` (a new `#[cfg(test)] mod place_order_tests`)

**Interfaces:**
- Consumes: `crate::order::request::OrderRequest` (Task 2), `crate::order::state::{SubmitOutcome, classify_place_response}` (Task 5), `crate::server::origin::require_same_origin`, `crate::server::proxy::forward_post_json_csrf`, `crate::api::safe_error_kind` (already in the file).
- Produces, used by Task 8:
  - `crate::api::csrf_header_value(token: Option<&str>) -> &str`
  - `crate::api::place_order(request: OrderRequest, csrf_token: Option<String>) -> Result<SubmitOutcome, ServerFnError>`

- [ ] **Step 1: Write the failing test**

Append to `services/web-ui/src/api.rs`, after the existing `bars_tests` module:

```rust
#[cfg(test)]
mod place_order_tests {
    use super::*;

    #[test]
    fn a_present_csrf_token_is_forwarded_verbatim() {
        assert_eq!(csrf_header_value(Some("t0k3n")), "t0k3n");
    }

    #[test]
    fn an_absent_csrf_token_forwards_an_empty_header_and_never_blocks_the_request() {
        // Settled decision 5. With AUTH_ENABLED=false core-api never mounts
        // /auth/csrf (main.rs:197-200), so use_csrf_token() returns None
        // FOREVER -- and core-api enforces no CSRF check on POST /orders in
        // that mode either. Refusing to submit without a token would leave the
        // button permanently dead in every dev and CI deployment for a request
        // the server would have accepted. A deployment that DOES require a
        // token answers 403, which surfaces as SubmitOutcome::Forbidden.
        //
        // The return type is `&str`, not `Option<&str>`: there is no "do not
        // send" case to represent.
        assert_eq!(csrf_header_value(None), "");
    }
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p web-ui --no-default-features --features server place_order_tests`
Expected: FAIL — `cannot find function 'csrf_header_value' in this scope`.

- [ ] **Step 3: Write the server function**

Insert into `services/web-ui/src/api.rs`, after `ledger_positions` and before the
`#[cfg(all(test, feature = "server"))] mod bars_tests` block:

```rust
/// The `x-csrf-token` value to send for a mutating request.
///
/// `None` becomes the empty string rather than "do not submit". With
/// `AUTH_ENABLED=false` core-api never mounts `/auth/csrf` (`main.rs:197-200`),
/// so [`crate::csrf::use_csrf_token`] returns `None` permanently — and core-api
/// enforces no CSRF check on `POST /orders` in that mode either, so the header
/// is simply ignored. Gating submission on the token's presence would leave
/// mutating controls dead for the lifetime of every dev and CI deployment.
///
/// The server stays the authority: a deployment that *does* require a token
/// answers 403, which reaches the operator as
/// [`crate::order::state::SubmitOutcome::Forbidden`] rather than as a silently
/// disabled button. Sending a request without a token is never itself harmful
/// — `require_same_origin` still runs, and core-api still refuses it wherever
/// it matters.
pub fn csrf_header_value(token: Option<&str>) -> &str {
    token.unwrap_or("")
}

/// Proxy `POST /orders` to core-api. **The only mutating call in this branch.**
///
/// Two independent guards, in this order:
///
/// 1. [`crate::server::origin::require_same_origin`] as the literal first
///    statement, before the body is touched.
///    `dioxus-fullstack-0.7.9/src/magic.rs:542-551` decodes a server-fn body
///    with no `Content-Type` check, so a cross-site
///    `<form enctype="text/plain">` is a CORS-simple, never-preflighted request
///    this function would otherwise parse. `SameSite=Strict` is same-*site*,
///    not same-*origin*, and does not cover it (spec finding C1).
/// 2. core-api's own CSRF check, fed by the token the **page** passes in.
///    This function must never fetch the token itself: doing so would supply
///    the correct token on a forged request's behalf and core-api's check could
///    never fail.
///
/// Errors are classified, not propagated: a transport failure returns
/// `Ok(SubmitOutcome::Unreachable)` rather than `Err`, because the order's fate
/// is genuinely unknown and the operator must be offered a retry with the
/// **same** idempotency key. An `Err` from this function means the *request
/// itself* was refused (the origin guard), which is not retryable.
///
/// Never logs `request`, `csrf_token`, or the response body. Only the status
/// code and a fixed error kind reach the log — core-api's error envelope
/// embeds internal state (`"map: ..."`, `"write_ahead: ..."`,
/// `"place_order: ..."`) that must not be persisted or surfaced.
#[server]
pub async fn place_order(
    request: crate::order::request::OrderRequest,
    csrf_token: Option<String>,
) -> Result<crate::order::state::SubmitOutcome, ServerFnError> {
    // MUST be the first statement, before anything reads the request.
    crate::server::origin::require_same_origin("place_order")?;

    let token = csrf_token.unwrap_or_default();
    let resp = match crate::server::proxy::forward_post_json_csrf(
        "/orders",
        &request,
        csrf_header_value(Some(token.as_str())),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/orders",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            // Not an Err: the request may or may not have reached core-api, so
            // the ticket must be able to offer a same-key retry.
            return Ok(crate::order::state::SubmitOutcome::Unreachable);
        }
    };

    let status = resp.status().as_u16();
    // An unreadable body is not a failure by itself — `classify_place_response`
    // decides what an empty body means for each status (a 202 stays an
    // acceptance).
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(path = "/orders", status, "order submission proxied");
    Ok(crate::order::state::classify_place_response(status, &body))
}
```

- [ ] **Step 4: Make `forward_post_json_csrf` live**

In `services/web-ui/src/server/proxy.rs`, delete line 124 — the standalone
annotation above `pub async fn forward_post_json_csrf`:

```rust
#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).
```

Leave `services/web-ui/src/csrf.rs`'s identical annotation in place; its caller
lands in Task 8 and it comes off there.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server place_order_tests`
Expected: PASS, 2 tests.

- [ ] **Step 6: Build both targets and run the whole suite**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0. This proves the `#[server]` macro's client-side stub — which is
what the browser actually calls — compiles with `OrderRequest` and
`SubmitOutcome` as its argument and return types.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 7: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

```bash
git add services/web-ui/src/api.rs \
        services/web-ui/src/server/proxy.rs
git commit -m "feat(web-ui): place_order server fn, the branch's one mutating call

require_same_origin is the literal first statement, before the body is
touched: dioxus-fullstack decodes a server-fn body with no Content-Type
check, so a cross-site form with a JSON-shaped body is a never-preflighted
CORS-simple request, and SameSite=Strict is same-SITE not same-ORIGIN
(finding C1). core-api's CSRF check is the second layer, fed by the token
the PAGE passes in -- this function must never fetch it itself, which would
supply the right token for a forged request.

csrf_token is Option<String> and None forwards an empty header rather than
blocking: with AUTH_ENABLED=false core-api never mounts /auth/csrf, so the
token is None forever AND no CSRF check runs. Gating on its presence would
leave the button dead in every dev and CI deployment for a request the
server accepts. A deployment that does require one answers 403.

Transport failures return Ok(Unreachable), not Err, so the ticket can offer
a retry with the SAME idempotency key -- the order's fate is unknown and
that is exactly what core-api's ON CONFLICT dedup is for. Nothing logs the
request, the token, or the response body.

First real consumer of Branch 1's forward_post_json_csrf; its dead_code
allow is removed."
```

---

### Task 7: `components/order_ticket.rs` — the ticket UI

The component. It owns the draft; it owns **no** phase, **no** network call, and
**no** idempotency key — those belong to the parent (Task 8) and to
`order::state`, so the double-submit guard lives in one place and the reviewed
snapshot can never be substituted from a live form.

Placed under `components/` rather than appended to `screens/trading.rs` because
that file is already 546 lines and this adds a comparable amount; `components/`
is where `capabilities.rs` and `chart.rs` already live. It is not a route, so it
is not a screen.

Five UI rules from the spec are structural here, not cosmetic:

- **There is no `<form>` element on this screen at all.** The ticket is a
  `div`. A `<form>` would give the browser a native submit path — and Dioxus
  0.7.9 does not intercept submits (the rsx `prevent_default` attribute is a
  deprecated no-op, `dioxus-html-0.7.9/src/attribute_groups.rs:219-221`), which
  is exactly the live bug Branch 1 had to fix in `screens/login.rs`. Removing
  the element removes the class of bug.
- **Every button is `r#type: "button"` with an explicit `onclick`.** A
  `type="submit"` confirm would let Enter-Enter place a live order straight from
  a text field.
- **Inputs disable the moment the order is under review**, so the operator
  cannot edit after reviewing and confirm something they never saw.
- **`violation.message` renders as a text node.** No `dangerous_inner_html`
  anywhere. Rejection panels do not auto-dismiss — they clear only when the
  operator presses a button.
- **The confirm affordance is an inline expanding panel**, never an overlay
  modal: Dioxus 0.7.9 ships no focus trap and native `<dialog>` only gets modal
  semantics from a JS `showModal()` call.

**Files:**
- Create: `services/web-ui/src/components/order_ticket.rs`
- Modify: `services/web-ui/src/components/mod.rs` (declare `pub mod order_ticket;` alongside the existing `pub mod capabilities;` / `pub mod chart;` declarations, keeping their ordering)
- Test: `services/web-ui/src/components/order_ticket.rs` (unit tests, same file)

**Interfaces:**
- Consumes: `crate::order::state::{ReviewedOrder, SubmitOutcome, TicketPhase, Violation}` (Task 5), `crate::order::ticket::{InstrumentChoice, OrderDraft, SizeMode, instrument_choices, validate_draft, DerivedTif, ORDER_TYPES, SIDES, TIME_IN_FORCES}` (Task 4), `crate::order::geometry::RecomputedGeometry` (Task 3).
- Produces, used by Task 8:
  - `crate::components::order_ticket::OrderTicket` — a `#[component]` with props
    `phase: ReadSignal<TicketPhase>`, `csrf_available: bool`,
    `on_review: EventHandler<OrderDraft>`, `on_back_to_edit: EventHandler<()>`,
    `on_confirm: EventHandler<()>`, `on_dismiss: EventHandler<()>`
  - and these pure helpers, all unit-tested here:
    `tif_note(&DerivedTif) -> Option<String>`,
    `geometry_warning(&RecomputedGeometry) -> Option<&'static str>`,
    `inputs_disabled(&TicketPhase) -> bool`,
    `confirm_disabled(&TicketPhase) -> bool`,
    `confirm_label(&TicketPhase) -> &'static str`,
    `outcome_headline(&SubmitOutcome) -> (&'static str, &'static str)`,
    `outcome_detail(&SubmitOutcome) -> Option<String>`,
    `csrf_warning(bool) -> Option<&'static str>`,
    `violation_key(&Violation) -> String`

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/components/order_ticket.rs` containing only the test module for now:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::request::OrderRequest;
    use contracts::registry::AssetClass;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).expect("a decimal")
    }

    fn reviewed() -> ReviewedOrder {
        ReviewedOrder {
            request: OrderRequest {
                instrument_id: "BTC-USD.X".into(),
                side: "buy".into(),
                order_type: "market".into(),
                order_class: String::new(),
                qty: Some("0.001".into()),
                notional: None,
                limit_price: None,
                stop_price: None,
                take_profit: None,
                stop_loss: None,
                time_in_force: "gtc".into(),
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            },
            tif: DerivedTif {
                effective: "gtc".into(),
                coerced_from: Some("day".into()),
            },
            asset_class: AssetClass::Crypto,
            geometry: None,
            estimated_notional: None,
            max_loss: None,
        }
    }

    #[test]
    fn a_coerced_time_in_force_is_called_out_by_name() {
        // Spec finding I4. The panel must not merely show "gtc" -- it has to
        // say the operator asked for something else and did not get it.
        let note = tif_note(&DerivedTif {
            effective: "gtc".into(),
            coerced_from: Some("day".into()),
        })
        .expect("a note");
        assert!(note.contains("gtc"), "{note}");
        assert!(note.contains("day"), "{note}");
        assert!(note.to_lowercase().contains("crypto"), "{note}");
    }

    #[test]
    fn an_uncoerced_time_in_force_gets_no_note() {
        assert_eq!(
            tif_note(&DerivedTif {
                effective: "day".into(),
                coerced_from: None,
            }),
            None
        );
    }

    #[test]
    fn inverted_geometry_is_warned_about_and_sane_geometry_is_not() {
        let sane = RecomputedGeometry {
            risk_per_unit: d("5"),
            reward_per_unit: d("10"),
            risk_reward: Some(d("2")),
            inverted: false,
        };
        let inverted = RecomputedGeometry {
            inverted: true,
            ..sane.clone()
        };
        assert_eq!(geometry_warning(&sane), None);
        assert!(geometry_warning(&inverted).is_some());
    }

    #[test]
    fn inputs_are_live_only_while_editing() {
        // The reviewed order is a snapshot by value; letting the form stay
        // editable behind it would let an operator confirm something they
        // never read.
        assert!(!inputs_disabled(&TicketPhase::Editing));
        assert!(inputs_disabled(&TicketPhase::Reviewing(reviewed())));
        assert!(inputs_disabled(&TicketPhase::Submitting(reviewed())));
        assert!(inputs_disabled(&TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Unreachable,
        }));
    }

    #[test]
    fn the_confirm_button_is_disabled_whenever_a_submission_is_in_flight() {
        // Belt to the guard's braces. `disabled:` alone is NOT the guard --
        // it only takes effect after a re-render -- so this is display, and
        // order::state::begin_submit is correctness.
        assert!(!confirm_disabled(&TicketPhase::Reviewing(reviewed())));
        assert!(confirm_disabled(&TicketPhase::Submitting(reviewed())));
        assert!(confirm_disabled(&TicketPhase::Editing));
        assert_eq!(confirm_label(&TicketPhase::Submitting(reviewed())), "Placing…");
        assert_eq!(confirm_label(&TicketPhase::Reviewing(reviewed())), "Place order");
    }

    #[test]
    fn a_retryable_settled_phase_re_enables_confirm_with_a_retry_label() {
        // The one sanctioned id reuse: a byte-identical resend after an
        // ambiguous failure. The label must say the key is reused, or an
        // operator will not understand why a "retry" is safe after a 502.
        let phase = TicketPhase::Settled {
            reviewed: reviewed(),
            outcome: SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
        };
        assert!(!confirm_disabled(&phase));
        assert!(confirm_label(&phase).to_lowercase().contains("retry"));
    }

    #[test]
    fn a_duplicate_reads_as_success_not_as_an_error() {
        // 200 {"duplicate": true} means the idempotency key worked and NO
        // second order was placed. Styling it as a failure would teach the
        // operator to retry, which is the exact behavior the key exists to
        // make unnecessary.
        let (placed_title, placed_class) = outcome_headline(&SubmitOutcome::Placed {
            client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            broker_order_id: "b-1".into(),
        });
        let (dup_title, dup_class) = outcome_headline(&SubmitOutcome::Duplicate {
            client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
            prior_status: "submitted".into(),
            broker_order_id: Some("b-1".into()),
        });
        assert_eq!(dup_class, placed_class, "a duplicate is styled as a success");
        assert_ne!(dup_title, placed_title, "but it says something different");
        let (_, rejected_class) = outcome_headline(&SubmitOutcome::Rejected {
            client_order_id: None,
            violations: vec![],
        });
        assert_ne!(dup_class, rejected_class);
    }

    #[test]
    fn an_ambiguous_failure_says_the_order_may_have_reached_the_broker() {
        // submit_order marks the submission failed and returns 502 on ANY
        // place_order error, including a timeout where the order DID reach
        // Alpaca. "Failed" on its own would be a lie an operator acts on.
        for outcome in [
            SubmitOutcome::Failed {
                code: "bad_gateway".into(),
            },
            SubmitOutcome::Unreachable,
        ] {
            let (title, _) = outcome_headline(&outcome);
            assert!(
                title.to_lowercase().contains("may"),
                "must not claim the order definitely did not happen: {title}"
            );
        }
    }

    #[test]
    fn outcome_detail_carries_a_code_and_never_an_internal_message() {
        assert_eq!(
            outcome_detail(&SubmitOutcome::Refused {
                code: "bad_request".into()
            })
            .as_deref(),
            Some("bad_request")
        );
        assert_eq!(
            outcome_detail(&SubmitOutcome::Failed {
                code: "bad_gateway".into()
            })
            .as_deref(),
            Some("bad_gateway")
        );
        // A duplicate's detail is the PRIOR submission's status, which the
        // operator has to see: "already submitted" plus "prior status:
        // rejected" is a very different fact from "already submitted".
        assert_eq!(
            outcome_detail(&SubmitOutcome::Duplicate {
                client_order_id: "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
                prior_status: "rejected".into(),
                broker_order_id: None,
            })
            .as_deref(),
            Some("rejected")
        );
        assert_eq!(outcome_detail(&SubmitOutcome::SessionExpired), None);
    }

    #[test]
    fn a_missing_csrf_token_warns_but_never_reads_as_a_blocked_submission() {
        assert_eq!(csrf_warning(true), None);
        let w = csrf_warning(false).expect("a warning");
        assert!(!w.to_lowercase().contains("disabled"), "{w}");
    }

    #[test]
    fn violations_key_on_their_content_never_on_a_row_index() {
        let a = Violation {
            code: "missing_price".into(),
            message: "limit order requires limit_price".into(),
        };
        let b = Violation {
            code: "missing_price".into(),
            message: "stop_limit requires stop_price".into(),
        };
        assert_ne!(violation_key(&a), violation_key(&b));
        assert_eq!(violation_key(&a), violation_key(&a.clone()));
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p web-ui --no-default-features --features server order_ticket`
Expected: FAIL — `cannot find function 'tif_note' in this scope` and friends; the module is not declared.

- [ ] **Step 3: Write the helpers and the component**

Prepend to `services/web-ui/src/components/order_ticket.rs`:

```rust
//! The order ticket: the first surface in this app that can move money.
//!
//! It owns the **draft** and nothing else. The phase, the idempotency key, the
//! double-submit guard and the network call all live outside it —
//! [`crate::order::state`] and [`crate::screens::trading`] — so the guard has
//! one home and the reviewed snapshot can never be substituted from a live
//! form. `ReadSignal<TicketPhase>` comes down; `EventHandler`s go up. No
//! writable `Signal` is ever handed to a child.
//!
//! # Structural safety rules
//!
//! - **There is no `<form>` element here.** A form gives the browser a native
//!   submit path, and Dioxus 0.7.9 does not intercept submits — the rsx
//!   `prevent_default` attribute is a deprecated no-op
//!   (`dioxus-html-0.7.9/src/attribute_groups.rs:219-221`). That was a live
//!   password-in-the-URL bug on the login screen (spec finding L1). Removing
//!   the element removes the class of bug rather than defending against it.
//! - **Every button is `r#type: "button"` with an explicit `onclick`.** A
//!   `type="submit"` confirm would let Enter-Enter place a live order from a
//!   text field.
//! - **Inputs disable the moment the order is under review** ([`inputs_disabled`]),
//!   so the operator cannot edit behind a review panel and confirm something
//!   they never saw.
//! - **The confirm affordance is an inline expanding panel, never an overlay
//!   modal.** Dioxus 0.7.9 ships no focus trap, and native `<dialog>` only gets
//!   modal semantics from a JS `showModal()` call.
//! - **`violation.message` is a text node.** No `dangerous_inner_html` on this
//!   screen. Rejection panels never auto-dismiss.
//! - **`disabled:` on the confirm button is display, not the guard.** It only
//!   takes effect after a re-render, so two clicks in one animation frame both
//!   see it enabled. [`crate::order::state::begin_submit`] is the correctness
//!   mechanism.
//!
//! # Money
//!
//! Every price and quantity in the review panel renders the request's own
//! string verbatim. The `Decimal` values from [`crate::order::geometry`] are
//! shown beside them as *recomputed* figures and never written back into the
//! request (CLAUDE.md principle #4).

use dioxus::prelude::*;

use crate::order::geometry::RecomputedGeometry;
use crate::order::state::{ReviewedOrder, SubmitOutcome, TicketPhase, Violation};
use crate::order::ticket::{
    instrument_choices, validate_draft, DerivedTif, OrderDraft, SizeMode, ORDER_TYPES, SIDES,
    TIME_IN_FORCES,
};

/// The note that makes a silent server-side coercion visible (spec finding I4).
///
/// `submit/order.rs:33-38` rewrites `time_in_force` to `"gtc"` for any crypto
/// instrument on the way to Alpaca, and stores the *pre-mapping* value in
/// `order_submissions.request`, so without this note the coercion is invisible
/// on screen *and* in the audit trail. Reviewing "BTC-USD.X market DAY" and
/// then having a GTC order rest overnight is the *never trust stated numbers*
/// failure the legacy system taught.
pub fn tif_note(tif: &DerivedTif) -> Option<String> {
    let requested = tif.coerced_from.as_deref()?;
    Some(format!(
        "Time in force will be sent as {}, not {}. Crypto orders are always \
         GTC at the broker — core-api coerces them regardless of what is asked \
         for, so a DAY crypto order would rest overnight.",
        tif.effective, requested
    ))
}

/// The warning for legs on the wrong sides for this direction. Mirrors the
/// server's own `BadBracketLeg` geometry check, which will reject the order —
/// showing it here saves a round trip and, more importantly, explains it.
pub fn geometry_warning(g: &RecomputedGeometry) -> Option<&'static str> {
    if g.inverted {
        Some(
            "Bracket geometry is inverted for this side: a buy needs its \
             take-profit ABOVE its stop-loss, a sell needs it BELOW. core-api \
             will reject this.",
        )
    } else {
        None
    }
}

/// Whether the draft inputs are frozen. True for every phase but `Editing`.
pub fn inputs_disabled(phase: &TicketPhase) -> bool {
    !matches!(phase, TicketPhase::Editing)
}

/// Whether the confirm button renders disabled. **Display only** — see the
/// module doc; `order::state::begin_submit` is the guard.
pub fn confirm_disabled(phase: &TicketPhase) -> bool {
    match phase {
        TicketPhase::Reviewing(_) => false,
        TicketPhase::Settled { outcome, .. } => !outcome.is_same_id_retryable(),
        _ => true,
    }
}

/// The confirm button's label. A retry after an ambiguous failure says so
/// *and* says the same id is reused — otherwise an operator has no way to know
/// why retrying after a 502 is safe.
pub fn confirm_label(phase: &TicketPhase) -> &'static str {
    match phase {
        TicketPhase::Submitting(_) => "Placing…",
        TicketPhase::Settled { outcome, .. } if outcome.is_same_id_retryable() => {
            "Retry with the same order id"
        }
        _ => "Place order",
    }
}

/// Headline and container classes for an outcome.
///
/// Two rules encoded here. A **duplicate is styled as a success**: it means the
/// idempotency key fired and no second order was placed. And an **ambiguous
/// failure says "may"**: `submit_order` returns 502 on any `place_order` error
/// including a timeout where the order did reach Alpaca, so "failed" on its own
/// would be a lie an operator acts on.
pub fn outcome_headline(outcome: &SubmitOutcome) -> (&'static str, &'static str) {
    const OK: &str = "bg-emerald-50 text-emerald-900";
    const BAD: &str = "bg-red-50 text-red-900";
    const WARN: &str = "bg-amber-50 text-amber-900";
    match outcome {
        SubmitOutcome::Placed { .. } => ("Order placed.", OK),
        SubmitOutcome::Duplicate { .. } => (
            "Already submitted — no second order was placed.",
            OK,
        ),
        SubmitOutcome::Rejected { .. } => ("Rejected by the risk engine.", BAD),
        SubmitOutcome::BadClientOrderId { .. } => (
            "This browser produced a malformed order id. Do not place orders \
             from this page until it is fixed.",
            BAD,
        ),
        SubmitOutcome::SessionExpired => ("Session expired. Sign in again.", WARN),
        SubmitOutcome::Forbidden => (
            "Refused. The session could not be verified for a mutating request.",
            BAD,
        ),
        SubmitOutcome::Unavailable => (
            "Trading is disarmed on this deployment; no order was placed.",
            WARN,
        ),
        SubmitOutcome::Refused { .. } => ("Refused by the server; no order was placed.", BAD),
        SubmitOutcome::Failed { .. } => (
            "Submission failed. The order MAY still have reached the broker — \
             check the blotter below before retrying.",
            WARN,
        ),
        SubmitOutcome::Unreachable => (
            "Could not reach the server. The order MAY have been placed — \
             check the blotter below before retrying.",
            WARN,
        ),
    }
}

/// A short, non-identifying detail line, or `None`. Carries a **code**, never
/// core-api's internal error text — that envelope embeds hosts, DSN fragments
/// and vendor URLs. The one exception is a duplicate's `prior_status`, which is
/// a plain status word the operator must see: "already submitted" and "already
/// submitted, prior status rejected" are very different facts.
pub fn outcome_detail(outcome: &SubmitOutcome) -> Option<String> {
    match outcome {
        SubmitOutcome::Refused { code } | SubmitOutcome::Failed { code } => Some(code.clone()),
        SubmitOutcome::Duplicate { prior_status, .. } => Some(prior_status.clone()),
        _ => None,
    }
}

/// The line shown when no CSRF token is available.
///
/// Deliberately does **not** say submission is disabled, because it is not —
/// see `api::csrf_header_value` and the plan's settled decision 5. With
/// `AUTH_ENABLED=false` there is no token to have, and core-api requires none.
pub fn csrf_warning(csrf_available: bool) -> Option<&'static str> {
    if csrf_available {
        None
    } else {
        Some(
            "No CSRF token is available for this page. If this deployment \
             requires one, the server will refuse the order and say so; it is \
             expected when authentication is turned off.",
        )
    }
}

/// A stable key for a violation row. Violations have no id and never reorder,
/// but keying on an index is banned outright on this screen, and two
/// violations can legitimately share a code (two `missing_price` on one
/// stop-limit), so the key is code + message.
pub fn violation_key(v: &Violation) -> String {
    format!("{}:{}", v.code, v.message)
}

/// The order ticket.
///
/// `phase` comes down read-only; every transition is requested upward. The
/// parent is `crate::screens::trading`, which owns the phase signal, runs the
/// synchronous double-submit guard in `on_confirm`, and makes the network call.
/// `on_confirm` deliberately carries **no payload**: the request that is sent
/// is the snapshot stored in the phase, never anything re-read from this
/// component's live draft.
#[component]
pub fn OrderTicket(
    phase: ReadSignal<TicketPhase>,
    csrf_available: bool,
    on_review: EventHandler<OrderDraft>,
    on_back_to_edit: EventHandler<()>,
    on_confirm: EventHandler<()>,
    on_dismiss: EventHandler<()>,
) -> Element {
    // Parsed once from the registry embedded in `crates/contracts`; no I/O.
    let choices = use_hook(instrument_choices);
    let first = choices
        .first()
        .map(|c| c.id.clone())
        .unwrap_or_else(|| "AAPL.US".to_string());
    let mut draft = use_signal(move || OrderDraft::blank(&first));

    let phase_now = phase();
    let frozen = inputs_disabled(&phase_now);
    let issues = validate_draft(&draft(), &choices);
    let can_review = matches!(phase_now, TicketPhase::Editing) && issues.is_empty();
    let order_type = draft().order_type.clone();
    let wants_limit = matches!(order_type.as_str(), "limit" | "stop_limit");
    let wants_stop = matches!(order_type.as_str(), "stop" | "stop_limit");

    rsx! {
        // A div, never a form: see the module doc.
        div { class: "rounded-md bg-white p-4 shadow-sm",
            h2 { class: "mb-3 text-sm font-semibold text-slate-600", "Order ticket" }

            if let Some(warning) = csrf_warning(csrf_available) {
                p { class: "mb-3 rounded bg-amber-50 p-2 text-xs text-amber-900", role: "status",
                    "{warning}"
                }
            }

            div { class: "grid grid-cols-2 gap-3 sm:grid-cols-3",
                label { class: "text-xs font-medium text-slate-700",
                    "Instrument"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: "{draft().instrument_id}",
                        onchange: move |e| draft.write().instrument_id = e.value(),
                        for choice in choices.iter() {
                            option { key: "{choice.id}", value: "{choice.id}", "{choice.id}" }
                        }
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Side"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: "{draft().side}",
                        onchange: move |e| draft.write().side = e.value(),
                        for s in SIDES.iter() {
                            option { key: "{s}", value: "{s}", "{s}" }
                        }
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Order type"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: "{draft().order_type}",
                        onchange: move |e| draft.write().order_type = e.value(),
                        for t in ORDER_TYPES.iter() {
                            option { key: "{t}", value: "{t}", "{t}" }
                        }
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Size is"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: match draft().size_mode { SizeMode::Qty => "qty", SizeMode::Notional => "notional" },
                        onchange: move |e| {
                            draft.write().size_mode = if e.value() == "notional" {
                                SizeMode::Notional
                            } else {
                                SizeMode::Qty
                            };
                        },
                        option { key: "qty", value: "qty", "quantity" }
                        option { key: "notional", value: "notional", "notional ($)" }
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Size"
                    input {
                        r#type: "text",
                        inputmode: "decimal",
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                        disabled: frozen,
                        value: "{draft().size}",
                        oninput: move |e| draft.write().size = e.value(),
                    }
                }
                label { class: "text-xs font-medium text-slate-700",
                    "Time in force"
                    select {
                        class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 text-sm",
                        disabled: frozen,
                        value: "{draft().requested_tif}",
                        onchange: move |e| draft.write().requested_tif = e.value(),
                        for t in TIME_IN_FORCES.iter() {
                            option { key: "{t}", value: "{t}", "{t}" }
                        }
                    }
                }
                if wants_limit {
                    label { class: "text-xs font-medium text-slate-700",
                        "Limit price"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().limit_price}",
                            oninput: move |e| draft.write().limit_price = e.value(),
                        }
                    }
                }
                if wants_stop {
                    label { class: "text-xs font-medium text-slate-700",
                        "Stop price"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().stop_price}",
                            oninput: move |e| draft.write().stop_price = e.value(),
                        }
                    }
                }
            }

            label { class: "mt-3 flex items-center gap-2 text-xs font-medium text-slate-700",
                input {
                    r#type: "checkbox",
                    disabled: frozen,
                    checked: draft().bracket,
                    onchange: move |e| draft.write().bracket = e.checked(),
                }
                "Bracket (broker-held take-profit and stop-loss)"
            }

            if draft().bracket {
                div { class: "mt-2 grid grid-cols-2 gap-3 sm:grid-cols-3",
                    label { class: "text-xs font-medium text-slate-700",
                        "Take-profit limit"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().take_profit_price}",
                            oninput: move |e| draft.write().take_profit_price = e.value(),
                        }
                    }
                    label { class: "text-xs font-medium text-slate-700",
                        "Stop-loss stop"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().stop_loss_price}",
                            oninput: move |e| draft.write().stop_loss_price = e.value(),
                        }
                    }
                    label { class: "text-xs font-medium text-slate-700",
                        "Stop-loss limit (optional)"
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "mt-1 block w-full rounded-md border border-slate-300 px-2 py-1 font-mono text-sm",
                            disabled: frozen,
                            value: "{draft().stop_loss_limit_price}",
                            oninput: move |e| draft.write().stop_loss_limit_price = e.value(),
                        }
                    }
                }
                p { class: "mt-1 text-xs text-slate-500",
                    "Leave the stop-loss limit empty for a plain stop. That is a \
                     valid exit and is sent as an absent field, never as a null."
                }
            }

            if !issues.is_empty() && !frozen {
                ul { class: "mt-3 space-y-1",
                    for i in issues.iter() {
                        li { key: "{i.field}:{i.message}", class: "text-xs text-amber-800",
                            // A text node, never dangerous_inner_html.
                            "{i.message}"
                        }
                    }
                }
            }

            div { class: "mt-4 flex gap-2",
                button {
                    // Never type="submit": Enter twice in a text field must not
                    // be able to place a live order.
                    r#type: "button",
                    disabled: !can_review,
                    class: "rounded-md bg-amber-100 px-3 py-1.5 text-sm font-semibold text-slate-700 hover:bg-amber-200 disabled:opacity-50",
                    onclick: move |_| on_review.call(draft()),
                    "Review order"
                }
            }

            if let Some(reviewed) = reviewed_of(&phase_now) {
                ReviewPanel {
                    reviewed: reviewed.clone(),
                    phase: phase_now.clone(),
                    on_back_to_edit,
                    on_confirm,
                }
            }

            if let TicketPhase::Settled { outcome, .. } = &phase_now {
                OutcomePanel { outcome: outcome.clone(), on_dismiss }
            }
        }
    }
}

/// The reviewed snapshot, if the phase has one.
fn reviewed_of(phase: &TicketPhase) -> Option<&ReviewedOrder> {
    match phase {
        TicketPhase::Reviewing(r) | TicketPhase::Submitting(r) => Some(r),
        TicketPhase::Settled { reviewed, .. } => Some(reviewed),
        TicketPhase::Editing => None,
    }
}

/// What will actually be sent, plus the numbers recomputed from it. An inline
/// expanding panel, never an overlay modal — Dioxus 0.7.9 has no focus trap.
#[component]
fn ReviewPanel(
    reviewed: ReviewedOrder,
    phase: TicketPhase,
    on_back_to_edit: EventHandler<()>,
    on_confirm: EventHandler<()>,
) -> Element {
    let r = &reviewed.request;
    rsx! {
        div { class: "mt-4 rounded-md border border-slate-300 bg-slate-50 p-3",
            h3 { class: "mb-2 text-sm font-semibold text-slate-700",
                "This is exactly what will be sent"
            }
            dl { class: "grid grid-cols-2 gap-x-4 gap-y-1 text-xs sm:grid-cols-3",
                dt { class: "text-slate-500", "Instrument" }
                dd { class: "font-mono", "{r.instrument_id}" }
                dt { class: "text-slate-500", "Side / type" }
                dd { class: "font-mono", "{r.side} {r.order_type}" }
                dt { class: "text-slate-500", "Quantity" }
                dd { class: "font-mono", "{r.qty.clone().unwrap_or_else(|| String::from(\"—\"))}" }
                dt { class: "text-slate-500", "Notional" }
                dd { class: "font-mono", "{r.notional.clone().unwrap_or_else(|| String::from(\"—\"))}" }
                dt { class: "text-slate-500", "Limit / stop" }
                dd { class: "font-mono",
                    "{r.limit_price.clone().unwrap_or_else(|| String::from(\"—\"))} / {r.stop_price.clone().unwrap_or_else(|| String::from(\"—\"))}"
                }
                dt { class: "text-slate-500", "Time in force" }
                dd { class: "font-mono font-semibold", "{r.time_in_force}" }
                dt { class: "text-slate-500", "Order class" }
                dd { class: "font-mono",
                    if r.order_class.is_empty() { "simple" } else { "{r.order_class}" }
                }
                dt { class: "text-slate-500", "Order id" }
                dd { class: "font-mono text-slate-500", "{r.client_order_id}" }
            }

            if let Some(note) = tif_note(&reviewed.tif) {
                p { class: "mt-2 rounded bg-amber-50 p-2 text-xs text-amber-900", role: "status",
                    "{note}"
                }
            }

            if let Some(tp) = r.take_profit.as_ref() {
                p { class: "mt-2 text-xs text-slate-600",
                    "Take-profit limit {tp.limit_price}"
                }
            }
            if let Some(sl) = r.stop_loss.as_ref() {
                p { class: "text-xs text-slate-600",
                    "Stop-loss stop {sl.stop_price}"
                    if let Some(lp) = sl.limit_price.as_ref() {
                        ", limit {lp}"
                    } else {
                        " (plain stop)"
                    }
                }
            }

            if let Some(g) = reviewed.geometry.as_ref() {
                div { class: "mt-2 rounded bg-white p-2 text-xs",
                    p { class: "mb-1 font-semibold text-slate-600",
                        "Recomputed from the prices above — not copied from the form"
                    }
                    p { class: "font-mono",
                        "risk/unit {g.risk_per_unit} · reward/unit {g.reward_per_unit}"
                    }
                    p { class: "font-mono",
                        if let Some(rr) = g.risk_reward {
                            "R:R {rr}"
                        } else {
                            "R:R — (stop is at or through the entry price)"
                        }
                    }
                    if let Some(loss) = reviewed.max_loss {
                        p { class: "font-mono", "worst case at the stop {loss}" }
                    }
                    if let Some(n) = reviewed.estimated_notional {
                        p { class: "font-mono text-slate-500",
                            "estimated notional {n} (the server uses a live quote and may differ)"
                        }
                    }
                    if let Some(w) = geometry_warning(g) {
                        p { class: "mt-1 rounded bg-red-50 p-1 text-red-800", role: "status", "{w}" }
                    }
                }
            }

            div { class: "mt-3 flex gap-2",
                button {
                    r#type: "button",
                    disabled: matches!(phase, TicketPhase::Submitting(_)),
                    class: "rounded-md border border-slate-300 px-3 py-1.5 text-sm text-slate-700 hover:bg-slate-100 disabled:opacity-50",
                    onclick: move |_| on_back_to_edit.call(()),
                    "Back to edit"
                }
                button {
                    // Never type="submit".
                    r#type: "button",
                    disabled: confirm_disabled(&phase),
                    class: "rounded-md bg-emerald-600 px-3 py-1.5 text-sm font-semibold text-white hover:bg-emerald-700 disabled:opacity-50",
                    onclick: move |_| on_confirm.call(()),
                    "{confirm_label(&phase)}"
                }
            }
        }
    }
}

/// The resolved outcome. Never auto-dismisses: it clears only when the
/// operator presses the button.
#[component]
fn OutcomePanel(outcome: SubmitOutcome, on_dismiss: EventHandler<()>) -> Element {
    let (title, class) = outcome_headline(&outcome);
    rsx! {
        div { class: "mt-4 rounded-md p-3 text-sm {class}", role: "status",
            p { class: "font-semibold", "{title}" }
            if let Some(detail) = outcome_detail(&outcome) {
                p { class: "mt-1 font-mono text-xs", "{detail}" }
            }
            match &outcome {
                SubmitOutcome::Placed { client_order_id, broker_order_id } => rsx! {
                    p { class: "mt-1 font-mono text-xs",
                        "order id {client_order_id} · broker {broker_order_id}"
                    }
                },
                SubmitOutcome::Duplicate { client_order_id, .. } => rsx! {
                    p { class: "mt-1 font-mono text-xs", "order id {client_order_id}" }
                },
                SubmitOutcome::Rejected { violations, .. } => rsx! {
                    ul { class: "mt-2 space-y-1",
                        // EVERY violation. The risk engine is not fail-fast and
                        // a 422 routinely carries several.
                        for v in violations.iter() {
                            li { key: "{violation_key(v)}", class: "text-xs",
                                span { class: "font-mono font-semibold", "{v.code}" }
                                " — "
                                // A text node, never dangerous_inner_html.
                                "{v.message}"
                            }
                        }
                    }
                },
                SubmitOutcome::BadClientOrderId { message } => rsx! {
                    p { class: "mt-1 text-xs", "{message}" }
                },
                _ => rsx! {},
            }
            button {
                r#type: "button",
                class: "mt-3 rounded-md border border-current px-3 py-1 text-xs font-semibold",
                onclick: move |_| on_dismiss.call(()),
                "Start a new order"
            }
        }
    }
}
```

Add to `services/web-ui/src/components/mod.rs`, alongside the existing module
declarations and keeping their ordering:

```rust
pub mod order_ticket;
```

Two version-adaptation notes, in the same spirit as Branch 2's `Memo` →
`ReadSignal` note. If `e.checked()` is not available on this Dioxus version's
form event, use `e.value() == "true"` — Dioxus reports a checkbox's state in
`value`. If `match` inside `rsx!` does not accept `rsx! {}` arms in this
version, replace the `match` in `OutcomePanel` with a chain of
`if let Some(...) = ...` blocks over the same variants. **Adapt the call site,
never the prop types** — `ReadSignal<T>` down and `EventHandler<T>` up is the
rule those types exist to enforce.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server order_ticket`
Expected: PASS, 11 tests.

- [ ] **Step 5: Build both targets and run the whole suite**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 6: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

Note: the component is not mounted yet — Task 8 does that. It is `pub` in a
library crate, so `dead_code` does not fire in the interim.

```bash
git add services/web-ui/src/components/order_ticket.rs \
        services/web-ui/src/components/mod.rs
git commit -m "feat(web-ui): the order ticket component (edit + review + outcome)

Owns the draft and nothing else: the phase, the idempotency key, the
double-submit guard and the network call all live outside it, so the guard
has one home and the reviewed snapshot can never be substituted from a live
form. ReadSignal down, EventHandler up; on_confirm carries no payload
precisely so the request sent is the snapshot in the phase.

There is no <form> element on this screen. Dioxus 0.7.9 does not intercept
submits and the rsx prevent_default attribute is a deprecated no-op -- that
was a live password-in-the-URL bug on the login screen -- so the element is
removed rather than defended against. Every button is type=button.

Inputs freeze the moment the order is under review. The review panel shows
what will ACTUALLY be sent, including the crypto GTC coercion by name
(finding I4), with geometry recomputed rather than echoed. A 422 renders
EVERY violation as a text node, keyed on content, and never auto-dismisses.
A 200 duplicate is styled as a success. An ambiguous 502 says the order MAY
have reached the broker instead of claiming it did not."
```

---

### Task 8: Mount the ticket on `/trading`, own the phase, and wire the submission

The parent takes the four responsibilities the component deliberately does not
have: it owns the phase signal, it mints (via `state::review`), it runs the
**synchronous double-submit guard**, and it makes the network call. `/trading`
stops being read-only, so this task also corrects every doc comment and badge
that says otherwise.

**`SUBMIT_ENABLED=false` (spec finding I5).** When core-api is disarmed it
mounts an empty router, so `POST /orders` — and `GET /orders`, `/positions`,
`/account/equity` and all of `/admin/*` — simply 404. `GET /capabilities`
reports `submit_enabled`, so the ticket is replaced by an explicit banner rather
than rendered as a button that 404s. An **unknown** capability state (still
loading, or the fetch failed) shows the ticket: claiming trading is disarmed
when it may be armed is its own kind of wrong, and matches the posture
`components/capabilities.rs::disarmed_notice` already takes.

**Files:**
- Modify: `services/web-ui/src/screens/trading.rs:1-56` (module doc + imports)
- Modify: `services/web-ui/src/screens/trading.rs:177-199` (hooks)
- Modify: `services/web-ui/src/screens/trading.rs:227-274` (handlers + render)
- Modify: `services/web-ui/src/trading/mod.rs` (the "Nothing in this module can place…" paragraph)
- Modify: `services/web-ui/src/csrf.rs:27` (remove the `#[allow(dead_code)]`)
- Modify: `services/web-ui/README.md` (the `/trading` bullet)
- Test: `services/web-ui/src/screens/trading.rs` (add to the existing `mod tests`)

**Interfaces:**
- Consumes: `crate::components::order_ticket::OrderTicket` (Task 7), `crate::order::state::{self, SubmitOutcome, TicketPhase}` (Task 5), `crate::order::ticket::{OrderDraft, instrument_choices}` (Task 4), `crate::api::place_order` (Task 6), `crate::csrf::use_csrf_token` (Branch 1).
- Produces: `crate::screens::trading::ticket_hidden_reason(submit_enabled: Option<bool>) -> Option<&'static str>`, and the mounted ticket.

- [ ] **Step 1: Write the failing test**

Add to the existing `#[cfg(test)] mod tests` block at the bottom of
`services/web-ui/src/screens/trading.rs`:

```rust
    #[test]
    fn a_disarmed_deployment_replaces_the_ticket_with_an_explanation() {
        // Spec finding I5: SUBMIT_ENABLED=false mounts an empty router, so
        // POST /orders 404s along with every read endpoint. A ticket that
        // renders a live-looking button over a 404 is worse than no ticket.
        let reason = ticket_hidden_reason(Some(false)).expect("a reason");
        assert!(reason.to_lowercase().contains("disarmed"), "{reason}");
    }

    #[test]
    fn an_armed_deployment_shows_the_ticket() {
        assert_eq!(ticket_hidden_reason(Some(true)), None);
    }

    #[test]
    fn an_unknown_capability_state_shows_the_ticket_rather_than_claiming_disarmed() {
        // Still loading, or GET /capabilities failed. Claiming trading is
        // disarmed when it may be armed is its own kind of wrong -- the same
        // posture components/capabilities.rs::disarmed_notice already takes.
        // If it really is disarmed, core-api answers 404 and the outcome panel
        // says so.
        assert_eq!(ticket_hidden_reason(None), None);
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p web-ui --no-default-features --features server trading::tests`
Expected: FAIL — `cannot find function 'ticket_hidden_reason' in this scope`.

- [ ] **Step 3: Correct the module doc and imports**

In `services/web-ui/src/screens/trading.rs`, replace lines 1-7 (the opening of
the module doc):

```rust
//! The `/trading` screen: a positions panel and an orders blotter, both
//! **read-only**.
//!
//! Nothing here places, modifies, cancels, or closes an order. The order
//! ticket is SP3 Branch 3; per-row Close and Cancel-open-orders are Branch 4.
//! The panels are built now so those affordances attach to rows that already
//! show the right numbers.
```

with:

```rust
//! The `/trading` screen: the order ticket, a positions panel, and an orders
//! blotter.
//!
//! **This screen can move money.** The ticket
//! (`crate::components::order_ticket`) places real orders through
//! `POST /orders`. Per-row Close and Cancel-open-orders are still Branch 4,
//! and the admin panic screen is Branch 5 — nothing here modifies, cancels, or
//! closes an existing order.
//!
//! **This component owns the ticket's phase, and that is deliberate.** The
//! ticket component owns only the draft. Minting the idempotency key
//! (`order::state::review`), the synchronous double-submit guard
//! (`order::state::begin_submit`), and the network call all happen here, so
//! there is exactly one place a submission can start. The guard is the FIRST
//! statement of `on_confirm`, before any `spawn` — a `disabled:` attribute
//! only takes effect after a re-render, so two clicks in one animation frame
//! both see an enabled button.
```

Then add to the import block (after `use crate::components::NavHeader;`),
keeping the existing ordering style:

```rust
use crate::components::order_ticket::OrderTicket;
use crate::csrf::use_csrf_token;
use crate::order::state::{self, SubmitOutcome, TicketPhase};
use crate::order::ticket::{instrument_choices, OrderDraft};
```

- [ ] **Step 4: Add the capability gate helper**

In `services/web-ui/src/screens/trading.rs`, insert just before
`#[component] pub fn Trading()`:

```rust
/// Why the order ticket is not being shown, or `None` to show it.
///
/// Spec finding I5: with `SUBMIT_ENABLED=false` core-api mounts an empty
/// router, so `POST /orders` 404s along with every read endpoint on this
/// screen. Rendering a live-looking ticket over that is worse than rendering
/// none.
///
/// An **unknown** state (`None` — still loading, or `GET /capabilities`
/// failed) shows the ticket. Claiming trading is disarmed when it may be armed
/// is its own kind of wrong, and it is the posture
/// `components::capabilities::disarmed_notice` already takes. If it really is
/// disarmed, core-api answers 404 and the outcome panel says so precisely.
pub fn ticket_hidden_reason(submit_enabled: Option<bool>) -> Option<&'static str> {
    match submit_enabled {
        Some(false) => Some(
            "Trading is disarmed on this deployment — the order, position, \
             account, and admin endpoints are not mounted, so no order can be \
             placed from here.",
        ),
        _ => None,
    }
}
```

- [ ] **Step 5: Add the hooks**

In `services/web-ui/src/screens/trading.rs`, replace the opening of the
`Trading` component (currently lines 178-184):

```rust
    let instruments: Vec<String> = INSTRUMENTS.iter().map(|s| s.to_string()).collect();
    let (market, status) = use_live(instruments);

    let orders_res = use_server_future(api::orders)?;
    let positions_res = use_server_future(api::positions)?;
    let ledger_res = use_server_future(api::ledger_positions)?;
```

with:

```rust
    let instruments: Vec<String> = INSTRUMENTS.iter().map(|s| s.to_string()).collect();
    let (market, status) = use_live(instruments);

    // These three hooks run before the `?`s below, which can early-return on
    // suspense: the ticket's phase, the instrument list it is reviewed
    // against, and this session's CSRF token.
    //
    // `use_csrf_token` returns None while loading, if the fetch failed, AND
    // permanently when AUTH_ENABLED=false (core-api never mounts /auth/csrf in
    // that mode, and enforces no CSRF check either). None therefore warns and
    // does NOT disable submission — see `api::csrf_header_value`.
    let mut phase = use_signal(|| TicketPhase::Editing);
    let choices = use_hook(instrument_choices);
    let csrf = use_csrf_token();

    let orders_res = use_server_future(api::orders)?;
    let positions_res = use_server_future(api::positions)?;
    let ledger_res = use_server_future(api::ledger_positions)?;
    let caps_res = use_server_future(api::capabilities)?;
```

- [ ] **Step 6: Add the capability memo and the four handlers**

In `services/web-ui/src/screens/trading.rs`, insert immediately after the
existing `let live_partial = use_memo(move || market().partial);` line and
before `let (label, badge_class) = status_label(status());`:

```rust
    // `Some(false)` = core-api says trading is disarmed; `None` = we do not
    // know yet, which is a different fact and must not read as disarmed.
    let submit_enabled = use_memo(move || caps_res().and_then(|r| r.ok()).map(|c| c.submit_enabled));

    // Every ticket transition is owned here, not in the component: the phase
    // is the single place a submission can begin.
    let review_choices = choices.clone();
    let on_review = move |draft: OrderDraft| {
        // `state::review` mints a FRESH client_order_id on every call, and the
        // draft holds none — so an edit can never carry a stale key forward.
        // core-api's duplicate branch echoes the prior order for a reused key
        // without comparing bodies (submit/http.rs:392-406), which would
        // silently drop the new order.
        if let Ok(reviewed) = state::review(&draft, &review_choices) {
            phase.set(TicketPhase::Reviewing(reviewed));
        }
        // An Err means the draft did not validate. The ticket already renders
        // those issues live and disables its own Review button, so there is
        // nothing to surface here.
    };

    let on_back_to_edit = move |_: ()| {
        let mut p = phase.write();
        state::back_to_edit(&mut p);
    };

    let submit_token = csrf.clone();
    let on_confirm = move |_: ()| {
        // THE DOUBLE-SUBMIT GUARD — the first statement, synchronous, before
        // any `spawn` or `.await`. Two clicks in one animation frame both see
        // an enabled button because `disabled:` only applies after a
        // re-render; this read-and-set is what makes the second one a no-op.
        // The write guard is scoped so it is dropped before the spawn.
        let started = {
            let mut p = phase.write();
            state::begin_submit(&mut p)
        };
        let Some(reviewed) = started else {
            return;
        };
        let token = submit_token.clone();
        spawn(async move {
            // `reviewed.request` is the snapshot frozen at review time —
            // never re-read from the live draft, which is also disabled.
            let outcome = match api::place_order(reviewed.request.clone(), token).await {
                Ok(o) => o,
                // The server fn refused (the same-origin guard) or the call
                // never completed. Either way the order's fate is unknown, so
                // the outcome must permit a retry with the SAME key rather
                // than claim nothing happened.
                Err(_) => SubmitOutcome::Unreachable,
            };
            let mut p = phase.write();
            state::settle(&mut p, outcome);
        });
    };

    let on_dismiss = move |_: ()| {
        let mut p = phase.write();
        state::back_to_edit(&mut p);
    };
```

- [ ] **Step 7: Render the ticket and drop the READ ONLY badge**

In `services/web-ui/src/screens/trading.rs`, delete the `READ ONLY` badge
(currently lines 236-238) — the screen is no longer read-only:

```rust
                    span { class: "rounded bg-slate-200 px-2 py-0.5 text-xs font-semibold text-slate-700",
                        "READ ONLY"
                    }
```

Then insert the ticket immediately before the `PositionsPanel { ... }` block:

```rust
                if let Some(reason) = ticket_hidden_reason(submit_enabled()) {
                    div {
                        class: "mb-6 rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                        role: "status",
                        "{reason}"
                    }
                } else {
                    div { class: "mb-6",
                        OrderTicket {
                            phase: ReadSignal::from(phase),
                            csrf_available: csrf.is_some(),
                            on_review,
                            on_back_to_edit,
                            on_confirm,
                            on_dismiss,
                        }
                    }
                }
```

If `ReadSignal::from(phase)` does not typecheck against this Dioxus version's
`Signal<T>` → `ReadSignal<T>` conversion, adapt **the call site** — do not
change `OrderTicket`'s prop to a writable `Signal`. `ReadSignal<T>` down is the
rule, and a writable signal handed to a child is exactly what it exists to
prevent. Likewise, if the rsx macro does not apply `.into()` to a named closure
passed as an `EventHandler` prop, inline the closure at the call site rather
than changing the prop type.

- [ ] **Step 8: Make `use_csrf_token` live**

In `services/web-ui/src/csrf.rs`, delete line 27 — the annotation above
`pub fn use_csrf_token`:

```rust
#[allow(dead_code)] // First caller lands in SP3 Branch 3 (the order ticket).
```

- [ ] **Step 9: Correct the pure-module doc**

In `services/web-ui/src/trading/mod.rs`, replace:

```rust
//! Nothing in this module can place, modify, cancel, or close an order. The
//! order ticket is SP3 Branch 3; Close and Cancel-open-orders are Branch 4.
```

with:

```rust
//! Nothing in this module can place, modify, cancel, or close an order — it is
//! the read-only merge logic behind the two panels, and it stays that way. The
//! order ticket landed in SP3 Branch 3 and lives in `crate::order` (pure) and
//! `crate::components::order_ticket` (UI); Close and Cancel-open-orders are
//! Branch 4.
//!
//! In particular, `blotter::merge_orders` is deliberately NOT given an
//! optimistic "pending" row for a just-submitted order. Its merge is a
//! `ts_ns` comparison, so a fabricated client-side timestamp would either
//! suppress the real `order.update` frame (if it were in the future) or render
//! invisibly (if in the past). The websocket picks the order up the moment
//! core-api accepts it, which is the correct source.
```

- [ ] **Step 10: Run the tests to verify they pass**

Run: `cargo test -p web-ui --no-default-features --features server trading::tests`
Expected: PASS — the three new tests plus the eleven that were already there.

- [ ] **Step 11: Build both targets and run the whole suite**

Run: `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
Expected: exit 0.

Run: `cargo test -p web-ui --no-default-features --features server`
Expected: PASS.

- [ ] **Step 12: Document the screen**

In `services/web-ui/README.md`, replace the `/trading` bullet's first paragraph:

```markdown
- `/trading` (behind `RequireAuth`) — the read-only order-path panels
  (`src/screens/trading.rs`): an account-wide positions panel and an orders
  blotter. **Read-only** — nothing on this screen places, modifies, cancels,
  or closes an order; the order ticket is SP3 Branch 3 and Close /
  Cancel-open-orders is Branch 4. Seeded from `GET /orders`,
  `GET /positions`, and `GET /positions/ledger` and overlaid with live
  gateway `order.update` / `position.update` frames (`src/trading/`, pure and
  unit-tested).
```

with:

```markdown
- `/trading` (behind `RequireAuth`) — the order path
  (`src/screens/trading.rs`): an **order ticket**, an account-wide positions
  panel, and an orders blotter. Close / Cancel-open-orders is SP3 Branch 4 and
  the admin panic screen is Branch 5, so nothing here modifies, cancels, or
  closes an existing order. The panels are seeded from `GET /orders`,
  `GET /positions`, and `GET /positions/ledger` and overlaid with live gateway
  `order.update` / `position.update` frames (`src/trading/`, pure and
  unit-tested).

  **The ticket can move money**, and is built for that:
  - **Review then confirm.** The reviewed order is snapshotted by value and
    every input freezes, so what is confirmed is exactly what was read. The
    confirm affordance is an inline panel (Dioxus 0.7.9 ships no focus trap);
    there is no `<form>` element on the screen and every button is
    `type="button"`, so Enter can never place an order.
  - **Client-minted idempotency key.** Every review mints a fresh
    `capy-<uuid>` `client_order_id` (`src/order/id.rs`); a retry after an
    ambiguous failure re-sends the **identical** key, which is what makes
    core-api's `ON CONFLICT` dedup return `200 {"duplicate": true}` instead of
    placing a second live order. A duplicate is a **success**. The key is never
    reused across an edit — core-api's duplicate branch echoes the prior order
    without comparing request bodies.
  - **The double-submit guard is a synchronous read-and-set of the phase**
    (`order::state::begin_submit`), run before any `spawn`. A `disabled:`
    attribute alone is not a guard: it only takes effect after a re-render.
  - **`time_in_force` is derived, displayed, and sent.** core-api silently
    coerces crypto to `gtc` on the way to Alpaca while storing the
    pre-mapping value in its audit row; the review panel names the coercion
    and the request carries the derived value, so the DB echo tells the truth.
  - **Validation is advisory and never stricter than the server.** It mirrors
    `well_formed` and `bracket_legs` only; marketability, quote freshness,
    size caps and shortability all need server-only state. A 422 renders
    **every** violation — the risk engine is not fail-fast — as text nodes,
    and never auto-dismisses.
  - Instruments come from the registry embedded in `crates/contracts` (all
    five), not from `dashboard.rs`'s three-instrument websocket subscribe
    const.
```

- [ ] **Step 13: Lint and commit**

Run: `cargo fmt --all --check` then `cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0. Bare, never piped.

```bash
git add services/web-ui/src/screens/trading.rs \
        services/web-ui/src/trading/mod.rs \
        services/web-ui/src/csrf.rs \
        services/web-ui/README.md
git commit -m "feat(web-ui): mount the order ticket on /trading

/trading can now place orders, so the READ ONLY badge and every doc comment
claiming otherwise are corrected.

The screen owns the ticket's phase and the component owns only the draft:
minting (state::review), the synchronous double-submit guard
(state::begin_submit) and the network call all happen here, so there is
exactly one place a submission can begin. The guard is the FIRST statement
of on_confirm, before any spawn -- disabled: only takes effect after a
re-render, so two clicks in one frame both see an enabled button. The
request sent is the snapshot frozen at review time.

use_csrf_token gets its first caller (its dead_code allow is removed) and
a None token warns rather than blocking: with AUTH_ENABLED=false
/auth/csrf is never mounted and core-api requires no token.

SUBMIT_ENABLED=false replaces the ticket with an explanation (finding I5);
an UNKNOWN capability state still shows it, because claiming trading is
disarmed when it may be armed is its own kind of wrong."
```

---

## Live verification

**This branch does not end at a green test suite. It ends with a real paper
order placed through the Dioxus UI and confirmed against the broker.** Do this
after Task 8 and before requesting review.

**Use a local core-api plus `dx serve`. Do not use Docker/k3d/Tilt for this** —
that path has stalled agents three separate times in this repo, and none of it
is needed: web-ui talks to core-api over `CORE_API_URL`, and core-api talks to
Alpaca paper directly.

- [ ] **1. Start Postgres**

```bash
docker run -d --rm --name capy-ticket-pg \
  -e POSTGRES_PASSWORD=capy -e POSTGRES_USER=capy -e POSTGRES_DB=capy \
  -p 5433:5432 postgres:16
```

- [ ] **2. Start core-api, armed, against Alpaca paper**

Read the paper credentials from the repo's tracked env file — **never** paste
them into a command that gets committed, logged, or echoed into the transcript,
and never `git add` anything containing them.

```bash
DATABASE_URL=postgres://capy:capy@localhost:5433/capy \
AUTH_ENABLED=false \
SUBMIT_ENABLED=true \
RECONCILE_ENABLED=true \
cargo run -p core-api
```

`AUTH_ENABLED=false` is deliberate: it is exactly the deployment shape that
makes `use_csrf_token()` return `None` forever, so this run also verifies
settled decision 5 — the ticket must warn and still submit.

- [ ] **3. Serve the UI**

```bash
CORE_API_URL=http://localhost:8080 dx serve --package web-ui
```

- [ ] **4. Place a real paper order**

Open the served URL, go to `/trading`, and place a **crypto** order —
`BTC-USD.X`, `buy`, `market`, quantity `0.001`. Crypto trades around the clock,
so it fills in the same session regardless of the equity market calendar.

Confirm each of these on screen, and report what actually rendered:

- The CSRF warning line is present (auth is off) and the **Review order button
  still works**.
- The review panel shows `time_in_force: gtc` **and** the coercion note naming
  `day` and crypto — even though the form's time-in-force select says `day`.
  This is finding I4 verified end to end.
- The `client_order_id` shown starts with `capy-` and is a lowercase hyphenated
  UUID.
- Every input is greyed out while the review panel is open.
- Confirming produces "Order placed." with a broker order id.
- The order appears in the blotter below within a second or two, via the
  websocket — no page reload.

- [ ] **5. Confirm against the broker, with the right account**

**The `mcp__alpaca__*` connector is a DIFFERENT Alpaca account from the paper
credentials in this repo's env file.** Checking there proves nothing. Query the
broker with the same credentials core-api used:

```bash
curl -s -H "APCA-API-KEY-ID: $APCA_API_KEY_ID" \
        -H "APCA-API-SECRET-KEY: $APCA_API_SECRET_KEY" \
  "https://paper-api.alpaca.markets/v2/orders?status=all&limit=5" \
  | python3 -m json.tool
```

Confirm the newest order's `client_order_id` is **byte-identical** to the id the
review panel displayed. That single equality is the whole idempotency
guarantee: it proves the browser's key reached the broker intact and can be
replayed.

- [ ] **6. Verify the duplicate path is a success, not an error**

Re-send the identical request with the same key, directly, and confirm core-api
answers `200` with `"duplicate": true` — and that **no second order** appears at
the broker:

```bash
curl -s -i -X POST http://localhost:8080/orders \
  -H 'content-type: application/json' \
  -d '{"instrument_id":"BTC-USD.X","side":"buy","order_type":"market",
       "qty":"0.001","time_in_force":"gtc",
       "client_order_id":"<the id from step 4>"}'
```

Then re-run step 5's broker query and confirm the order count is unchanged.

- [ ] **7. Verify a rejection renders every violation**

In the UI, place an order the risk engine will reject on multiple counts — for
example a `limit` order on `AAPL.US` with quantity `0` and no limit price — and
confirm the outcome panel lists **more than one** violation, each as plain text,
and that it does not disappear on its own.

If any step cannot be completed, **say so plainly and say which** — do not
report the branch as verified. A stalled Docker daemon, an out-of-credits
broker account, or a closed market are all real answers; a claimed pass is not.

## Not in this branch

- **Per-row Close and Cancel-open-orders** — SP3 **Branch 4**. Branch 2's
  positions panel already renders the ledger quantity a Close would act on, but
  no Close affordance and no `POST /positions/{id}/close` call exists yet.
  `POST /positions/{id}/cancel-orders` returns **200 even when `failed > 0`**,
  which that branch must treat as an error state.
- **The admin panic screen** — SP3 **Branch 5**, blocked on finding I9:
  `/admin/panic` runs `cancel_all` *then* `flatten_all`, and
  `admin/cancel.rs:44` cancels account-wide **including the broker-held
  bracket/OCO legs that are the only protection for every bot position**
  (CLAUDE.md principle #6). If the flatten then partially fails, those positions
  are naked and the endpoint still returns 200.
- **An optimistic "pending" blotter row** and therefore `order/merge.rs`
  (settled decision 7). `trading/blotter.rs::merge_orders` is a `ts_ns`
  comparison; a fabricated client-side timestamp would either suppress the real
  `order.update` frame or render invisibly.
- **`oto`, `oco`, and `otoco` order classes** (settled decision 8). `oto` in
  particular is excluded because the server does *not* validate its legs, so a
  client that did would be stricter than the server.
- **A request-body fingerprint comparison on core-api's duplicate branch.** The
  `HAZARD` comment at `submit/http.rs:392-406` names it as the known fix and
  defers it — canonical serialization and comparison semantics deserve their own
  slice. This branch works around it by reminting on every edit, which is what
  that comment instructs any client-minting caller to do.
- **The observability additions the spec lists** — an `x-request-id` threaded
  browser → server fn → core-api → broker, an operator identity column on
  `order_submissions`, and persisting the *mapped* broker body alongside the
  pre-mapping echo. All are core-api changes and this branch touches no
  core-api code. The ticket partially closes the third one for time-in-force by
  sending the derived value, but the general gap remains.
- **An `auth_enabled` flag on `GET /capabilities`.** Research B8 notes there is
  no direct way on the wire to tell "CSRF genuinely required but the token is
  missing" from "CSRF not required here". Settled decision 5's warn-don't-block
  design makes the distinction unnecessary for this branch: the server decides,
  and a 403 says so.
- **Extracting the duplicated `use_live` hook.** `screens/dashboard.rs` and
  `screens/trading.rs` each carry their own copy of the `#[cfg]`-paired
  gateway-connection hook. Branch 2 chose not to extract it; this branch adds no
  third copy, so the case for extracting has not changed.

## Risks / open questions

Stated so a reviewer is not surprised by them.

1. **Task 1 is a genuine spike and it can fail.** The manifest evidence says
   `uuid/js` is the right lever, and `uuid` 1.23.4's wasm rng module is an
   explicit `compile_error!` listing `js`, `rng-getrandom`, and `rng-rand` as
   the accepted backends — but that is a reading, not a build. If both the
   preferred path and the written-out `web_sys` fallback fail, the branch is
   **blocked and must be escalated**. Moving minting to the server is not an
   option: it silently destroys the replay guarantee, and the failure would
   only ever surface as a duplicated live order.

2. **A missing CSRF token is a warning, not a block, and that is a judgment
   call.** It is the right one for this repo — every current overlay leaves
   `WEB_UI_PUBLIC_ORIGIN` unset and dev runs with `AUTH_ENABLED=false`, so
   blocking would mean a permanently dead button — but a reviewer who disagrees
   should say so now rather than after it ships. The mitigations are that
   `require_same_origin` still runs unconditionally and core-api still refuses a
   tokenless mutating request wherever a token is required.

3. **`Signal<T>` → `ReadSignal<T>` and closure → `EventHandler<T>` conversions
   were not verified against the vendored Dioxus 0.7.9 source.** Task 8 uses
   `ReadSignal::from(phase)` and named closures, and instructs the implementer
   to adapt the *call site* rather than the prop types if either is wrong.

4. **`e.checked()` on the bracket checkbox was not verified** against this
   Dioxus version's `FormData`. Task 7 names `e.value() == "true"` as the
   substitute.

5. **The client's instrument list is baked into the WASM bundle at build
   time.** A web-ui and a core-api deployed from different commits can disagree
   about which instruments exist. Operational, not structural, and it fails
   safe: a stale bundle offers an instrument core-api rejects with
   `unknown_instrument`.

6. **The ticket offers all five registry instruments but the websocket
   subscribes to only three** (`dashboard.rs`'s `INSTRUMENTS` = `BTC-USD.X`,
   `AAPL.US`, `SPY.US`). An order on `SOXL.US` or `ETH-USD.X` therefore has no
   live quote on this page. Nothing in this branch depends on a quote — the
   client mirrors no quote-dependent validator — but a future review panel that
   wanted to show the touch would hit this gap.

7. **`GET /capabilities` is now fetched twice per `/trading` render** — once by
   `NavHeader` for the paper/live badge and once by this screen for the
   `submit_enabled` gate. Two cheap GETs against a local endpoint; sharing them
   would mean lifting the fetch into a context provider, which is a bigger
   change than the duplication costs.

8. **The estimated notional shown in the review panel can differ from the one
   the server applies its size caps to.** The server's reference-price
   precedence is `limit_price` → quote mid → `stop_price`; the browser has no
   quote, so a market order shows no estimate at all and a stop order uses the
   stop. It is labelled "estimated" and the server remains authoritative, but an
   operator who reads it as the exact figure the size cap sees will occasionally
   be surprised.

9. **A 502 is genuinely ambiguous and no client can resolve it.**
   `submit_order` marks the submission `failed` and returns 502 on *any*
   `place_order` error, including a timeout where the order did reach Alpaca.
   The ticket's answer is to say "MAY have reached the broker", point at the
   blotter, and offer a retry with the identical key — which the duplicate
   branch makes safe. That is the best available answer, not a complete one.

