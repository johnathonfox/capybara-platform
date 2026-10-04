//! Linking, syncing, snapshots and removal. Generic over [`Bank`] so the
//! whole flow is tested against a fake Plaid and a real Postgres.

use std::sync::Arc;

use chrono::{NaiveDate, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use sqlx::PgPool;

use crate::bank::{Bank, BankError, ItemAccounts};
use crate::classify::{self, Balance, Totals};
use crate::db::{self, AccountView, AccountWrite, ItemView, SealedItem};
use crate::seal::Sealer;

/// The error codes that mean Plaid no longer knows this item, so removing it
/// locally is all that is left to do.
const GONE_AT_PLAID: &[&str] = &["ITEM_NOT_FOUND", "INVALID_ACCESS_TOKEN"];

/// Stored on an item whose sealed token no longer opens (the key changed).
pub const TOKEN_UNREADABLE: &str = "TOKEN_UNREADABLE";

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Bank(#[from] BankError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error("the stored access token cannot be opened; disconnect and link this bank again")]
    TokenUnreadable,
    #[error("token could not be sealed")]
    Seal,
    #[error("no such item")]
    NotFound,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub items: Vec<ItemView>,
    pub accounts: Vec<AccountView>,
    pub totals: Totals,
}

pub struct Syncer<B: Bank> {
    pub pool: PgPool,
    pub bank: Arc<B>,
    pub sealer: Arc<Sealer>,
}

impl<B: Bank> Clone for Syncer<B> {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            bank: Arc::clone(&self.bank),
            sealer: Arc::clone(&self.sealer),
        }
    }
}

fn to_writes(got: &ItemAccounts) -> Vec<AccountWrite> {
    got.accounts
        .iter()
        .map(|a| AccountWrite {
            account_id: a.account_id.clone(),
            name: a.name.clone(),
            official_name: a.official_name.clone(),
            mask: a.mask.clone(),
            plaid_type: a.plaid_type.clone(),
            subtype: a.subtype.clone(),
            asset_class: classify::classify(&a.plaid_type, a.subtype.as_deref())
                .as_str()
                .to_string(),
            current: a.current,
            available: a.available,
            credit_limit: a.limit,
            currency: a.currency.clone(),
        })
        .collect()
}

impl<B: Bank> Syncer<B> {
    fn open(&self, item: &SealedItem) -> Result<SecretString, SyncError> {
        self.sealer
            .open(&item.item_id, &item.token_sealed)
            .map(SecretString::from)
            .map_err(|_| SyncError::TokenUnreadable)
    }

    pub async fn link_token(&self) -> Result<String, SyncError> {
        Ok(self.bank.link_token().await?)
    }

    /// Exchange Link's public token, store the sealed access token, and run
    /// the item's first sync. Returns the item id. A failed first sync still
    /// leaves the item linked (with its error shown), so the operator never
    /// ends up with a half-linked bank they cannot see or remove.
    pub async fn link(
        &self,
        public_token: &str,
        institution_id: Option<&str>,
        institution_name: Option<&str>,
    ) -> Result<String, SyncError> {
        let (item_id, token) = self.bank.exchange(public_token).await?;
        let sealed = self
            .sealer
            .seal(&item_id, token.expose_secret())
            .map_err(|_| SyncError::Seal)?;
        db::insert_item(
            &self.pool,
            &item_id,
            institution_id,
            institution_name,
            &sealed,
        )
        .await?;
        tracing::info!(item_id = %item_id, institution = ?institution_name, "bank linked");
        let item = SealedItem {
            item_id: item_id.clone(),
            token_sealed: sealed,
        };
        if let Err(e) = self.sync_item(&item).await {
            tracing::warn!(item_id = %item_id, error = %e, "first sync failed");
        }
        self.snapshot().await?;
        Ok(item_id)
    }

    /// Fetch one item's accounts and store them. On failure the last good
    /// balances stay and the item records the error.
    pub async fn sync_item(&self, item: &SealedItem) -> Result<(), SyncError> {
        let token = match self.open(item) {
            Ok(t) => t,
            Err(e) => {
                db::store_sync_error(&self.pool, &item.item_id, TOKEN_UNREADABLE, &e.to_string())
                    .await?;
                return Err(e);
            }
        };
        match self.bank.accounts(&token).await {
            Ok(got) => {
                let err = got
                    .item_error
                    .as_ref()
                    .map(|(c, m)| (c.as_str(), m.as_str()));
                db::store_sync(
                    &self.pool,
                    &item.item_id,
                    got.institution_id.as_deref(),
                    &to_writes(&got),
                    err,
                )
                .await?;
                metrics::counter!("bank_sync_items_synced_total").increment(1);
                Ok(())
            }
            Err(e) => {
                db::store_sync_error(&self.pool, &item.item_id, &e.code, &e.message).await?;
                metrics::counter!("bank_sync_item_errors_total").increment(1);
                Err(e.into())
            }
        }
    }

    /// Sync every item, then record today's snapshot. One item failing
    /// never stops the others.
    pub async fn sync_all(&self) -> Result<(usize, usize), SyncError> {
        let items = db::sealed_items(&self.pool).await?;
        let mut failed = 0;
        for item in &items {
            if let Err(e) = self.sync_item(item).await {
                failed += 1;
                tracing::warn!(item_id = %item.item_id, error = %e, "item sync failed");
            }
        }
        self.snapshot().await?;
        Ok((items.len(), failed))
    }

    pub async fn snapshot(&self) -> Result<Totals, SyncError> {
        let t = totals_of(&db::accounts(&self.pool).await?);
        db::upsert_snapshot(&self.pool, Utc::now().date_naive(), &t).await?;
        Ok(t)
    }

    /// Remove the item at Plaid (so it stops being billed), then locally.
    /// If Plaid already forgot it, local removal still happens; any other
    /// Plaid failure leaves both sides as they were and says so.
    pub async fn remove(&self, item_id: &str) -> Result<(), SyncError> {
        let item = db::sealed_item(&self.pool, item_id)
            .await?
            .ok_or(SyncError::NotFound)?;
        match self.open(&item) {
            Ok(token) => match self.bank.remove(&token).await {
                Ok(()) => {}
                Err(e) if GONE_AT_PLAID.contains(&e.code.as_str()) => {}
                Err(e) => return Err(e.into()),
            },
            // The token cannot be used to remove it at Plaid; the operator
            // can remove it there from the Plaid dashboard. Locally it goes.
            Err(_) => tracing::warn!(item_id, "token unreadable; removing locally only"),
        }
        db::delete_item(&self.pool, item_id).await?;
        self.snapshot().await?;
        tracing::info!(item_id, "bank disconnected");
        Ok(())
    }

    pub async fn summary(&self) -> Result<Summary, SyncError> {
        let items = db::items(&self.pool).await?;
        let accounts = db::accounts(&self.pool).await?;
        let totals = totals_of(&accounts);
        Ok(Summary {
            items,
            accounts,
            totals,
        })
    }

    pub async fn history(&self, since: NaiveDate) -> Result<Vec<db::SnapshotView>, SyncError> {
        Ok(db::history(&self.pool, since).await?)
    }
}

pub fn totals_of(accounts: &[AccountView]) -> Totals {
    let balances: Vec<Balance> = accounts
        .iter()
        .map(|a| Balance {
            class: classify::AssetClass::parse(&a.asset_class),
            current: a.current,
            currency: a.currency.clone(),
        })
        .collect();
    classify::totals(&balances)
}
