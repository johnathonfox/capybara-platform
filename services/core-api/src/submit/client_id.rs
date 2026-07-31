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
}
