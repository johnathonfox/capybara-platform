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
/// Call this **once per distinct order intent**. Two callers:
/// `crate::order::state::review` (the order ticket) and
/// `crate::trading::action::arm` (the positions panel's per-row Close), each
/// minting once per intent and reusing the key on every retry of it.
/// Re-minting on every edit is a hard requirement: core-api's duplicate branch
/// echoes the prior order for a reused key *without comparing request bodies*,
/// so a key reused across a changed order returns a success response
/// describing a different order while the new one is silently never placed.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minted_id_has_the_exact_shape_core_api_accepts() {
        // `capy-` + a lowercase hyphenated UUID = 5 + 36 characters.
        let id = new_client_order_id();
        assert!(id.starts_with(CLIENT_ORDER_ID_PREFIX), "{id}");
        assert_eq!(id.len(), 41, "{id}");
        assert_eq!(
            id.matches('-').count(),
            5,
            "prefix hyphen + 4 UUID hyphens: {id}"
        );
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
