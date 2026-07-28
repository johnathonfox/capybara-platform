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
