//! Opaque session/CSRF token generation, session-token hashing, and a
//! constant-time byte compare. Raw tokens are never stored (only their sha256).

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

/// Length-checked constant-time equality (over equal-length content).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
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
    #[test]
    fn ct_eq_basic() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
