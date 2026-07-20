//! RFC 6238 TOTP via `totp-rs`. `enroll` returns a base32 secret + otpauth URL;
//! `verify` is timestamp-injected for deterministic tests. Never logs the
//! secret. SHA1/6-digit/30s/±1-step — the authenticator-app default.

use thiserror::Error;
use totp_rs::{Algorithm, Secret, TOTP};

const ISSUER: &str = "capybara-platform";
const DIGITS: usize = 6;
const SKEW: u8 = 1;
const STEP: u64 = 30;

#[derive(Debug, Error)]
pub enum TotpError {
    #[error("totp secret decode failed")]
    Secret,
    #[error("totp build failed")]
    Build,
}

fn build(secret_bytes: Vec<u8>, user: &str) -> Result<TOTP, TotpError> {
    TOTP::new(
        Algorithm::SHA1,
        DIGITS,
        SKEW,
        STEP,
        secret_bytes,
        Some(ISSUER.to_string()),
        user.to_string(),
    )
    .map_err(|_| TotpError::Build)
}

/// Generate a fresh secret and its provisioning artifacts:
/// `(secret_base32, otpauth_url)`. The base32 is stored; the URL is returned to
/// the client once for enrollment.
pub fn enroll(user: &str) -> Result<(String, String), TotpError> {
    let bytes = Secret::generate_secret()
        .to_bytes()
        .map_err(|_| TotpError::Secret)?;
    let totp = build(bytes, user)?;
    Ok((totp.get_secret_base32(), totp.get_url()))
}

/// Verify a submitted code against a stored base32 secret at a unix-seconds
/// timestamp (inject `now` in prod; a fixed value in tests).
pub fn verify(secret_base32: &str, code: &str, unix_secs: u64) -> Result<bool, TotpError> {
    let bytes = Secret::Encoded(secret_base32.to_string())
        .to_bytes()
        .map_err(|_| TotpError::Secret)?;
    let totp = build(bytes, "user")?;
    Ok(totp.check(code, unix_secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use totp_rs::{Algorithm, Secret, TOTP};

    // RFC 6238 Appendix B published vectors: SHA1, 8 digits, ASCII seed
    // "12345678901234567890", T0=0, step=30. Authoritative published values.
    #[test]
    fn rfc6238_sha1_known_answers() {
        let totp = TOTP::new(
            Algorithm::SHA1,
            8,
            1,
            30,
            Secret::Raw(b"12345678901234567890".to_vec())
                .to_bytes()
                .unwrap(),
            Some("issuer".to_string()),
            "acct".to_string(),
        )
        .unwrap();
        assert_eq!(totp.generate(59), "94287082");
        assert_eq!(totp.generate(1111111109), "07081804");
        assert_eq!(totp.generate(1111111111), "14050471");
        assert_eq!(totp.generate(1234567890), "89005924");
        assert_eq!(totp.generate(2000000000), "69279037");
        assert!(totp.check("94287082", 59));
        assert!(!totp.check("94287082", 59 + 120)); // outside skew
    }

    #[test]
    fn enroll_then_verify_roundtrips() {
        let (secret, url) = enroll("alice@capybara").unwrap();
        assert!(url.starts_with("otpauth://totp/"));
        let ts = 1_700_000_000u64;
        let parallel = TOTP::new(
            Algorithm::SHA1,
            6,
            1,
            30,
            Secret::Encoded(secret.clone()).to_bytes().unwrap(),
            Some("capybara-platform".to_string()),
            "alice@capybara".to_string(),
        )
        .unwrap();
        let code = parallel.generate(ts);
        assert!(verify(&secret, &code, ts).unwrap());
        assert!(!verify(&secret, &code, ts + 120).unwrap()); // outside skew
        if code != "000000" {
            assert!(!verify(&secret, "000000", ts).unwrap());
        }
    }

    #[test]
    fn bad_base32_errs() {
        assert!(verify("not valid base32 !!!", "123456", 0).is_err());
    }
}
