# SP3 Branch 5 — Admin Panic Screen Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A role-gated `/admin/panic` screen that fires the emergency sweep behind a typed-phrase confirmation, and — far more importantly — renders its answer honestly, with `unprotected[]` first and largest.

**Architecture:** Two pure WASM-safe modules under `services/web-ui/src/admin/` (`panic.rs` for response classification, `confirm.rs` for the typed-phrase + in-flight state machine), one `#[server]` proxy, and one screen on its own route. No core-api change — I9 already shipped the server half.

**Tech Stack:** Rust, Dioxus 0.7.9 fullstack (SSR + hydrate), Tailwind v4.

**Spec:** `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md` — the **Branch 5** section (lines 405-432), plus finding **I9** for what the server now guarantees.

**Base:** `main` @ `60d9cd3`. Branch: `sp3-b5-admin-panic` (already created).

---

## What the server actually returns — verified against `60d9cd3`

Do not re-derive these. Every field name below was read from source.

**`POST /admin/panic`** answers with **the same body** on success and failure
(`admin/http.rs`, `panic_status`):

```jsonc
{
  "canceled":  [ { "broker_order_id": "...", "status": "canceled" } ],
  "flattened": [ { "instrument_id": "BTC-USD.X", "qty": "0.001",
                   "status": "accepted", "broker_order_id": "..." } ],  // broker_order_id nullable
  "errors":    [ { "scope": "flatten", "instrument_id": "BTC-USD.X",   // instrument_id nullable
                   "error": "..." } ],
  "unprotected": [ "BTC-USD.X" ]                                        // always present, [] when clean
}
```

- **200** when `errors` is empty, **500** when it is not — `panic_status`.
  `207 Multi-Status` was considered and **rejected** because it is a 2xx, so
  `response.ok` stays true — the exact failure mode the status exists to
  remove. **A non-2xx here means "read the body", not "opaque failure".** A
  screen that renders 500 generically throws away the only report of what is
  now unprotected.
- **409** for a refused concurrent sweep, body
  `{"code": "panic_in_progress", "error": "<long operator-facing message>"}`
  (`panic_busy_response`). **Informational — this request did NOTHING.** It
  must not read as a disaster.
- `errors[].scope` is one of `"cancel"`, `"flatten"`, `"flatten_shortfall"`,
  or `"panic_task"` (`admin/panic_report.rs::fold_panic`, plus the JoinError
  branch). `"flatten_shortfall"` means the close *was* submitted but fell
  materially short, so the remainder has no stop — filed under `unprotected`
  in addition to `flattened`.
- `unprotected` carries **instrument ids only**; the reason for each is in
  `errors` under the same `instrument_id`. Deliberate — duplicating it would
  create two places to keep in sync.

**Gating:** `GET /capabilities` returns `admin_available` (=
`submit_enabled && role == Some("admin")`, `core-api/src/capabilities.rs`).

---

## Two settled decisions — do not re-litigate

### 1. This screen DOES render server-supplied error strings. That is deliberate.

Every other surface in this app carries a hard rule: core-api's error strings
never reach a screen, because its envelope embeds internal state. **This screen
is the exception**, and the spec requires it: *"`errors[]` renders beneath it,
every entry, as text nodes."*

Why the exception is correct here:

- It is **role-gated to admin** on a **single-operator platform** (CLAUDE.md
  #9). The only person who can reach it is the person who owns the account.
- It is the **emergency** screen. Its entire job is to tell that operator
  exactly which positions may be sitting with no stop and why. Substituting a
  code for `"list_open_orders_for_symbol: connection refused to 10.0.0.5:443"`
  would remove the information the screen exists to deliver, at the worst
  possible moment.
- The 409's `error` is even more clearly intended for display: it is a written
  instruction telling the operator *not* to retry and to check the broker.

**What is NOT relaxed:** rendering as **text nodes only** — no
`dangerous_inner_html` anywhere on this screen, no exceptions. The injection
concern is real even when the disclosure concern is not. And **nothing is
logged**: `tracing` still carries only a literal path and a numeric status,
because logs are not admin-gated.

A reviewer will otherwise flag this as a leak; it is not. Equally, a reviewer
must flag it if any error entry is dropped, truncated, or summarised.

### 2. A dedicated route with a typed phrase, not a modal.

Per the spec's UI-architecture section: no overlay modals anywhere in this app
— Dioxus 0.7.9 ships **no focus trap**, and native `<dialog>` only gets modal
semantics via a JS `showModal()` call. The confirmation is a typed phrase on
the screen itself.

---

## Global Constraints

- **Money is never a float.** `qty` renders as the verbatim string it arrived
  as. No `f64`/`f32` anywhere under `admin/`.
- **One order path.** This branch adds no route to the broker; it proxies
  `POST /admin/panic` only.
- **Additive only.** No core-api change, no proto, topic, migration, or schema
  change.
- **No secrets in code, logs, or manifests.** See decision 1 for the precise
  scope of the display exception — it does not extend to logs.
- **No `use_server_future` anywhere under `services/web-ui/src/`.** Any one of
  them under the auth guard reintroduces a hydration crash that leaves every
  protected route permanently non-interactive. `grep` before shipping.
- **WASM green every task:**
  `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown`
- **Full gate every task:** `cargo test --workspace`;
  `cargo fmt --all --check` **run bare — piping it masks the exit code and a
  fmt-dirty commit reached main that way once**;
  `cargo clippy --workspace --all-targets -- -D warnings`.
- **Live paper verification is mandatory** (CLAUDE.md, Testing). Task 5.
- Conventional commits, one per task.

---

## File Structure

**Create:**
- `services/web-ui/src/admin/mod.rs` — module doc; the two pure modules below.
- `services/web-ui/src/admin/panic.rs` — wire types + `classify_panic_response`. Pure.
- `services/web-ui/src/admin/confirm.rs` — the typed-phrase + in-flight state machine. Pure.
- `services/web-ui/src/screens/admin_panic.rs` — the screen.

**Modify:**
- `services/web-ui/src/lib.rs` — declare `pub mod admin;`
- `services/web-ui/src/api.rs` — one `#[server]` fn.
- `services/web-ui/src/app.rs` — the route.
- `services/web-ui/src/components/mod.rs` — nav entry, gated on `admin_available`.
- `services/web-ui/src/screens/mod.rs` — declare the screen.

---

## Task 1: pure wire types + response classification

**Files:**
- Create: `services/web-ui/src/admin/mod.rs`, `services/web-ui/src/admin/panic.rs`
- Modify: `services/web-ui/src/lib.rs`

**Interfaces produced:**
`CanceledItem`, `FlattenedItem`, `ErrorItem`, `PanicReport`, `PanicOutcome`,
`classify_panic_response(status: u16, body: &str) -> PanicOutcome`.

- [ ] **Step 1: Write the failing tests**

Create `services/web-ui/src/admin/panic.rs` with only:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    const CLEAN: &str = r#"{"canceled":[],"flattened":[{"instrument_id":"BTC-USD.X","qty":"0.001","status":"accepted","broker_order_id":"b1"}],"errors":[],"unprotected":[]}"#;

    const UNPROTECTED: &str = r#"{"canceled":[{"broker_order_id":"o1","status":"canceled"}],"flattened":[],"errors":[{"scope":"flatten","instrument_id":"BTC-USD.X","error":"place_order: 403 forbidden"}],"unprotected":["BTC-USD.X"]}"#;

    #[test]
    fn a_clean_sweep_reports_what_it_closed_and_nothing_unprotected() {
        let out = classify_panic_response(200, CLEAN);
        match out {
            PanicOutcome::Swept(r) => {
                assert!(r.unprotected.is_empty());
                assert_eq!(r.flattened.len(), 1);
                assert_eq!(r.flattened[0].qty, "0.001");
            }
            other => panic!("expected Swept, got {other:?}"),
        }
    }

    #[test]
    fn a_five_hundred_is_parsed_for_its_body_not_treated_as_opaque() {
        // The whole reason panic_status answers 500 rather than 207: a 2xx
        // would leave response.ok true. A screen that renders 500 as a generic
        // error throws away the only report of what is now unprotected.
        let out = classify_panic_response(500, UNPROTECTED);
        match out {
            PanicOutcome::Swept(r) => {
                assert_eq!(r.unprotected, vec!["BTC-USD.X".to_string()]);
                assert_eq!(r.errors.len(), 1);
                assert_eq!(r.errors[0].scope, "flatten");
            }
            other => panic!("a 500 must still be parsed: {other:?}"),
        }
    }

    #[test]
    fn a_report_knows_whether_anything_is_unprotected() {
        let clean = match classify_panic_response(200, CLEAN) {
            PanicOutcome::Swept(r) => r,
            o => panic!("{o:?}"),
        };
        let bad = match classify_panic_response(500, UNPROTECTED) {
            PanicOutcome::Swept(r) => r,
            o => panic!("{o:?}"),
        };
        assert!(!clean.has_unprotected());
        assert!(bad.has_unprotected());
    }

    #[test]
    fn a_four_oh_nine_is_informational_and_carries_the_servers_instruction() {
        // "this request did NOTHING" -- it must not read as a disaster, and
        // the server's message is a written instruction to the operator.
        let body = r#"{"code":"panic_in_progress","error":"a panic sweep has been running for 12s; this request did NOTHING."}"#;
        match classify_panic_response(409, body) {
            PanicOutcome::AlreadyRunning { message } => {
                assert!(message.contains("did NOTHING"), "{message}");
            }
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
    }

    #[test]
    fn a_four_oh_nine_with_an_unreadable_body_still_says_nothing_happened() {
        // The status alone carries the load-bearing fact.
        match classify_panic_response(409, "not json") {
            PanicOutcome::AlreadyRunning { message } => assert!(!message.is_empty()),
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
    }

    #[test]
    fn an_unreadable_success_body_is_never_reported_as_a_clean_sweep() {
        // We cannot prove nothing is unprotected. Claiming a clean sweep here
        // would be the single most dangerous lie this screen could tell.
        for status in [200u16, 500] {
            match classify_panic_response(status, "{{{ not json") {
                PanicOutcome::Unreadable => {}
                other => panic!("status {status} must be Unreadable, got {other:?}"),
            }
        }
    }

    #[test]
    fn auth_and_availability_statuses_get_their_own_variants() {
        assert!(matches!(
            classify_panic_response(401, ""),
            PanicOutcome::SessionExpired
        ));
        assert!(matches!(
            classify_panic_response(403, ""),
            PanicOutcome::Forbidden
        ));
        assert!(matches!(
            classify_panic_response(404, ""),
            PanicOutcome::Unavailable
        ));
    }

    #[test]
    fn every_error_entry_survives_classification() {
        // The spec requires EVERY entry to render. Truncating here would hide
        // an unprotected position's reason.
        let body = r#"{"canceled":[],"flattened":[],"errors":[
            {"scope":"cancel","instrument_id":"A.US","error":"e1"},
            {"scope":"flatten","instrument_id":"A.US","error":"e2"},
            {"scope":"flatten_shortfall","instrument_id":"B.US","error":"e3"},
            {"scope":"panic_task","instrument_id":null,"error":"e4"}
        ],"unprotected":["A.US","B.US"]}"#;
        match classify_panic_response(500, body) {
            PanicOutcome::Swept(r) => {
                assert_eq!(r.errors.len(), 4);
                assert_eq!(r.errors[3].instrument_id, None);
            }
            other => panic!("{other:?}"),
        }
    }
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p web-ui admin::panic::`
Expected: FAIL to compile — every type undefined.

- [ ] **Step 3: Implement**

Write above the tests:

```rust
//! Pure wire types and classification for `POST /admin/panic`.
//!
//! **The one rule this module exists for:** the endpoint answers **200 when
//! `errors` is empty and 500 when it is not, carrying the SAME full body
//! either way** (`core-api/src/admin/http.rs::panic_status`). `207
//! Multi-Status` was considered and rejected there precisely because it is a
//! 2xx, so `response.ok` stays true. A client that treats the 500 as an opaque
//! failure therefore throws away the only report of which positions are now
//! sitting with no broker-held stop — which is the single most important thing
//! this endpoint produces.
//!
//! **An unreadable body is never a clean sweep.** We cannot prove nothing is
//! unprotected, and claiming otherwise is the most dangerous lie this screen
//! could tell.

use serde::{Deserialize, Serialize};

/// A broker order the sweep cancelled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanceledItem {
    pub broker_order_id: String,
    pub status: String,
}

/// A position the sweep submitted a close for. **`status` is the submission
/// status, not proof of a fill.**
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlattenedItem {
    pub instrument_id: String,
    pub qty: String,
    pub status: String,
    #[serde(default)]
    pub broker_order_id: Option<String>,
}

/// One failure. `scope` is `"cancel"`, `"flatten"`, `"flatten_shortfall"`, or
/// `"panic_task"`; `instrument_id` is absent only for `"panic_task"`, which
/// reports that the sweep's own outcome is unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorItem {
    pub scope: String,
    #[serde(default)]
    pub instrument_id: Option<String>,
    pub error: String,
}

/// The sweep's full report, identical in shape on 200 and 500.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanicReport {
    #[serde(default)]
    pub canceled: Vec<CanceledItem>,
    #[serde(default)]
    pub flattened: Vec<FlattenedItem>,
    #[serde(default)]
    pub errors: Vec<ErrorItem>,
    /// Instrument ids whose stops were cancelled and whose close did not
    /// succeed — positions that may have **no broker-held stop right now**
    /// (CLAUDE.md #6). Always present; `[]` when clean. The reason for each is
    /// in `errors` under the same `instrument_id`.
    #[serde(default)]
    pub unprotected: Vec<String>,
}

impl PanicReport {
    /// Whether anything may be sitting unprotected. This is what the screen
    /// leads with.
    pub fn has_unprotected(&self) -> bool {
        !self.unprotected.is_empty()
    }
}

/// What a panic attempt did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PanicOutcome {
    /// The sweep ran and reported. **Covers both 200 and 500** — read
    /// `has_unprotected()` and `errors`, not the status.
    Swept(PanicReport),
    /// 409: a sweep was already running and **this request did nothing**.
    /// Informational. `message` is core-api's own written instruction to the
    /// operator (do not retry; check the broker) — surfaced verbatim on this
    /// admin-gated screen by deliberate exception; see `crate::admin`'s doc.
    AlreadyRunning { message: String },
    /// 401.
    SessionExpired,
    /// 403 — not an admin, or a CSRF refusal.
    Forbidden,
    /// 404 — trading disarmed on this deployment (`SUBMIT_ENABLED=false`
    /// unmounts the whole router).
    Unavailable,
    /// A response we could not parse. **Never** a clean sweep: the sweep may
    /// have cancelled protection it then failed to replace, and we cannot
    /// tell.
    Unreadable,
    /// The server function could not reach core-api. The sweep may or may not
    /// have run.
    Unreachable,
}

/// The fallback shown when a 409 body cannot be read. The status alone carries
/// the load-bearing fact.
const BUSY_FALLBACK: &str = "A panic sweep is already running. This request did \
                             nothing. Do not retry — check the broker directly to \
                             see what has been closed.";

/// Map a status + body to a [`PanicOutcome`]. Pure; never logs.
pub fn classify_panic_response(status: u16, body: &str) -> PanicOutcome {
    match status {
        200 | 500 => match serde_json::from_str::<PanicReport>(body) {
            Ok(report) => PanicOutcome::Swept(report),
            Err(_) => PanicOutcome::Unreadable,
        },
        409 => {
            let message = serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| BUSY_FALLBACK.to_string());
            PanicOutcome::AlreadyRunning { message }
        }
        401 => PanicOutcome::SessionExpired,
        403 => PanicOutcome::Forbidden,
        404 => PanicOutcome::Unavailable,
        _ => PanicOutcome::Unreadable,
    }
}
```

Create `services/web-ui/src/admin/mod.rs`:

```rust
//! The admin panic surface: pure response classification (`panic`) and the
//! typed-phrase confirmation state machine (`confirm`).
//!
//! **This module deliberately surfaces core-api's error strings**, which every
//! other surface in this app is forbidden from doing. The exception is scoped
//! and reasoned: the panic screen is role-gated to `admin` on a
//! single-operator platform (CLAUDE.md #9), and its entire job in an emergency
//! is to tell that one operator exactly which positions may be sitting with no
//! stop and why. Replacing `"place_order: 403 ..."` with an opaque code would
//! delete the information the screen exists to deliver.
//!
//! **What is NOT relaxed:** every string renders as a **text node** — no
//! `dangerous_inner_html` on this screen, ever — and **nothing is logged**,
//! because logs are not admin-gated.

pub mod confirm;
pub mod panic;
```

Add `pub mod admin;` to `services/web-ui/src/lib.rs` (alphabetical). `confirm`
arrives in Task 2 — create it as a file carrying only its module doc so this
task compiles, and say so in your report.

- [ ] **Step 4: Run to verify pass**

Run: `cargo test -p web-ui admin::panic::`
Expected: PASS (8 tests).

- [ ] **Step 5: Gate and commit**

```bash
cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings

git add services/web-ui/src/admin/ services/web-ui/src/lib.rs
git commit -m "feat(web-ui): pure panic response classification

POST /admin/panic answers 200 or 500 with the SAME body -- 500 was chosen over
207 precisely because a 2xx leaves response.ok true. So a 500 is parsed for its
body, not treated as an opaque failure: it carries the only report of which
positions may now have no stop. An unreadable body is never a clean sweep."
```

---

## Task 2: the typed-phrase confirmation state machine

**Files:** `services/web-ui/src/admin/confirm.rs`

**Interfaces produced:** `PanicPhase`, `REQUIRED_PHRASE`, `phrase_matches`,
`begin`, `settle`, `BeginOutcome`, `SettleOutcome`.

**Design notes:**

1. **The typed phrase is the confirmation** — no modal (Dioxus 0.7.9 has no
   focus trap; see the spec).
2. **`begin` is a synchronous atomic guard**, same shape as
   `crate::trading::action::begin`: it must move to `InFlight` and return in
   one non-async function, so a second same-frame click is refused. Read that
   module first — do not invent a different shape.
3. **The phrase must match exactly** — no trimming to a match, no case
   folding. It is the last thing between a click and closing every position on
   the account.
4. `#[must_use]` on every outcome.

- [ ] **Step 1: Write the failing tests**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::panic::{PanicOutcome, PanicReport};

    #[test]
    fn the_exact_phrase_is_required() {
        assert!(phrase_matches(REQUIRED_PHRASE));
    }

    #[test]
    fn a_near_miss_does_not_match() {
        // The last thing between a click and closing every position on the
        // account. No fuzzy matching, no case folding, no trim-to-match.
        assert!(!phrase_matches(""));
        assert!(!phrase_matches("panic"));
        assert!(!phrase_matches(&REQUIRED_PHRASE.to_lowercase()));
        assert!(!phrase_matches(&format!("{REQUIRED_PHRASE} ")));
        assert!(!phrase_matches(&format!(" {REQUIRED_PHRASE}")));
    }

    #[test]
    fn begin_is_refused_until_the_phrase_matches() {
        let mut phase = PanicPhase::Idle;
        assert_eq!(
            begin(&mut phase, "not the phrase"),
            BeginOutcome::PhraseMismatch
        );
        assert_eq!(phase, PanicPhase::Idle);
    }

    #[test]
    fn begin_is_a_synchronous_atomic_guard_against_a_second_click() {
        let mut phase = PanicPhase::Idle;
        assert_eq!(begin(&mut phase, REQUIRED_PHRASE), BeginOutcome::Started);
        assert_eq!(phase, PanicPhase::InFlight);
        assert_eq!(
            begin(&mut phase, REQUIRED_PHRASE),
            BeginOutcome::RefusedInFlight
        );
    }

    #[test]
    fn a_settled_screen_can_be_run_again_only_after_retyping_the_phrase() {
        // A second sweep is a real, destructive action. It must cost the same
        // deliberate act as the first.
        let mut phase = PanicPhase::InFlight;
        assert_eq!(
            settle(&mut phase, PanicOutcome::Unreachable),
            SettleOutcome::Settled
        );
        assert_eq!(begin(&mut phase, "stale text"), BeginOutcome::PhraseMismatch);
        assert_eq!(begin(&mut phase, REQUIRED_PHRASE), BeginOutcome::Started);
    }

    #[test]
    fn settling_when_nothing_is_in_flight_is_ignored_and_changes_nothing() {
        let mut phase = PanicPhase::Idle;
        assert_eq!(
            settle(&mut phase, PanicOutcome::Unreachable),
            SettleOutcome::Ignored
        );
        assert_eq!(phase, PanicPhase::Idle);
    }

    #[test]
    fn the_outcome_survives_on_screen_until_another_sweep_starts() {
        // No auto-dismiss: an unprotected list must not vanish on a timer.
        let mut phase = PanicPhase::InFlight;
        let report = PanicReport {
            unprotected: vec!["BTC-USD.X".into()],
            ..Default::default()
        };
        settle(&mut phase, PanicOutcome::Swept(report));
        match &phase {
            PanicPhase::Settled(PanicOutcome::Swept(r)) => {
                assert_eq!(r.unprotected, vec!["BTC-USD.X".to_string()]);
            }
            other => panic!("expected Settled, got {other:?}"),
        }
    }
}
```

- [ ] **Step 2: Run to verify it fails** — `cargo test -p web-ui admin::confirm::`

- [ ] **Step 3: Implement**

```rust
//! The typed-phrase confirmation and in-flight guard for the panic screen.
//!
//! **Why a typed phrase and not a modal:** Dioxus 0.7.9 ships no focus trap and
//! native `<dialog>` only gets modal semantics through a JS `showModal()` call,
//! so this app uses no overlay modals anywhere (see the SP3 spec's UI
//! architecture section). The confirmation is a phrase the operator types on a
//! dedicated route.
//!
//! **The phrase must match exactly** — no trimming, no case folding. It is the
//! last thing between a click and closing every position on the account.

use crate::admin::panic::PanicOutcome;

/// The phrase the operator must type. Deliberately not a word they would type
/// by reflex.
pub const REQUIRED_PHRASE: &str = "PANIC CLOSE EVERYTHING";

/// Exact match. See the module doc for why this is not lenient.
#[must_use]
pub fn phrase_matches(typed: &str) -> bool {
    typed == REQUIRED_PHRASE
}

/// The screen's single phase.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PanicPhase {
    /// Nothing running; the operator may type the phrase.
    #[default]
    Idle,
    /// A sweep is running. The button is disabled and the screen says so — the
    /// sweep is genuinely slow (one open-orders list + N cancels + one position
    /// read + one place per instrument, all through one shared RateGate), so
    /// this state must be real, not optimistic.
    InFlight,
    /// A sweep finished. The outcome stays until another is started —
    /// **never auto-dismissed**, because an `unprotected` list vanishing on a
    /// timer is exactly the failure this screen exists to prevent.
    Settled(PanicOutcome),
}

/// Result of [`begin`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeginOutcome {
    Started,
    /// The typed phrase did not match exactly. Nothing happened.
    PhraseMismatch,
    /// A sweep is already running in this tab.
    RefusedInFlight,
}

/// Result of [`settle`].
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleOutcome {
    Settled,
    /// No sweep was in flight — a late or duplicate response. Dropped without
    /// touching the phase.
    Ignored,
}

/// Start a sweep. **Must be the first statement of the click handler**, before
/// any `.await` or `spawn`: Dioxus polls an async handler once synchronously
/// and a signal write lands immediately, so a second same-frame click really
/// does observe `InFlight` and is refused.
///
/// Refuses unless the phrase matches exactly, including from a `Settled`
/// screen — a second sweep must cost the same deliberate act as the first.
pub fn begin(phase: &mut PanicPhase, typed: &str) -> BeginOutcome {
    if matches!(phase, PanicPhase::InFlight) {
        return BeginOutcome::RefusedInFlight;
    }
    if !phrase_matches(typed) {
        return BeginOutcome::PhraseMismatch;
    }
    *phase = PanicPhase::InFlight;
    BeginOutcome::Started
}

/// Record the sweep's outcome. Ignored unless a sweep is in flight.
///
/// There is no id to match on here — unlike the close path, only one panic can
/// be in flight per tab, and the server's own in-flight guard answers a
/// concurrent second sweep with a 409.
pub fn settle(phase: &mut PanicPhase, outcome: PanicOutcome) -> SettleOutcome {
    if !matches!(phase, PanicPhase::InFlight) {
        return SettleOutcome::Ignored;
    }
    *phase = PanicPhase::Settled(outcome);
    SettleOutcome::Settled
}
```

- [ ] **Step 4: Run to verify pass** (7 tests), then the full gate, then commit:

```bash
git add services/web-ui/src/admin/confirm.rs
git commit -m "feat(web-ui): typed-phrase confirmation and in-flight guard for panic

Exact phrase match -- no trim, no case folding -- and begin is a synchronous
atomic guard so a second same-frame click is refused. A settled screen requires
retyping the phrase: a second sweep must cost the same deliberate act as the
first. The outcome never auto-dismisses."
```

---

## Task 3: the `#[server]` proxy

**Files:** `services/web-ui/src/api.rs`

**Interface produced:**
`api::admin_panic(csrf_token: Option<String>) -> Result<PanicOutcome, ServerFnError>`

**Non-negotiables** (identical to Branch 4's, and reviewed there):
1. `require_same_origin("admin_panic")?` is the **literal first statement**.
2. Never self-fetches the CSRF token; keep the parameter named `csrf_token` so
   it shadows the module-level server fn and an accidental self-fetch is a
   compile error.
3. **Nothing is logged but the literal path and the numeric status.** The
   display exception in decision 1 does **not** extend to logs.
4. A transport failure returns `Ok(PanicOutcome::Unreachable)`, never `Err`.

- [ ] **Step 1: Write the failing test**

```rust
#[tokio::test]
async fn admin_panic_refuses_without_a_request_context() {
    // Same regression pin as place_order/close_position: require_same_origin
    // must be the first statement. If it is moved or deleted, this call falls
    // through to the proxy and returns Ok(Unreachable) instead -- so an Ok here
    // proves the guard is gone. DO NOT "fix" this by asserting Ok.
    let _pin = UnroutableCoreApi::pin();
    assert!(admin_panic(None).await.is_err());
}
```

**Reuse `UnroutableCoreApi::pin()`** — it already exists in `api.rs` from
Branch 4, pinning `CORE_API_URL` to `http://127.0.0.1:1` so a regressed guard
cannot reach a live core-api. **This matters more here than anywhere else in
the codebase: the fallthrough for this endpoint closes every position on the
account.** Do not write this test without the pin.

- [ ] **Step 2: Run to verify it fails.**

- [ ] **Step 3: Implement**, modelled exactly on `close_position` in the same
  file (read it first):

```rust
/// `POST /admin/panic` — the emergency sweep: for each instrument with a
/// position, cancel that instrument's resting orders then close it.
///
/// **A 500 here is not an opaque failure.** The endpoint answers 200 when
/// `errors` is empty and 500 when it is not, carrying the same full body
/// either way, so both are classified into `PanicOutcome::Swept` and the
/// screen reads `unprotected`/`errors` rather than the status. A 409 means a
/// sweep was already running and this request did nothing.
///
/// Never logs the token or any response body — the panic screen's display
/// exception for core-api error strings does not extend to logs, which are not
/// admin-gated.
#[server]
pub async fn admin_panic(
    csrf_token: Option<String>,
) -> Result<crate::admin::panic::PanicOutcome, ServerFnError> {
    // MUST be the first statement.
    crate::server::origin::require_same_origin("admin_panic")?;

    let resp = match crate::server::proxy::forward_post_json_csrf(
        "/admin/panic",
        &serde_json::json!({}),
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/admin/panic",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(crate::admin::panic::PanicOutcome::Unreachable);
        }
    };

    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(path = "/admin/panic", status, "panic sweep proxied");
    Ok(crate::admin::panic::classify_panic_response(status, &body))
}
```

- [ ] **Step 4: Verify the guard is load-bearing** — comment out
  `require_same_origin`, confirm the test **fails**, restore. Report what you
  observed both ways and that the tree is clean.

- [ ] **Step 5: Gate and commit.**

---

## Task 4: the screen, the route, and the nav entry

**Files:**
- Create: `services/web-ui/src/screens/admin_panic.rs`
- Modify: `services/web-ui/src/screens/mod.rs`, `app.rs`, `components/mod.rs`

**Render order is the spec's requirement and is not negotiable:**

1. **`unprotected[]` first and largest**, as a blocking alert that does not
   auto-dismiss. It is the single most important thing on the screen. When it
   is non-empty the screen must be unmistakably alarming; when empty and the
   sweep was clean, say so plainly.
2. `errors[]` beneath it — **every entry**, as text nodes, with `scope` and
   `instrument_id` (or a clear marker when `instrument_id` is absent, which
   means `panic_task`: the sweep's own outcome is unknown and the broker must
   be checked by hand).
3. `flattened[]` and `canceled[]` beneath that, for the record. Label
   `flattened[].status` as a **submission** status, not a fill.

**Other requirements:**
- No `<form>`, no `r#type: "submit"`; every button is `r#type: "button"`.
- **No `dangerous_inner_html` anywhere on this screen** — every server string
  is a text node.
- The fire button is `disabled` unless `phrase_matches(typed)` and not
  in-flight. `disabled` is display-only doctrine here; `confirm::begin` is the
  real guard.
- A genuine in-flight state: the sweep is slow, so say it is running and that a
  concurrent retry will be refused with a 409 rather than starting a second.
- `PanicOutcome::AlreadyRunning` renders as **informational**, not as a
  disaster — and shows the server's message verbatim, since it is a written
  instruction not to retry.
- `PanicOutcome::Unreadable` and `Unreachable` must both say plainly that **the
  sweep's effect is unknown and the broker must be checked directly.** Neither
  may render as "nothing happened".
- Route gated on `admin_available` from `GET /capabilities`; fails **closed**
  (absent or errored ⇒ no access, no nav entry). Follow `can_act`'s pattern in
  `screens/trading.rs`.
- No `use_server_future`.

- [ ] **Step 1: Write failing tests for the pure copy helpers** in the new
  file — e.g. `unprotected_headline(&[String]) -> String` naming the count and
  the ids; `error_line(&ErrorItem) -> String` handling the absent
  `instrument_id` case; `outcome_is_alarming(&PanicOutcome) -> bool` (true for
  `Swept` with unprotected, `Unreadable`, `Unreachable`; **false** for
  `AlreadyRunning`). Assert the `panic_task` line names that the sweep's own
  outcome is unknown.

- [ ] **Step 2-4:** run red, implement, run green.

- [ ] **Step 5: Verify by grep**

```bash
grep -n "form\|submit\|dangerous_inner_html" services/web-ui/src/screens/admin_panic.rs
grep -c 'button {' services/web-ui/src/screens/admin_panic.rs
grep -c 'r#type: "button"' services/web-ui/src/screens/admin_panic.rs
grep -rn "use_server_future" services/web-ui/src/
```
First prints nothing but prose; the two counts match; the last has **no matches**.

- [ ] **Step 6: Regenerate Tailwind** with the repo's own command (check
  `services/web-ui/package.json` and the `Justfile`) and **commit the sheet** —
  this screen introduces alarm styling the committed sheet predates. Branch 3
  shipped an unstyled ticket for exactly this reason; Branch 4 nearly repeated
  it. Note: `dx serve` does **not** build the Tailwind bundle.

- [ ] **Step 7: Gate and commit.**

---

## Task 5: docs and the mandatory live verification

- [x] **Step 1: Update the spec's Branch 5 section** to describe what shipped,
  in the honest register the rest of that document uses. State plainly what is
  and is not proven.

- [x] **Step 2: Live paper verification.** Mandatory per CLAUDE.md.

Setup — **the recipe, corrected three times during Branch 4; use exactly this**:
Postgres **and** Redpanda **and** Redis **and** the gateway (the panic path and
any fill-driven refresh need the bus and the websocket), `RECONCILE_LOOKBACK_SECS=3600`
(the 86400 default replays a day of unrelated history and synthesizes a
*negative* ledger position), `AUTH_ENABLED=true` (with auth off, `/auth/me` is
never mounted, `RequireAuth` fails closed, and no UI is reachable), and
`dx serve --web` — **never bare `dx serve`**, which builds the server half only
and is indistinguishable from the hydration bug until you confirm the page
loads `web-ui_bg.wasm`. Check port 8080 first: a pre-existing k3d cluster may
hold it and answers 200 on `/healthz`, so a readiness probe there lies.
Resetting means wiping **Kafka topics and Redis too**, not just the database.
Never k3d/Tilt/Compose. Never print or log a credential.

Rungs:
1. **Cold-load hydration** of `/admin/panic` — fresh full page load, console
   open, buttons interactive.
2. **The gate** — with a non-admin session (or `admin_available` false), the
   route and nav entry must be absent, not merely disabled.
3. **The phrase** — the fire button stays disabled until the exact phrase is
   typed; a near-miss does not enable it.
4. **A clean sweep** — with **one small crypto long open and no resting
   orders**, fire. Expect 200, `unprotected: []`, the position flat at the
   broker, and the screen saying so plainly.
5. **The 409** — fire twice in quick succession from two tabs, or re-fire while
   in-flight. Expect the second to render as **informational**, and verify at
   the broker that it placed **nothing**.
6. **The 500 path with a real `unprotected` entry** — the most valuable rung
   and the hardest to stage. If you can induce one safely, verify the screen
   leads with `unprotected` and renders every `errors` entry. **If you cannot
   stage it safely, say so plainly and do not fake it** — record it as
   unverified.

Leave the account **flat** (0 positions, 0 open orders) and verify at the
broker. Crypto closes need the **slashed** symbol (`BTC/USD`) and **GTC**.

Record results — including surprises — in
`docs/verification/2026-07-30-sp3-b5-live-paper.md` (a **committed** path;
`.superpowers/sdd/` is gitignored and Branch 4 nearly lost its record that way).

- [x] **Step 3:** Update `PLAN.md`, file any residuals in `docs/BACKLOG.md`,
  and commit.

---

## Definition of done

- [x] A 500 is parsed for its body; `unprotected` renders first and largest.
- [x] Every `errors[]` entry renders, as a text node; none dropped or truncated.
- [x] A 409 reads as informational and shows the server's instruction verbatim.
- [x] An unreadable or unreachable response says the effect is **unknown**, never "nothing happened".
- [x] The exact phrase is required; `begin` refuses a second same-frame click.
- [x] The route and nav fail closed on `admin_available`.
- [x] No `use_server_future`; no `<form>`; no `dangerous_inner_html`; no `f64`.
- [x] Tailwind regenerated and committed.
- [x] All four gates exit 0 (`fmt --check` run bare).
- [x] Live verification ran; results recorded at a committed path; account flat.

## Out of scope

- Any core-api change. I9 shipped the server half; if the live run finds a
  server defect, file it in `docs/BACKLOG.md` rather than widening this branch.
- The Branch 4 residuals B4-BL1..B4-BL8 — already filed.
