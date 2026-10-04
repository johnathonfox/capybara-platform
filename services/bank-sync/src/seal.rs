//! Access tokens at rest: AES-256-GCM with a random 96-bit nonce per seal.
//!
//! A Plaid access token is a long-lived credential to a bank login, so it is
//! never stored or logged in clear. The item id is bound in as associated
//! data, so a sealed token copied onto another item's row fails to open
//! rather than silently serving that item's accounts.

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("random nonce unavailable")]
    Rng,
    #[error("sealed token is malformed or was sealed for another item")]
    Open,
}

pub struct Sealer {
    key: LessSafeKey,
    rng: SystemRandom,
}

impl Sealer {
    pub fn new(key: &[u8; 32]) -> Self {
        let unbound = UnboundKey::new(&AES_256_GCM, key).expect("32-byte key is valid for AES-256");
        Self {
            key: LessSafeKey::new(unbound),
            rng: SystemRandom::new(),
        }
    }

    /// `nonce || ciphertext || tag`.
    pub fn seal(&self, item_id: &str, plaintext: &str) -> Result<Vec<u8>, SealError> {
        let mut nonce = [0u8; NONCE_LEN];
        self.rng.fill(&mut nonce).map_err(|_| SealError::Rng)?;
        let mut buf = plaintext.as_bytes().to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(item_id.as_bytes()),
                &mut buf,
            )
            .map_err(|_| SealError::Open)?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&buf);
        Ok(out)
    }

    pub fn open(&self, item_id: &str, sealed: &[u8]) -> Result<String, SealError> {
        if sealed.len() < NONCE_LEN {
            return Err(SealError::Open);
        }
        let (nonce, body) = sealed.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| SealError::Open)?;
        let mut buf = body.to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(item_id.as_bytes()), &mut buf)
            .map_err(|_| SealError::Open)?;
        String::from_utf8(plain.to_vec()).map_err(|_| SealError::Open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_never_contains_the_plaintext() {
        let s = Sealer::new(&[1u8; 32]);
        let sealed = s.seal("item-1", "access-sandbox-abc").unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"access"));
        assert_eq!(s.open("item-1", &sealed).unwrap(), "access-sandbox-abc");
    }

    #[test]
    fn each_seal_uses_a_fresh_nonce() {
        let s = Sealer::new(&[1u8; 32]);
        assert_ne!(s.seal("i", "t").unwrap(), s.seal("i", "t").unwrap());
    }

    #[test]
    fn wrong_item_wrong_key_or_tampering_fails_closed() {
        let s = Sealer::new(&[1u8; 32]);
        let sealed = s.seal("item-1", "tok").unwrap();
        assert!(s.open("item-2", &sealed).is_err());
        assert!(Sealer::new(&[2u8; 32]).open("item-1", &sealed).is_err());
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(s.open("item-1", &bad).is_err());
        assert!(s.open("item-1", &[0u8; 4]).is_err());
    }
}
