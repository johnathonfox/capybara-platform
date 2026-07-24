//! Constant-time byte comparison for secrets (bearer tokens, CSRF tokens,
//! session-cookie material). A plain `==` on a `String`/`&[u8]` short-circuits
//! on the first mismatched byte, which leaks timing information an attacker
//! can use to recover a secret one byte at a time. `ct_eq` always walks the
//! full length of the shorter-checked inputs with no data-dependent branch,
//! so the compare takes the same time regardless of where (or whether) the
//! inputs first differ.
//!
//! Shared by every service that gates a route on a bearer/service token
//! (`core-api`'s `BOT_SERVICE_TOKEN` + CSRF check, `mcp-server`'s
//! `MCP_API_TOKEN`) so the constant-time property lives in exactly one place.

/// Length-checked constant-time equality (over equal-length content).
///
/// A length mismatch returns `false` immediately — that leaks only the
/// length, not the content, and is standard practice for constant-time
/// compares (the length of a secret is not itself sensitive here). Once
/// lengths match, every byte pair is XORed and accumulated with no early
/// return, so equal-length inputs always take the same number of steps.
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
    fn equal_slices_are_equal() {
        assert!(ct_eq(b"secret-token", b"secret-token"));
    }

    #[test]
    fn one_byte_different_same_length_is_not_equal() {
        assert!(!ct_eq(b"secret-token", b"secret-toked"));
    }

    #[test]
    fn different_length_is_not_equal() {
        assert!(!ct_eq(b"abc", b"ab"));
        assert!(!ct_eq(b"ab", b"abc"));
    }

    #[test]
    fn empty_vs_empty_is_equal() {
        assert!(ct_eq(b"", b""));
    }
}
