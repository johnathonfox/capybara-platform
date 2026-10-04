//! The Plaid calls bank-sync makes, behind a trait so the sync and the HTTP
//! handlers are tested against a fake. The real impl is a thin pass-through
//! to `plaid-client-rs`.
//!
//! Deliberately absent: Transfer and Payment Initiation. This service reads
//! balances; it never moves money.

use std::future::Future;

use plaid_client_rs::link::{LinkTokenCreateRequest, LinkTokenUser};
use plaid_client_rs::{Config as PlaidConfig, Environment, PlaidClient, PlaidError};
use rust_decimal::Decimal;
use secrecy::SecretString;

use crate::config::{Config, PlaidEnv};

/// The single operator (CLAUDE.md principle 9) is the only Link user.
pub const CLIENT_USER_ID: &str = "capybara-operator";

/// One account as Plaid reported it.
#[derive(Debug, Clone)]
pub struct BankAccount {
    pub account_id: String,
    pub name: String,
    pub official_name: Option<String>,
    pub mask: Option<String>,
    pub plaid_type: String,
    pub subtype: Option<String>,
    pub current: Option<Decimal>,
    pub available: Option<Decimal>,
    pub limit: Option<Decimal>,
    pub currency: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ItemAccounts {
    pub institution_id: Option<String>,
    /// Plaid's `item.error` (code, message), e.g. `ITEM_LOGIN_REQUIRED`.
    pub item_error: Option<(String, String)>,
    pub accounts: Vec<BankAccount>,
}

/// A failed call, reduced to what is safe to store and show: Plaid's error
/// code and message, never a request body (which carries the token).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub struct BankError {
    pub code: String,
    pub message: String,
}

impl From<PlaidError> for BankError {
    fn from(e: PlaidError) -> Self {
        match e {
            PlaidError::Api {
                error_code,
                error_message,
                ..
            } => Self {
                code: error_code,
                message: error_message,
            },
            PlaidError::UnexpectedStatus { status, .. } => Self {
                code: format!("HTTP_{status}"),
                message: "unexpected response from Plaid".into(),
            },
            other => Self {
                code: "TRANSPORT".into(),
                message: other.to_string(),
            },
        }
    }
}

pub trait Bank: Send + Sync + 'static {
    fn link_token(&self) -> impl Future<Output = Result<String, BankError>> + Send;
    /// Exchange Link's public token: (item_id, access_token).
    fn exchange(
        &self,
        public_token: &str,
    ) -> impl Future<Output = Result<(String, SecretString), BankError>> + Send;
    fn accounts(
        &self,
        access_token: &SecretString,
    ) -> impl Future<Output = Result<ItemAccounts, BankError>> + Send;
    fn remove(
        &self,
        access_token: &SecretString,
    ) -> impl Future<Output = Result<(), BankError>> + Send;
}

pub struct Plaid {
    client: PlaidClient,
    products: Vec<String>,
}

impl Plaid {
    pub fn new(cfg: &Config) -> anyhow::Result<Self> {
        let client = PlaidClient::new(PlaidConfig {
            client_id: cfg.plaid_client_id.clone(),
            secret: cfg.plaid_secret.clone(),
            environment: match cfg.plaid_env {
                PlaidEnv::Sandbox => Environment::Sandbox,
                PlaidEnv::Production => Environment::Production,
            },
            ..PlaidConfig::default()
        })?;
        Ok(Self {
            client,
            products: cfg.plaid_products.clone(),
        })
    }

    /// The underlying client, for sandbox-only helpers in verification.
    pub fn client(&self) -> &PlaidClient {
        &self.client
    }
}

impl Bank for Plaid {
    async fn link_token(&self) -> Result<String, BankError> {
        let req = LinkTokenCreateRequest {
            client_name: "Capybara".into(),
            language: "en".into(),
            country_codes: vec!["US".into()],
            products: self.products.clone(),
            user: LinkTokenUser {
                client_user_id: CLIENT_USER_ID.into(),
            },
        };
        Ok(self.client.link_token_create(&req).await?.link_token)
    }

    async fn exchange(&self, public_token: &str) -> Result<(String, SecretString), BankError> {
        let r = self.client.item_public_token_exchange(public_token).await?;
        Ok((r.item_id, r.access_token))
    }

    async fn accounts(&self, access_token: &SecretString) -> Result<ItemAccounts, BankError> {
        // `/accounts/get` (cached balances), NOT `/accounts/balance/get`:
        // the live endpoint has a strict per-item limit, and the legacy app
        // 429'd on every sync calling it (docs/legacy/LESSONS.md).
        let r = self.client.accounts_get(access_token).await?;
        Ok(ItemAccounts {
            institution_id: r.item.institution_id,
            item_error: r.item.error.map(|e| {
                (
                    e.error_code,
                    e.display_message.or(e.error_message).unwrap_or_default(),
                )
            }),
            accounts: r
                .accounts
                .into_iter()
                .map(|a| BankAccount {
                    account_id: a.account_id,
                    name: a.name,
                    official_name: a.official_name,
                    mask: a.mask,
                    plaid_type: a.account_type,
                    subtype: a.subtype,
                    current: a.balances.current,
                    available: a.balances.available,
                    limit: a.balances.limit,
                    currency: a
                        .balances
                        .iso_currency_code
                        .or(a.balances.unofficial_currency_code),
                })
                .collect(),
        })
    }

    async fn remove(&self, access_token: &SecretString) -> Result<(), BankError> {
        self.client.item_remove(access_token).await?;
        Ok(())
    }
}
