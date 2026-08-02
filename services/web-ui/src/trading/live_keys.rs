//! **The store of idempotency keys the broker may already be holding**, keyed
//! by `(instrument_id, action)` and outliving every arm — closing B4-BL1,
//! B4-BL2 and B4-BL3 at their shared root.
//!
//! # Why this exists at all
//!
//! A close's `client_order_id` is minted at *arm* time so that a retry after an
//! ambiguous outcome replays the **same** key and hits core-api's
//! `ON CONFLICT (client_order_id) DO NOTHING` dedup. That is finding B4-C1: on
//! a SHORT, a second cover under a *fresh* key buys the full short again and
//! leaves the position long with no protective legs, and the risk engine does
//! not catch it (its only net rule blocks a sell below zero, not a buy above).
//!
//! Before this module, that key lived inside
//! [`crate::trading::action::Armed`], which lives inside the panel's single
//! `ActionPhase`. **So the key's lifetime was the arm's lifetime**, and four
//! ordinary operator gestures destroyed a key that might still be resting at
//! the broker:
//!
//! - arming a *different* row, or the *other* action on the same row (B4-BL1);
//! - reloading the page, or opening a second tab (B4-BL2);
//! - pressing Cancel — [`crate::trading::action::disarm`] (B4-BL3);
//! - the row leaving the table, which is exactly what a close that *did* land
//!   causes (B4-BL4 — see `crate::components::unresolved_keys`, which is the
//!   surface this store made possible).
//!
//! Each was filed separately and each has the same fix, which is why they were
//! done as one slice: **take the key out of the phase.** The phase is about
//! what is armed right now; a key the broker may hold is a fact about the
//! *broker*, and it must survive anything the operator does in this panel.
//!
//! # Liveness is membership, not a flag
//!
//! `Armed` used to carry a `key_may_be_live: bool`. It is gone. A key is live
//! **iff it is in this store**, so there is exactly one source of truth and no
//! way for a snapshot to disagree with it. [`LiveKeys::record`] is called by
//! `action::settle` on an ambiguous outcome and [`LiveKeys::resolve`] on a
//! definite one; a refusal and a `Fate::NotAttempted` touch neither, because
//! nothing was sent and nothing was answered.
//!
//! # The hazard persistence ADDS, and how it is answered
//!
//! Making the key durable creates a failure this panel did not previously
//! have. A live key is carried into the next arm of the same
//! `(instrument_id, action)` — that is the whole point — so a key that is
//! *stale* rather than genuinely outstanding would silently dedup a genuinely
//! new close into a no-op. That is the opposite failure to B4-C1 and just as
//! bad: the operator presses Close, core-api echoes the old answer, and
//! nothing is placed.
//!
//! Two things answer it, and neither is optional:
//!
//! 1. **Every live key is always visible.** `components::unresolved_keys`
//!    renders a banner above the positions panel whenever this store is
//!    non-empty, independent of what is in the table. A stale key can be
//!    surprising but it can never be *invisible*.
//! 2. **The operator can resolve one explicitly** — the banner's control,
//!    which calls [`LiveKeys::resolve`] directly. It is the only way to drop a
//!    key without an answer from the far side, and the copy beside it says
//!    what the operator must check first (the orders blotter) because that is
//!    the claim they are making by pressing it.
//!
//! # `localStorage`, deliberately unlike [`crate::order::persist`]
//!
//! `order::persist` uses `sessionStorage` and says so at length: an in-flight
//! *order* resumed across a browser session would put a whole reviewed order
//! one click from Confirm under a headline the operator has reason to trust,
//! so a stale entry there is worse than the gap it would close.
//!
//! **The trade-off inverts here.** A stale entry in this store cannot place
//! anything, cannot pre-fill anything, and cannot be confirmed — its only
//! effect is to make the next close of that same instrument *reuse* a key,
//! which is the conservative direction. Against that, `sessionStorage` is
//! per-tab, so it would leave B4-BL2's second-tab half wide open: a second tab
//! would mint fresh over a key the first tab knows is outstanding. So this one
//! uses `localStorage`, which closes both halves, and the always-visible
//! banner above is what makes the residual staleness safe rather than silent.
//!
//! Entries are session-tagged exactly as `order::persist`'s are (see
//! `crate::order::persist::session_tag`): a logout followed by a *different*
//! login must not inherit the previous operator's outstanding keys.

use serde::{Deserialize, Serialize};

use super::action::RowAction;

/// One idempotency key the broker may already be holding.
///
/// There is no "may" flag on it: being in a [`LiveKeys`] *is* the claim. See
/// the module doc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveKey {
    pub instrument_id: String,
    pub action: RowAction,
    /// The `client_order_id` that was actually sent. Never empty — see
    /// [`LiveKeys::record`].
    pub client_order_id: String,
    /// The ledger quantity the operator reviewed when this key was sent.
    /// Displayed in the banner so the fact names a concrete position rather
    /// than just an instrument.
    pub ledger_qty: String,
}

/// Every outstanding key, at most one per `(instrument_id, action)`.
///
/// A `Vec` rather than a map because it is rendered in a stable order and is
/// never more than a handful of entries — one per instrument the operator has
/// had an ambiguous close on in this browser.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveKeys {
    entries: Vec<LiveKey>,
}

impl LiveKeys {
    /// The outstanding key for this row and action, if any. This is the
    /// question `action::arm` asks before it mints, and the whole of what
    /// "the key may be live" means.
    pub fn get(&self, instrument_id: &str, action: RowAction) -> Option<&LiveKey> {
        self.entries
            .iter()
            .find(|k| k.instrument_id == instrument_id && k.action == action)
    }

    /// Record a key as outstanding, replacing any previous key for the same
    /// `(instrument_id, action)`.
    ///
    /// **An empty key is ignored.** `RowAction::CancelOrders` places no order
    /// and therefore mints nothing, so there is no dedup for it to key; an
    /// entry with an empty `client_order_id` would make `get` hand `arm` an
    /// empty string to "carry over", which is indistinguishable from minting
    /// nothing and would quietly suppress a real mint if that action ever grew
    /// one.
    pub fn record(
        &mut self,
        instrument_id: &str,
        action: RowAction,
        client_order_id: &str,
        ledger_qty: &str,
    ) {
        if client_order_id.is_empty() {
            return;
        }
        let entry = LiveKey {
            instrument_id: instrument_id.to_string(),
            action,
            client_order_id: client_order_id.to_string(),
            ledger_qty: ledger_qty.to_string(),
        };
        match self
            .entries
            .iter_mut()
            .find(|k| k.instrument_id == instrument_id && k.action == action)
        {
            Some(slot) => *slot = entry,
            None => self.entries.push(entry),
        }
    }

    /// Drop the outstanding key for this row and action — the far side gave a
    /// definite answer about it, or the operator has explicitly resolved it
    /// from the banner.
    ///
    /// Idempotent: resolving a key that is not there is a no-op, which is what
    /// lets `settle` call it unconditionally on every definite outcome.
    pub fn resolve(&mut self, instrument_id: &str, action: RowAction) {
        self.entries
            .retain(|k| !(k.instrument_id == instrument_id && k.action == action));
    }

    /// Every outstanding key, in the order they became outstanding.
    pub fn iter(&self) -> impl Iterator<Item = &LiveKey> {
        self.entries.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// The `localStorage` key. Versioned so an incompatible shape change reads as
/// "nothing stored" rather than an error on a browser that still holds the
/// previous shape — the same discipline as `order::persist`'s `STORAGE_KEY`.
#[cfg(feature = "web")]
const STORAGE_KEY: &str = "capybara.trading.live_close_keys.v1";

/// The stored shape: the keys plus the session tag that scopes them to one
/// authenticated user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedLiveKeys {
    session_tag: String,
    keys: LiveKeys,
}

/// Serialize the store for `localStorage`. Pure, so it is unit-tested
/// directly rather than only through the browser-only calls below.
pub fn serialize(keys: &LiveKeys, username: Option<&str>) -> String {
    // Every field is a String or a plain enum, so this cannot fail — the same
    // reasoning (and the same test discipline) as `order::persist::serialize`.
    serde_json::to_string(&PersistedLiveKeys {
        session_tag: crate::order::persist::session_tag(username),
        keys: keys.clone(),
    })
    .expect("PersistedLiveKeys always serializes")
}

/// The inverse. Anything unreadable — corrupt, an incompatible previous
/// build, or an entry belonging to a different authenticated user — reads as
/// an **empty** store.
///
/// Reading a foreign or corrupt entry as empty is the fail-safe direction here
/// in a way it would not be for an order: an empty store means the next close
/// mints a fresh key, which is exactly the pre-existing behaviour this module
/// improves on, whereas honouring a foreign entry would carry one operator's
/// outstanding key into another's close.
pub fn deserialize(raw: &str, username: Option<&str>) -> LiveKeys {
    let Ok(persisted) = serde_json::from_str::<PersistedLiveKeys>(raw) else {
        return LiveKeys::default();
    };
    if persisted.session_tag != crate::order::persist::session_tag(username) {
        dioxus::logger::tracing::warn!(
            "discarding persisted live close keys: they belong to a different \
             authenticated user than the current session"
        );
        return LiveKeys::default();
    }
    persisted.keys
}

/// Write the store out. Called after every mutation of it, so a reload or a
/// second tab sees the same outstanding keys.
#[cfg(feature = "web")]
pub fn save(keys: &LiveKeys, username: Option<&str>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(Some(storage)) = window.local_storage() else {
        return;
    };
    // Best-effort, exactly as `order::persist::save_in_flight` is: a quota
    // error or storage disabled by browser policy must not panic a page that
    // is actively placing an order. Failing to write leaves the pre-existing
    // in-memory behaviour, which is strictly what this module improves on.
    let _ = storage.set_item(STORAGE_KEY, &serialize(keys, username));
}

#[cfg(not(feature = "web"))]
pub fn save(_keys: &LiveKeys, _username: Option<&str>) {}

/// Read the store back. Called from a post-hydration effect in
/// `screens::trading`, never from a `use_signal` initializer — that would run
/// during the first render and diverge structurally from the server's.
#[cfg(feature = "web")]
pub fn load(username: Option<&str>) -> LiveKeys {
    let Some(window) = web_sys::window() else {
        return LiveKeys::default();
    };
    let Ok(Some(storage)) = window.local_storage() else {
        return LiveKeys::default();
    };
    let Ok(Some(raw)) = storage.get_item(STORAGE_KEY) else {
        return LiveKeys::default();
    };
    deserialize(&raw, username)
}

#[cfg(not(feature = "web"))]
pub fn load(_username: Option<&str>) -> LiveKeys {
    LiveKeys::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: Option<&str> = Some("alice");

    fn with_one() -> LiveKeys {
        let mut keys = LiveKeys::default();
        keys.record("BTC-USD.X", RowAction::Close, "capy-1", "0.5");
        keys
    }

    #[test]
    fn a_recorded_key_is_found_by_its_instrument_and_action() {
        let keys = with_one();
        assert_eq!(
            keys.get("BTC-USD.X", RowAction::Close)
                .map(|k| k.client_order_id.as_str()),
            Some("capy-1")
        );
        assert_eq!(keys.len(), 1);
    }

    #[test]
    fn a_key_is_scoped_to_exactly_one_instrument_and_one_action() {
        // The store's whole safety depends on a key never leaking onto a
        // different intent: a key that did would silently dedup a genuinely
        // new close into a no-op.
        let keys = with_one();
        assert!(keys.get("ETH-USD.X", RowAction::Close).is_none());
        assert!(keys.get("BTC-USD.X", RowAction::CancelOrders).is_none());
    }

    #[test]
    fn recording_the_same_row_twice_replaces_rather_than_accumulates() {
        let mut keys = with_one();
        keys.record("BTC-USD.X", RowAction::Close, "capy-2", "0.25");
        assert_eq!(keys.len(), 1, "one key per (instrument, action)");
        assert_eq!(
            keys.get("BTC-USD.X", RowAction::Close)
                .map(|k| k.client_order_id.as_str()),
            Some("capy-2")
        );
    }

    #[test]
    fn an_empty_key_is_never_recorded() {
        // `RowAction::CancelOrders` mints nothing. An entry with an empty key
        // would make `get` hand `arm` an empty string to carry over.
        let mut keys = LiveKeys::default();
        keys.record("AAPL.US", RowAction::CancelOrders, "", "10");
        assert!(keys.is_empty());
    }

    #[test]
    fn resolving_is_idempotent_and_scoped() {
        let mut keys = with_one();
        keys.resolve("ETH-USD.X", RowAction::Close);
        assert_eq!(
            keys.len(),
            1,
            "resolving another row must not touch this one"
        );
        keys.resolve("BTC-USD.X", RowAction::Close);
        assert!(keys.is_empty());
        keys.resolve("BTC-USD.X", RowAction::Close); // must not panic
        assert!(keys.is_empty());
    }

    #[test]
    fn the_store_round_trips_through_storage() {
        // THE B4-BL2 property: what survives a reload is the key itself, or
        // the next Close mints fresh over an order that may be resting at the
        // broker.
        let keys = with_one();
        let restored = deserialize(&serialize(&keys, USER), USER);
        assert_eq!(restored, keys);
    }

    #[test]
    fn a_stored_entry_from_a_different_user_reads_as_empty() {
        let raw = serialize(&with_one(), Some("alice"));
        assert!(
            deserialize(&raw, Some("mallory")).is_empty(),
            "one operator's outstanding key must not carry into another's close"
        );
        assert!(
            !deserialize(&raw, Some("alice")).is_empty(),
            "the SAME operator must still recover their key across a reload"
        );
    }

    #[test]
    fn garbage_reads_as_an_empty_store_rather_than_panicking() {
        for raw in ["", "not json", "{}", r#"{"keys": 5}"#] {
            assert!(deserialize(raw, USER).is_empty(), "{raw:?}");
        }
    }

    #[test]
    fn the_non_web_storage_pair_is_always_a_no_op() {
        // What makes it safe for `screens::trading` to call these
        // unconditionally on the server build.
        assert!(load(USER).is_empty());
        save(&with_one(), USER); // must not panic
    }
}
