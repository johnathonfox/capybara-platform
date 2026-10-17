//! Followed equities on the live equities stream (DECISIONS 23, #260).
//!
//! core-api owns the followed set (`followed_equities`, migration 0026): `SYM.US`
//! stocks outside the instrument registry that the platform streams, stores and
//! measures like registry equities. This module keeps the stream's copy of it.
//!
//! - **Reading.** [`spawn`] polls the set every `FOLLOWED_POLL_SECS` (60) from
//!   the trading database, through `followed-store`, with the `PG*` settings
//!   the pod already holds (`PGPASSWORD` maps the existing `POSTGRES_PASSWORD`
//!   secret key). No grant, secret or network path is new: feed-handlers has
//!   no egress policy, and it already reaches Postgres's network.
//! - **Failing.** A read that fails keeps the last set it had: the stream never
//!   drops a subscription because the database blinked. The failure is logged
//!   and counted (`feed_followed_read_errors_total`).
//! - **Bounding.** The set is capped in core-api (`FOLLOWED_EQUITIES_CAP`, 20).
//!   The stream applies the same cap again, oldest follow first, so a row that
//!   got past it can never widen what the one SIP socket carries.
//! - **Applying.** The stream session turns a change into `subscribe` and
//!   `unsubscribe` messages on the live socket ([`diff`]), and every reconnect
//!   subscribes the registry's equities and the current set
//!   ([`session_symbols`]). Crypto is never in the set.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use contracts::registry::Registry;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::watch;
use tracing::{info, warn};

/// The Alpaca symbols of the followed equities, as the stream holds them.
pub type FollowedSymbols = Arc<BTreeSet<String>>;

const M_READ_ERRORS: &str = "feed_followed_read_errors_total";
const M_OVER_CAP: &str = "feed_followed_over_cap_total";

/// How the stream follows the set.
#[derive(Clone, Copy, Debug)]
pub struct FollowedConfig {
    /// `FOLLOWED_POLL_SECS`, default 60.
    pub poll: Duration,
    /// `FOLLOWED_EQUITIES_CAP`, default 20: core-api's own cap (D3).
    pub cap: usize,
    /// `FEED_BACKFILL_FOLLOWED_BUDGET_MS`, default 10 000: how long a
    /// reconnect's REST backfill may spend on followed symbols, after the
    /// registry's, before the socket is read again.
    pub backfill_budget: Duration,
}

impl FollowedConfig {
    pub fn from_env() -> Self {
        Self {
            poll: Duration::from_secs(common::config::env_parse("FOLLOWED_POLL_SECS", 60u64)),
            cap: common::config::env_parse("FOLLOWED_EQUITIES_CAP", 20usize),
            backfill_budget: Duration::from_millis(common::config::env_parse(
                "FEED_BACKFILL_FOLLOWED_BUDGET_MS",
                10_000u64,
            )),
        }
    }
}

/// The Alpaca symbols to subscribe for `ids`, the followed instrument ids
/// oldest follow first: only `SYM.US` stocks outside the registry, at most
/// `cap` of them. Also returns how many valid ids the cap left out.
pub fn symbols_for(registry: &Registry, ids: &[String], cap: usize) -> (BTreeSet<String>, usize) {
    let mut symbols = BTreeSet::new();
    let mut over_cap = 0;
    for id in ids {
        if !followed_store::is_followable(registry, id) {
            continue;
        }
        let Some(symbol) = contracts::registry::equity_symbol_of_id(id) else {
            continue;
        };
        if symbols.contains(symbol) {
            continue;
        }
        if symbols.len() >= cap {
            over_cap += 1;
            continue;
        }
        symbols.insert(symbol.to_string());
    }
    (symbols, over_cap)
}

/// What a session must send to move from `held` to `wanted`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub subscribe: Vec<String>,
    pub unsubscribe: Vec<String>,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        self.subscribe.is_empty() && self.unsubscribe.is_empty()
    }
}

/// The subscribe and unsubscribe that turn `held` into `wanted`.
pub fn diff(held: &BTreeSet<String>, wanted: &BTreeSet<String>) -> Change {
    Change {
        subscribe: wanted.difference(held).cloned().collect(),
        unsubscribe: held.difference(wanted).cloned().collect(),
    }
}

/// A session's whole subscription: the registry's equities in registry order
/// (exactly what it subscribed before followed equities existed), then the
/// followed ones.
pub fn session_symbols(registry_symbols: &[String], followed: &BTreeSet<String>) -> Vec<String> {
    let mut all = registry_symbols.to_vec();
    all.extend(
        followed
            .iter()
            .filter(|s| !registry_symbols.contains(s))
            .cloned(),
    );
    all
}

/// One poll's outcome.
#[derive(Debug, PartialEq, Eq)]
pub enum Polled {
    Changed,
    Unchanged,
    /// The read failed; the last set stands.
    Failed,
}

/// Read the set once and publish it on `tx` if it changed. A failed read
/// leaves `tx` as it was.
pub async fn poll_once<F, Fut, E>(
    read: F,
    registry: &Registry,
    cap: usize,
    tx: &watch::Sender<FollowedSymbols>,
) -> Polled
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Vec<String>, E>>,
    E: std::fmt::Display,
{
    let ids = match read().await {
        Ok(ids) => ids,
        Err(e) => {
            metrics::counter!(M_READ_ERRORS).increment(1);
            warn!(error = %e, "followed equities: could not read the set; keeping the current subscriptions");
            return Polled::Failed;
        }
    };
    let (symbols, over_cap) = symbols_for(registry, &ids, cap);
    if over_cap > 0 {
        metrics::counter!(M_OVER_CAP).increment(over_cap as u64);
        warn!(
            over_cap,
            cap, "followed equities: more than the cap are followed; streaming the oldest"
        );
    }
    let changed = tx.send_if_modified(|held| {
        if **held == symbols {
            return false;
        }
        *held = Arc::new(symbols);
        true
    });
    if changed {
        Polled::Changed
    } else {
        Polled::Unchanged
    }
}

pub fn describe_metrics() {
    metrics::describe_counter!(
        M_READ_ERRORS,
        "followed-equity set reads that failed (the stream kept its subscriptions)"
    );
    metrics::describe_counter!(
        M_OVER_CAP,
        "followed equities left off the stream because the set exceeded the cap"
    );
}

/// Start polling the set; the receiver starts empty and changes as reads
/// land. The pool connects lazily, so a database that is down at boot costs
/// nothing but logged, retried reads.
pub fn spawn(registry: Arc<Registry>, cfg: FollowedConfig) -> watch::Receiver<FollowedSymbols> {
    describe_metrics();
    let (tx, rx) = watch::channel(FollowedSymbols::default());
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy_with(followed_store::trading_options());
    info!(
        poll_secs = cfg.poll.as_secs(),
        cap = cfg.cap,
        "followed equities: polling the set"
    );
    tokio::spawn(async move {
        loop {
            if poll_once(
                || followed_store::followed_ids(&pool),
                &registry,
                cfg.cap,
                &tx,
            )
            .await
                == Polled::Changed
            {
                info!(followed = ?*tx.borrow(), "followed equities: the set changed");
            }
            tokio::time::sleep(cfg.poll).await;
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn registry() -> Registry {
        Registry::load_default().unwrap()
    }

    /// Only stocks outside the registry are streamed for the set, by their
    /// Alpaca symbol; a registry id, crypto or a malformed row never is.
    #[test]
    fn the_set_streams_followable_stocks_by_their_alpaca_symbol() {
        let (symbols, over) = symbols_for(
            &registry(),
            &ids(&[
                "NVDA.US",
                "AAPL.US",
                "BTC-USD.X",
                "nvda.US",
                "BRK.B.US",
                "NVDA.US",
            ]),
            20,
        );
        assert_eq!(symbols, set(&["BRK.B", "NVDA"]));
        assert_eq!(over, 0);
    }

    /// The cap applies again here, oldest follow first.
    #[test]
    fn past_the_cap_the_oldest_follows_are_streamed() {
        let (symbols, over) = symbols_for(&registry(), &ids(&["NVDA.US", "TSLA.US", "AMD.US"]), 2);
        assert_eq!(symbols, set(&["NVDA", "TSLA"]));
        assert_eq!(over, 1);
    }

    #[test]
    fn a_change_subscribes_what_is_new_and_unsubscribes_what_is_gone() {
        let held = set(&["NVDA", "TSLA"]);
        assert_eq!(
            diff(&held, &set(&["TSLA", "AMD"])),
            Change {
                subscribe: ids(&["AMD"]),
                unsubscribe: ids(&["NVDA"]),
            }
        );
        assert!(diff(&held, &held).is_empty());
        assert_eq!(
            diff(&BTreeSet::new(), &held).subscribe,
            ids(&["NVDA", "TSLA"])
        );
    }

    /// A reconnect subscribes the registry's equities exactly as before, then
    /// the followed set.
    #[test]
    fn a_session_subscribes_the_registry_then_the_followed_set() {
        let registry_symbols = ids(&["AAPL", "SPY"]);
        assert_eq!(
            session_symbols(&registry_symbols, &set(&["TSLA", "NVDA"])),
            ids(&["AAPL", "SPY", "NVDA", "TSLA"])
        );
        assert_eq!(
            session_symbols(&registry_symbols, &BTreeSet::new()),
            registry_symbols
        );
    }

    /// A failed read keeps the set the stream holds; a successful one
    /// replaces it, and an identical one is not a change.
    #[tokio::test]
    async fn a_failed_read_keeps_the_current_set() {
        let r = registry();
        let (tx, mut rx) = watch::channel(FollowedSymbols::default());

        let ok = poll_once(|| async { Ok::<_, String>(ids(&["NVDA.US"])) }, &r, 20, &tx).await;
        assert_eq!(ok, Polled::Changed);
        assert!(rx.has_changed().unwrap());
        assert_eq!(**rx.borrow_and_update(), set(&["NVDA"]));

        let failed = poll_once(|| async { Err::<Vec<String>, _>("db down") }, &r, 20, &tx).await;
        assert_eq!(failed, Polled::Failed);
        assert!(!rx.has_changed().unwrap(), "a failed read changes nothing");
        assert_eq!(**rx.borrow(), set(&["NVDA"]));

        let same = poll_once(|| async { Ok::<_, String>(ids(&["NVDA.US"])) }, &r, 20, &tx).await;
        assert_eq!(same, Polled::Unchanged);
        assert!(!rx.has_changed().unwrap());

        let none = poll_once(|| async { Ok::<_, String>(Vec::new()) }, &r, 20, &tx).await;
        assert_eq!(none, Polled::Changed, "an empty set is a real answer");
        assert!(rx.borrow_and_update().is_empty());
    }
}
