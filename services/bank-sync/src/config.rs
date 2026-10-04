//! Environment configuration. Off unless `BANK_SYNC_ENABLED=true`.

use std::time::Duration;

use anyhow::{bail, Context};
use base64::Engine as _;
use common::config::{env_or, env_parse};
use secrecy::SecretString;

/// Which Plaid environment the keys belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaidEnv {
    Sandbox,
    Production,
}

impl PlaidEnv {
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sandbox" => Ok(Self::Sandbox),
            "production" => Ok(Self::Production),
            other => bail!("PLAID_ENV={other:?}: expected sandbox or production"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Production => "production",
        }
    }
}

/// Postgres connection parts. The database is `BANKING_DB` (default
/// `banking`), never the shared `PGDATABASE`: bank data lives apart from
/// everything an agent or the service token can read, and this service owns
/// its own migration ledger there.
#[derive(Debug, Clone)]
pub struct PgConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

impl PgConfig {
    pub fn from_env() -> Self {
        Self {
            host: env_or("PGHOST", "localhost"),
            port: env_parse("PGPORT", 5432),
            user: env_or("PGUSER", "trading"),
            password: env_or("PGPASSWORD", ""),
            database: env_or("BANKING_DB", "banking"),
        }
    }
}

pub struct Config {
    pub plaid_client_id: SecretString,
    pub plaid_secret: SecretString,
    pub plaid_env: PlaidEnv,
    /// Products requested at Link (`PLAID_PRODUCTS`, comma-separated).
    pub plaid_products: Vec<String>,
    /// 32-byte AES-256-GCM key for access tokens (`BANK_TOKEN_KEY`, base64).
    pub token_key: [u8; 32],
    /// Bearer token core-api presents (`BANK_SYNC_TOKEN`).
    pub api_token: SecretString,
    pub sync_every: Duration,
    pub pg: PgConfig,
}

fn required(key: &str) -> anyhow::Result<String> {
    match std::env::var(key) {
        Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
        _ => bail!("{key} is required when BANK_SYNC_ENABLED=true"),
    }
}

/// The shape of a credential, never its value: its length and whether it is
/// all lowercase hex (Plaid client ids are 24 hex characters, secrets 30).
/// Logged at startup so a swapped, quoted or truncated key is visible
/// without the key itself ever reaching a log.
pub fn key_shape(value: &str) -> String {
    let hex = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
    format!(
        "{} chars, {}",
        value.len(),
        if hex { "hex" } else { "not hex" }
    )
}

/// Decode `BANK_TOKEN_KEY`: standard base64 of exactly 32 bytes.
pub fn parse_token_key(raw: &str) -> anyhow::Result<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .context("BANK_TOKEN_KEY is not valid base64")?;
    bytes.try_into().map_err(|b: Vec<u8>| {
        anyhow::anyhow!("BANK_TOKEN_KEY must decode to 32 bytes, got {}", b.len())
    })
}

impl Config {
    /// `Ok(None)` when disabled. When enabled, every key is required and the
    /// service refuses to start naming the first one missing.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if env_or("BANK_SYNC_ENABLED", "false") != "true" {
            return Ok(None);
        }
        let products: Vec<String> = env_or("PLAID_PRODUCTS", "transactions")
            .split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if products.is_empty() {
            bail!("PLAID_PRODUCTS must name at least one product");
        }
        let every = env_parse("BANK_SYNC_INTERVAL_SECS", 6 * 3600u64);
        if every < 600 {
            bail!("BANK_SYNC_INTERVAL_SECS={every}: at least 600 (Plaid rate limits)");
        }
        Ok(Some(Self {
            plaid_client_id: SecretString::from(required("PLAID_CLIENT_ID")?),
            plaid_secret: SecretString::from(required("PLAID_SECRET")?),
            plaid_env: PlaidEnv::parse(&env_or("PLAID_ENV", "sandbox"))?,
            plaid_products: products,
            token_key: parse_token_key(&required("BANK_TOKEN_KEY")?)?,
            api_token: SecretString::from(required("BANK_SYNC_TOKEN")?),
            sync_every: Duration::from_secs(every),
            pg: PgConfig::from_env(),
        }))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn key_shape_reveals_length_and_alphabet_but_not_the_key() {
        assert_eq!(key_shape("0123456789abcdef01234567"), "24 chars, hex");
        assert_eq!(key_shape("\"abc\""), "5 chars, not hex");
        assert_eq!(key_shape(""), "0 chars, not hex");
        assert!(!key_shape("deadbeef").contains("dead"));
    }

    use super::*;

    #[test]
    fn plaid_env_parses_both_and_rejects_others() {
        assert_eq!(PlaidEnv::parse("Sandbox").unwrap(), PlaidEnv::Sandbox);
        assert_eq!(PlaidEnv::parse("production").unwrap(), PlaidEnv::Production);
        assert!(PlaidEnv::parse("development").is_err());
    }

    #[test]
    fn token_key_must_be_32_bytes_of_base64() {
        let ok = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        assert_eq!(parse_token_key(&ok).unwrap(), [7u8; 32]);
        let short = base64::engine::general_purpose::STANDARD.encode([7u8; 16]);
        assert!(parse_token_key(&short).is_err());
        assert!(parse_token_key("not base64!").is_err());
    }
}
