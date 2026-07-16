//! Argon2id password hashing (PHC strings) + a lazily-computed dummy hash for
//! the login timing-oracle guard. Never logs the password.

use std::sync::OnceLock;

use argon2::password_hash::{
    rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
};
use argon2::Argon2;

/// Hash a password to an Argon2id PHC string (random per-hash salt).
pub fn hash(password: &str) -> Result<String, argon2::password_hash::Error> {
    let salt = SaltString::generate(&mut OsRng);
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)?
        .to_string())
}

/// Verify a password against a stored PHC hash. `false` on any parse/verify
/// failure — never panics, never logs the password.
pub fn verify(password: &str, phc: &str) -> bool {
    match PasswordHash::new(phc) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// A lazily-computed valid PHC hash of a throwaway secret. Login verifies the
/// supplied password against this when the username is unknown, so response
/// time does not reveal whether an account exists.
pub fn dummy_hash() -> &'static str {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| hash("account-enumeration-guard").expect("dummy hash"))
        .as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_then_verify_roundtrips() {
        let h = hash("s3cret-pw").unwrap();
        assert!(verify("s3cret-pw", &h));
    }

    #[test]
    fn wrong_password_rejected() {
        let h = hash("s3cret-pw").unwrap();
        assert!(!verify("nope", &h));
    }

    #[test]
    fn hash_is_argon2_phc_not_plaintext() {
        let h = hash("s3cret-pw").unwrap();
        assert!(h.starts_with("$argon2"));
        assert!(!h.contains("s3cret-pw"));
    }

    #[test]
    fn verify_rejects_garbage_phc() {
        assert!(!verify("x", "not-a-phc-string"));
    }

    #[test]
    fn dummy_hash_is_valid_and_stable() {
        let a = dummy_hash();
        assert!(a.starts_with("$argon2"));
        assert_eq!(a, dummy_hash());
    }
}
