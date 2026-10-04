//! bank-sync: read-only net worth from Plaid (DECISIONS 18).
//!
//! The only crate that links the Plaid client. It owns the `banking`
//! database, keeps Plaid access tokens encrypted at rest, syncs balances on a
//! timer, and serves a small bearer-token API that only core-api calls (the
//! operator reaches it through core-api's `/banking/*` routes, never
//! directly). It never moves money: no Transfer, no Payment Initiation.

pub mod bank;
pub mod classify;
pub mod config;
pub mod db;
pub mod http;
pub mod seal;
pub mod sync;
