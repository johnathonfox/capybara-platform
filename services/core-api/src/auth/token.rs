//! Opaque session/CSRF token generation and session-token hashing. Raw
//! tokens are never stored (only their sha256). The constant-time byte
//! compare used to check bearer/CSRF tokens against these lives in
//! `common::ct::ct_eq` — shared with mcp-server's bearer gate — rather than
//! duplicated here.

use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};

/// 32 CSPRNG bytes, url-safe base64 (43 chars). Used for both the session
/// cookie value and the CSRF token.
pub fn new_opaque_token() -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

pub fn new_csrf_token() -> String {
    new_opaque_token()
}

/// sha256(raw) as base64 — the value stored in `sessions.token_hash`. Only the
/// hash is persisted, so a DB read never yields a usable session cookie.
pub fn hash_token(raw: &str) -> String {
    STANDARD_NO_PAD.encode(Sha256::digest(raw.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_token_is_urlsafe_and_long() {
        let t = new_opaque_token();
        assert!(t.len() >= 43);
        assert!(t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }
    #[test]
    fn tokens_differ() {
        assert_ne!(new_opaque_token(), new_opaque_token());
    }
    #[test]
    fn hash_token_is_stable_and_not_raw() {
        assert_eq!(hash_token("abc"), hash_token("abc"));
        assert_ne!(hash_token("abc"), "abc");
    }
}
