//! A deterministic, dependency-free digest.
//!
//! `std`'s `DefaultHasher` is randomly seeded per process and its algorithm is
//! explicitly unspecified across releases, so it cannot be used for anything
//! whose value must be reproducible — which is every use here: a strategy
//! lineage id derived from a brief, and a spec fingerprint compared across
//! versions recorded days apart by different processes.
//!
//! FNV-1a is chosen for being trivially reproducible rather than for strength.
//! **It is not a cryptographic hash.** Nothing here defends against an
//! adversary choosing colliding inputs; both callers compare our own values
//! for equality, they do not authenticate them.

/// FNV-1a offset basis, 64-bit.
const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a prime, 64-bit.
const PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a over `text`'s bytes.
pub fn fnv1a(text: &str) -> u64 {
    let mut hash = OFFSET_BASIS;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// [`fnv1a`] rendered as 16 lowercase hex digits — the form stored in a report
/// and compared by eye between two versions.
pub fn fnv1a_hex(text: &str) -> String {
    format!("{:016x}", fnv1a(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_input_always_digests_identically() {
        assert_eq!(fnv1a("btc-usd-x"), fnv1a("btc-usd-x"));
        assert_eq!(fnv1a_hex("").len(), 16, "always padded to 16 hex digits");
    }

    /// The property both callers depend on: a small change must be visible.
    /// A spec differing only in `lookback_bars` is a DIFFERENT strategy, and
    /// treating the two as one is the mistake the fingerprint exists to stop.
    #[test]
    fn a_one_character_change_changes_the_digest() {
        assert_ne!(
            fnv1a(r#"{"lookback_bars":360}"#),
            fnv1a(r#"{"lookback_bars":120}"#)
        );
        assert_ne!(fnv1a("a"), fnv1a("b"));
    }

    /// Pinned against the published FNV-1a 64-bit test vectors, so a
    /// "harmless" refactor of the loop cannot silently change every
    /// fingerprint and lineage id ever derived.
    #[test]
    fn matches_the_published_fnv1a_vectors() {
        assert_eq!(fnv1a(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a("foobar"), 0x8594_4171_f739_67e8);
    }
}
