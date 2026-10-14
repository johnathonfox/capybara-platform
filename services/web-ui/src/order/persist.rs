//! Persisting the in-flight reviewed order across a same-tab remount
//! (reload, browser back/forward, or Dioxus re-mounting `screens::trading`)
//! so a retry after a lost response replays the SAME `client_order_id`
//! instead of minting a fresh one — final whole-branch review, Important 1.
//!
//! # The hazard this closes
//!
//! `screens::trading::Trading` holds the ticket's phase in a plain
//! `use_signal`, which lives only as long as the component instance. Before
//! this module existed, routing away and back, browser back/forward, a
//! reload, or Dioxus destroying and remounting the component while an order
//! was `Submitting` dropped the phase (and the `spawn`ed settle future with
//! it) with no trace of the in-flight `client_order_id`. The operator's next
//! review then minted a **fresh** key for what was, in their mind, the same
//! order — a second live order, with core-api's `ON CONFLICT` dedup unable to
//! fire because the key differs.
//!
//! # Why `sessionStorage`, not `localStorage`
//!
//! `sessionStorage` is scoped to one browsing-context tab and is cleared when
//! the tab closes — exactly the lifetime of one submission attempt. It does
//! **not** close the "open a second tab" door named in the same finding: a
//! genuinely new tab gets its own empty `sessionStorage` and mints a fresh
//! key on review, same as before this module existed. `localStorage` would
//! close that gap too, at the cost of leaving a stale in-flight marker sitting
//! indefinitely across sessions if the tab is simply closed mid-submission —
//! worse than the gap it would close. `sessionStorage` is the deliberate
//! trade-off named by the finding: it fixes reload / back-forward / remount
//! within a tab (the far more common accident) and leaves the second-tab case
//! exactly where it was.
//!
//! # What is persisted, and why it is safe to
//!
//! [`PersistedOrder`] carries the order intent — [`OrderRequest`], already
//! the exact wire body, which has no credential or secret field on it — the
//! instrument's asset class, and the pre-coercion time-in-force string
//! (display only, spec finding I4). It never carries the CSRF token or a
//! session cookie; those never touch browser-script-readable storage in the
//! first place (see `crate::csrf`, `services/core-api/src/server/proxy.rs`).
//!
//! The recomputed geometry, estimated notional and max loss are **never**
//! persisted directly. [`PersistedOrder::into_reviewed`] rebuilds them via
//! [`crate::order::state::build_reviewed`] — the exact function a fresh
//! [`crate::order::state::review`] uses — so a restored order's numbers are
//! byte-identical to what reviewing the same request from scratch would
//! produce, not a second, potentially-drifting recomputation.
//!
//! # SSR pairing
//!
//! [`save_in_flight`]/[`load_in_flight`]/[`clear_in_flight`] are `#[cfg]`-gated
//! free-function pairs with the same signature, called unconditionally from
//! `screens::trading` — the same shape `screens::trading::use_live` already
//! uses. None of the three is a Dioxus hook (they are plain function calls,
//! invoked from inside a `use_effect`/a plain event handler), so this pairing
//! changes no hook's call count; it exists so the server build never
//! references `web_sys::window()` (which does not exist off a browser) and so
//! a future caller cannot silently call the browser-only half from a
//! server-rendered path.
//!
//! # Restoring re-validates, and is scoped to the authenticated user (LOW
//! findings, final whole-branch review)
//!
//! `sessionStorage` is attacker- and user-writable, and
//! [`PersistedOrder::into_reviewed`] only rebuilds display numbers via
//! [`build_reviewed`] — that function is explicitly not a validation step
//! (see its own doc). A hand-edited or tampered entry (unknown
//! `instrument_id`, an unparseable size, mismatched bracket legs, ...) must
//! never be rebuilt and presented one click from Confirm under a "resumed
//! after a reload" headline the operator has reason to trust. [`deserialize`]
//! therefore re-runs the same shape checks [`crate::order::ticket::validate_draft`]
//! applies before handing back a [`ReviewedOrder`] — see [`request_to_draft`].
//!
//! It is also scoped to the session's authenticated user:
//! [`PersistedOrder::session_tag`] carries a non-reversible hash of the
//! username `GET /auth/me` returned at save time (never the username itself,
//! and never a session id or CSRF token), and [`deserialize`] discards an
//! entry whose tag does not match the CURRENT user's. Without this, a
//! logout followed by a different login in the same tab could resume the
//! previous operator's order. A reload or remount by the SAME operator keeps
//! the same username and therefore the same tag, so the resume this module
//! exists for keeps working.
//!
//! A discarded entry is logged at **warn** level with a static message —
//! never the stored payload itself.

use serde::{Deserialize, Serialize};

use contracts::registry::AssetClass;

use crate::order::request::OrderRequest;
use crate::order::state::{build_reviewed, ReviewedOrder};
use crate::order::ticket::{validate_draft, DerivedTif, InstrumentChoice, OrderDraft, SizeMode};

/// The `sessionStorage` key. Versioned so a future incompatible shape change
/// reads as "nothing persisted" ([`deserialize`] returns `None` on a decode
/// failure) rather than a hard error on an old browser tab that still has the
/// previous shape sitting in storage from before a deploy.
///
/// `#[cfg(feature = "web")]`: the only consumers are the three `sessionStorage`
/// calls below, which are themselves web-only -- see the module doc.
#[cfg(feature = "web")]
const STORAGE_KEY: &str = "capybara.trading.in_flight_order.v2";

/// The persisted shape of a [`ReviewedOrder`] — a structural subset. See the
/// module doc for what is deliberately excluded (recomputed display numbers)
/// and why nothing sensitive is ever included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedOrder {
    pub request: OrderRequest,
    pub asset_class: AssetClass,
    /// The pre-coercion value the operator actually asked for, if the
    /// server-side crypto coercion applies (spec finding I4). Display only —
    /// `request.time_in_force` already carries the effective value that will
    /// actually be resent.
    pub coerced_from: Option<String>,
    /// A non-reversible discriminator tying this entry to the session that
    /// created it — see [`session_tag`] and the module doc. Bumping
    /// [`STORAGE_KEY`] to `v2` for this field (rather than defaulting it) is
    /// deliberate: an entry written by the pre-scoping build must read as
    /// "nothing persisted", never as a tag-less entry that happens to compare
    /// equal to nothing.
    pub session_tag: String,
}

impl PersistedOrder {
    pub fn from_reviewed(r: &ReviewedOrder, session_tag: String) -> PersistedOrder {
        PersistedOrder {
            request: r.request.clone(),
            asset_class: r.asset_class,
            coerced_from: r.tif.coerced_from.clone(),
            session_tag,
        }
    }

    /// Rebuild a full [`ReviewedOrder`], via the same [`build_reviewed`] path
    /// a fresh review uses — see the module doc.
    pub fn into_reviewed(self) -> ReviewedOrder {
        let tif = DerivedTif {
            effective: self.request.time_in_force.clone(),
            coerced_from: self.coerced_from,
        };
        build_reviewed(self.request, tif, self.asset_class)
    }
}

/// A non-reversible discriminator for the currently authenticated user (LOW
/// finding, final whole-branch review): a hash of the username `GET
/// /auth/me` returned, never the username itself. `None` — no authenticated
/// user resolved, which is the normal, permanent state whenever auth is
/// disabled — gets its own fixed sentinel rather than an empty hash, so
/// every deployment with auth off shares one stable tag instead of each
/// comparison depending on hash-of-nothing accidentally matching.
///
/// Deliberately keyed on the **user**, not a session id or CSRF token: a
/// reload or remount by the same operator must keep resuming (same
/// username), while a logout followed by a *different* login in the same
/// tab must not (different username) — precisely the property named by the
/// finding this closes.
///
/// `pub(crate)` because `crate::trading::live_keys` scopes its own persisted
/// store to the session the same way and must produce the **same** tag: two
/// independent tag schemes would be two things to keep in step, and the
/// property they encode ("this belongs to the operator who is signed in now")
/// is identical.
pub(crate) fn session_tag(username: Option<&str>) -> String {
    use std::hash::{Hash, Hasher};
    let Some(username) = username else {
        return "capy-anon".to_string();
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    username.hash(&mut hasher);
    format!("capy-{:016x}", hasher.finish())
}

/// Rebuild a draft-shaped view of a persisted request so it can be re-run
/// through [`validate_draft`] on restore (LOW finding, final whole-branch
/// review) — see the module doc. Not a general `OrderRequest -> OrderDraft`
/// converter: it exists only to feed the one validator this module needs,
/// and carries no `client_order_id` field to lose since `OrderDraft` never
/// has one.
fn request_to_draft(r: &OrderRequest) -> OrderDraft {
    let (size_mode, size) = match (r.qty.as_ref(), r.notional.as_ref()) {
        (Some(qty), _) => (SizeMode::Qty, qty.clone()),
        (None, Some(notional)) => (SizeMode::Notional, notional.clone()),
        (None, None) => (SizeMode::Qty, String::new()),
    };
    OrderDraft {
        instrument_id: r.instrument_id.clone(),
        side: r.side.clone(),
        order_type: r.order_type.clone(),
        bracket: r.order_class == "bracket",
        stop_only: r.order_class == "oto",
        post_fill_stop: r.protective_stop_px.is_some(),
        // Restored from the frozen request, not reset: this rebuilds a ticket
        // the operator already reviewed, and it must come back as the order
        // they were looking at.
        extended_hours: r.extended_hours,
        size_mode,
        size,
        limit_price: r.limit_price.clone().unwrap_or_default(),
        stop_price: r.stop_price.clone().unwrap_or_default(),
        take_profit_price: r
            .take_profit
            .as_ref()
            .map(|t| t.limit_price.clone())
            .unwrap_or_default(),
        // A post-fill request carries its level only as
        // `protective_stop_px` (no `stop_loss` leg); without this fallback the
        // rebuilt draft fails `validate_draft` and an in-flight order loses
        // its same-key retry on reload.
        stop_loss_price: r
            .stop_loss
            .as_ref()
            .map(|s| s.stop_price.clone())
            .or_else(|| r.protective_stop_px.clone())
            .unwrap_or_default(),
        stop_loss_limit_price: r
            .stop_loss
            .as_ref()
            .and_then(|s| s.limit_price.clone())
            .unwrap_or_default(),
        // The already-DERIVED value (e.g. "gtc" for crypto), not whatever
        // the operator originally requested. `derive_time_in_force` is
        // idempotent on an already-effective value, and `validate_draft`
        // only checks presence, so this cannot spuriously flag a coercion
        // that already happened as an issue.
        requested_tif: r.time_in_force.clone(),
    }
}

/// Serialize a [`ReviewedOrder`] into the string stored in `sessionStorage`.
/// Pure — no I/O — so it is unit-tested directly rather than only indirectly
/// through the browser-only storage calls below. `username` is the current
/// session's, per [`session_tag`] — never logged or stored raw.
pub fn serialize(reviewed: &ReviewedOrder, username: Option<&str>) -> String {
    // `PersistedOrder`'s fields are a String, a plain enum, an
    // `Option<String>`, and a String — none of which can fail to serialize to
    // JSON, so this is not a real fallibility `Result` needs to carry. See
    // `every_persisted_order_serializes` below.
    serde_json::to_string(&PersistedOrder::from_reviewed(
        reviewed,
        session_tag(username),
    ))
    .expect("PersistedOrder always serializes")
}

/// The inverse of [`serialize`]. `None` for anything unreadable — a
/// corrupted entry, one left over from an incompatible previous build, or
/// garbage — must never panic the screen; it is simply treated the same as
/// "nothing was persisted". Also `None`, and logged at **warn** level (never
/// with the stored payload itself), for an entry that decodes fine but:
/// belongs to a different authenticated user than `username` (LOW finding —
/// see [`session_tag`]), or fails the same shape checks
/// [`crate::order::ticket::validate_draft`] applies to a fresh draft (LOW
/// finding — see [`request_to_draft`]). `choices` is the same
/// registry-backed instrument list the caller already has (`sessionStorage`
/// does no I/O of its own to get it).
pub fn deserialize(
    raw: &str,
    choices: &[InstrumentChoice],
    username: Option<&str>,
) -> Option<ReviewedOrder> {
    let persisted: PersistedOrder = serde_json::from_str(raw).ok()?;
    if persisted.session_tag != session_tag(username) {
        dioxus::logger::tracing::warn!(
            "discarding a persisted in-flight order: it belongs to a different \
             authenticated user than the current session"
        );
        return None;
    }
    let draft = request_to_draft(&persisted.request);
    if !validate_draft(&draft, choices).is_empty() {
        dioxus::logger::tracing::warn!(
            "discarding a persisted in-flight order: it failed re-validation \
             on restore"
        );
        return None;
    }
    Some(persisted.into_reviewed())
}

/// Persist the order that just moved to `Submitting`. Call this as part of
/// the same synchronous step that calls
/// [`crate::order::state::begin_submit`], before any `spawn` — the whole
/// point is to survive the destruction of that `spawn`ed task. `username` is
/// the current session's — see [`session_tag`].
#[cfg(feature = "web")]
pub fn save_in_flight(reviewed: &ReviewedOrder, username: Option<&str>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(Some(storage)) = window.session_storage() else {
        return;
    };
    // Best-effort: a quota error or a disabled-storage browser setting must
    // not panic a page that is actively placing an order. The finding this
    // module closes is "no persistence at all"; a store that occasionally
    // can't write is a strict improvement, not a regression, and the
    // in-memory phase (Submitting, guarded exactly as before this module
    // existed) still protects a same-instance double click either way.
    let _ = storage.set_item(STORAGE_KEY, &serialize(reviewed, username));
}

#[cfg(not(feature = "web"))]
pub fn save_in_flight(_reviewed: &ReviewedOrder, _username: Option<&str>) {}

/// Read back whatever [`save_in_flight`] last wrote in this tab, if it
/// re-validates and belongs to `username`'s session — see [`deserialize`].
/// Called from a post-hydration `use_effect` in `screens::trading`, never
/// from a `use_signal` initializer (that would run during the very first
/// render and diverge structurally from the server's — see that module's
/// doc), so a remount resumes into it instead of a fresh `Editing` draft.
#[cfg(feature = "web")]
pub fn load_in_flight(
    choices: &[InstrumentChoice],
    username: Option<&str>,
) -> Option<ReviewedOrder> {
    let window = web_sys::window()?;
    let storage = window.session_storage().ok().flatten()?;
    let raw = storage.get_item(STORAGE_KEY).ok().flatten()?;
    deserialize(&raw, choices, username)
}

#[cfg(not(feature = "web"))]
pub fn load_in_flight(
    _choices: &[InstrumentChoice],
    _username: Option<&str>,
) -> Option<ReviewedOrder> {
    None
}

/// Clear the persisted entry. Call this once the order is actually settled
/// ([`crate::order::state::settle`] returning `Applied`), or once the
/// operator explicitly abandons the reviewed/resumed snapshot (back to edit,
/// or start a new order) — never on a same-order retry, which must find the
/// entry still there if the retry itself is then interrupted by a second
/// remount.
#[cfg(feature = "web")]
pub fn clear_in_flight() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(Some(storage)) = window.session_storage() else {
        return;
    };
    let _ = storage.remove_item(STORAGE_KEY);
}

#[cfg(not(feature = "web"))]
pub fn clear_in_flight() {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::state::review;
    use crate::order::ticket::{instrument_choices, OrderDraft, SizeMode};

    fn bracket_draft() -> OrderDraft {
        OrderDraft {
            extended_hours: false,
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            bracket: true,
            stop_only: false,
            post_fill_stop: false,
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

    fn crypto_draft() -> OrderDraft {
        OrderDraft {
            extended_hours: false,
            instrument_id: "BTC-USD.X".into(),
            side: "buy".into(),
            order_type: "market".into(),
            bracket: false,
            stop_only: false,
            post_fill_stop: false,
            size_mode: SizeMode::Qty,
            size: "0.001".into(),
            limit_price: String::new(),
            stop_price: String::new(),
            take_profit_price: String::new(),
            stop_loss_price: String::new(),
            stop_loss_limit_price: String::new(),
            requested_tif: "day".into(),
        }
    }

    /// A fixture username, used wherever a test needs "some session" but
    /// isn't itself testing the session-scoping check.
    const USER: Option<&str> = Some("alice");

    #[test]
    fn a_reviewed_order_round_trips_through_serialize_and_deserialize() {
        let r = review(&bracket_draft(), &instrument_choices()).expect("valid");
        let raw = serialize(&r, USER);
        let restored = deserialize(&raw, &instrument_choices(), USER).expect("must decode");
        assert_eq!(
            restored, r,
            "a round trip must reproduce the exact snapshot"
        );
    }

    #[test]
    fn the_restored_order_carries_the_same_client_order_id_the_duplicate_branch_needs() {
        // THE WHOLE POINT. A retry after a remount must replay the SAME key,
        // or core-api's ON CONFLICT dedup cannot fire and a second live order
        // is placed.
        let r = review(&bracket_draft(), &instrument_choices()).expect("valid");
        let key = r.request.client_order_id.clone();
        let restored =
            deserialize(&serialize(&r, USER), &instrument_choices(), USER).expect("must decode");
        assert_eq!(restored.request.client_order_id, key);
    }

    #[test]
    fn a_restored_bracket_order_recomputes_byte_identical_geometry() {
        // build_reviewed is the SAME function review() uses -- the restored
        // numbers must not be a second, potentially-drifting recomputation.
        let r = review(&bracket_draft(), &instrument_choices()).expect("valid");
        let restored =
            deserialize(&serialize(&r, USER), &instrument_choices(), USER).expect("must decode");
        assert_eq!(restored.geometry, r.geometry);
        assert_eq!(restored.max_loss, r.max_loss);
        assert_eq!(restored.estimated_notional, r.estimated_notional);
    }

    #[test]
    fn a_restored_crypto_order_keeps_the_tif_coercion_note() {
        // Spec finding I4 must survive the round trip too -- an operator
        // resuming after a reload must still be told the coercion happened.
        let r = review(&crypto_draft(), &instrument_choices()).expect("valid");
        assert_eq!(r.tif.coerced_from.as_deref(), Some("day"));
        let restored =
            deserialize(&serialize(&r, USER), &instrument_choices(), USER).expect("must decode");
        assert_eq!(restored.tif.coerced_from.as_deref(), Some("day"));
        assert_eq!(restored.tif.effective, "gtc");
        assert_eq!(restored.asset_class, r.asset_class);
    }

    #[test]
    fn every_persisted_order_serializes() {
        // Pins the `expect` in `serialize` as actually total for both
        // fixtures this module's other tests rely on.
        for draft in [bracket_draft(), crypto_draft()] {
            let r = review(&draft, &instrument_choices()).expect("valid");
            let _ = serialize(&r, USER); // must not panic
        }
    }

    #[test]
    fn every_protection_mode_resumes_with_the_same_key() {
        // Security review, 2026-10-08: a post-fill request carries its level
        // only as `protective_stop_px`, so the rebuilt draft came back with
        // an empty stop-loss, failed `validate_draft`, and the in-flight
        // order was dropped on reload: the next submit minted a new key and
        // core-api's dedup could not catch a duplicate.
        let mut post_fill = crypto_draft();
        post_fill.post_fill_stop = true;
        post_fill.stop_loss_price = "58000".into();
        let mut stop_only = bracket_draft();
        stop_only.bracket = false;
        stop_only.stop_only = true;
        stop_only.take_profit_price = String::new();
        for draft in [bracket_draft(), post_fill, stop_only] {
            let r = review(&draft, &instrument_choices()).expect("valid");
            let restored = deserialize(&serialize(&r, USER), &instrument_choices(), USER)
                .unwrap_or_else(|| panic!("must resume: {draft:?}"));
            assert_eq!(restored, r);
            assert_eq!(restored.request.client_order_id, r.request.client_order_id);
        }
    }

    #[test]
    fn garbage_does_not_panic_and_reads_as_nothing_persisted() {
        // A corrupted entry, or one left by an incompatible previous build,
        // must never take the screen down -- it is just "nothing in flight".
        let choices = instrument_choices();
        assert_eq!(deserialize("", &choices, USER), None);
        assert_eq!(deserialize("not json", &choices, USER), None);
        assert_eq!(deserialize("{}", &choices, USER), None);
        assert_eq!(deserialize(r#"{"request": 5}"#, &choices, USER), None);
    }

    #[test]
    fn a_restored_entry_naming_an_unknown_instrument_is_discarded() {
        // LOW finding, final whole-branch review: `sessionStorage` is
        // attacker- and user-writable, and `into_reviewed` only rebuilds
        // display numbers -- it is not a validation step. A tampered entry
        // must never reach the review panel one click from Confirm.
        let mut r = review(&bracket_draft(), &instrument_choices()).expect("valid");
        r.request.instrument_id = "NOPE".into();
        let raw = serialize(&r, USER);
        assert_eq!(deserialize(&raw, &instrument_choices(), USER), None);
    }

    #[test]
    fn a_restored_entry_with_a_non_parsing_quantity_is_discarded() {
        let mut r = review(&bracket_draft(), &instrument_choices()).expect("valid");
        r.request.qty = Some("not-a-number".into());
        let raw = serialize(&r, USER);
        assert_eq!(deserialize(&raw, &instrument_choices(), USER), None);
    }

    #[test]
    fn a_restored_entry_from_a_different_authenticated_user_is_discarded() {
        // LOW finding, final whole-branch review: logout, then a DIFFERENT
        // login in the same tab, must not resume the previous operator's
        // order.
        let r = review(&bracket_draft(), &instrument_choices()).expect("valid");
        let raw = serialize(&r, Some("alice"));
        assert_eq!(
            deserialize(&raw, &instrument_choices(), Some("mallory")),
            None,
            "a different authenticated user must not resume alice's order"
        );
        assert!(
            deserialize(&raw, &instrument_choices(), Some("alice")).is_some(),
            "the SAME user must still resume across a reload"
        );
    }

    #[test]
    fn no_authenticated_user_is_a_stable_tag_not_an_always_matching_one() {
        // The `None` sentinel must still behave like a real tag: it matches
        // itself (auth-disabled deployments keep resuming across a reload)
        // but must not accidentally match a genuine authenticated user's
        // entry or vice versa.
        let r = review(&bracket_draft(), &instrument_choices()).expect("valid");
        let raw = serialize(&r, None);
        assert!(deserialize(&raw, &instrument_choices(), None).is_some());
        assert_eq!(
            deserialize(&raw, &instrument_choices(), Some("alice")),
            None
        );

        let raw_alice = serialize(&r, Some("alice"));
        assert_eq!(deserialize(&raw_alice, &instrument_choices(), None), None);
    }

    #[test]
    fn the_non_web_storage_pair_is_always_a_no_op() {
        // The native/server-build halves of the cfg pair: load returns None
        // and save/clear do nothing observable. This is what makes it safe
        // for `screens::trading`'s post-hydration effect to call these
        // unconditionally on every build.
        assert_eq!(load_in_flight(&instrument_choices(), USER), None);
        let r = review(&bracket_draft(), &instrument_choices()).expect("valid");
        save_in_flight(&r, USER); // must not panic
        clear_in_flight(); // must not panic
    }
}
