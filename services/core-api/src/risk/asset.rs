//! Per-asset broker facts with a short-TTL in-memory cache (PLAN A3; replaces
//! the old shortability-only cache). Alpaca's `GET /v2/assets/{symbol}`
//! answers both questions the pre-trade gates ask:
//!
//! - **May this be opened?** ([`Listing`]) — only for an equity outside
//!   `instruments.yaml` (DECISIONS 20). It fails closed: no answer, no open.
//! - **May this be shorted?** (`shortable`) — the existing shortability gate.
//!
//! I/O-agnostic like before: [`AssetCache::get_or_fetch`] takes the fetch as
//! a closure, so production wires the paced `TradingClient` and tests inject a
//! fake. Exits never consult this cache's listing (DECISIONS 20).

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

/// Whether the broker lists the asset as something an order may open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    /// `status == active`, `tradable == true`, `class == us_equity`.
    Tradable,
    /// Listed, but not openable; the reason is a short fixed tag.
    NotTradable(&'static str),
    /// The broker has no such asset (404).
    NotListed,
}

impl Listing {
    /// From the three broker fields the gate reads.
    pub fn from_flags(active: bool, tradable: bool, us_equity: bool) -> Self {
        if !us_equity {
            Listing::NotTradable("not a US equity")
        } else if !active {
            Listing::NotTradable("inactive")
        } else if !tradable {
            Listing::NotTradable("not tradable at the broker")
        } else {
            Listing::Tradable
        }
    }
}

/// What the broker says about one asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetFacts {
    pub listing: Listing,
    pub shortable: Option<bool>,
}

impl AssetFacts {
    pub const NOT_LISTED: AssetFacts = AssetFacts {
        listing: Listing::NotListed,
        shortable: None,
    };
}

/// A brief cache of broker asset facts, keyed by Alpaca symbol. Only a
/// definitive answer (including "not listed") is cached; a failed fetch
/// (`None`) is returned uncached, so a vendor blip is retried on the next
/// order instead of being pinned for the TTL.
pub struct AssetCache {
    ttl: Duration,
    entries: Mutex<HashMap<String, (Instant, AssetFacts)>>,
}

impl AssetCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Fresh cached facts for `symbol`, else run `fetch` and cache a
    /// definitive answer. The lock is never held across the `await`.
    pub async fn get_or_fetch<F, Fut>(&self, symbol: &str, fetch: F) -> Option<AssetFacts>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<AssetFacts>>,
    {
        if let Some(hit) = self.fresh(symbol).await {
            return Some(hit);
        }
        let fetched = fetch().await;
        if let Some(facts) = fetched {
            self.entries
                .lock()
                .await
                .insert(symbol.to_string(), (Instant::now(), facts));
        }
        fetched
    }

    async fn fresh(&self, symbol: &str) -> Option<AssetFacts> {
        let entries = self.entries.lock().await;
        let (stored_at, facts) = entries.get(symbol)?;
        (stored_at.elapsed() <= self.ttl).then_some(*facts)
    }
}

/// Where a route outside the order path learns an equity's broker facts:
/// whether it may be opened ([`Listing`]) and shorted. Briefs read the
/// shortable flag (SB-2); following an equity reads the listing (#256,
/// DECISIONS 23). [`AssetCache`] stays I/O-agnostic; this is the wired handle
/// around it.
#[derive(Clone)]
pub enum AssetLookup {
    /// No broker client here (submission disarmed): nothing is known. A
    /// caller that needs the listing must fail closed on it.
    Unchecked,
    /// The order path's paced client, behind a short cache of its own.
    Broker {
        client: Arc<crate::submit::alpaca::TradingClient>,
        cache: Arc<AssetCache>,
    },
    /// Fixed answers by Alpaca symbol (tests).
    Fixed(Arc<HashMap<String, AssetFacts>>),
}

impl AssetLookup {
    /// The broker's facts for `alpaca_symbol`, or `None` when not known:
    /// unchecked, a failed read, or a symbol a fixed table does not hold.
    /// "Not listed" is a definitive answer, not `None`.
    pub async fn facts(&self, alpaca_symbol: &str) -> Option<AssetFacts> {
        match self {
            AssetLookup::Unchecked => None,
            AssetLookup::Broker { client, cache } => {
                cache
                    .get_or_fetch(alpaca_symbol, || client.fetch_asset(alpaca_symbol))
                    .await
            }
            AssetLookup::Fixed(answers) => answers.get(alpaca_symbol).copied(),
        }
    }

    /// `Some(false)`: the broker will not short `alpaca_symbol`. `None`: not
    /// known (unchecked, a failed read, not listed, or no flag in the answer).
    pub async fn shortable(&self, alpaca_symbol: &str) -> Option<bool> {
        self.facts(alpaca_symbol).await.and_then(|f| f.shortable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TRADABLE: AssetFacts = AssetFacts {
        listing: Listing::Tradable,
        shortable: Some(true),
    };

    #[test]
    fn listing_reads_the_three_flags_in_order() {
        assert_eq!(Listing::from_flags(true, true, true), Listing::Tradable);
        assert_eq!(
            Listing::from_flags(true, true, false),
            Listing::NotTradable("not a US equity")
        );
        assert_eq!(
            Listing::from_flags(false, true, true),
            Listing::NotTradable("inactive")
        );
        assert_eq!(
            Listing::from_flags(true, false, true),
            Listing::NotTradable("not tradable at the broker")
        );
    }

    #[tokio::test]
    async fn caches_a_definitive_answer_and_avoids_a_second_fetch() {
        let cache = AssetCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);
        for _ in 0..2 {
            let got = cache
                .get_or_fetch("F", || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Some(TRADABLE)
                })
                .await;
            assert_eq!(got, Some(TRADABLE));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn not_listed_is_definitive_and_cached() {
        let cache = AssetCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);
        for _ in 0..2 {
            cache
                .get_or_fetch("ZZZZ", || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Some(AssetFacts::NOT_LISTED)
                })
                .await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_fetch_is_not_cached() {
        let cache = AssetCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);
        for _ in 0..2 {
            assert_eq!(
                cache
                    .get_or_fetch("F", || async {
                        calls.fetch_add(1, Ordering::SeqCst);
                        None
                    })
                    .await,
                None
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_stale_entry_is_refetched() {
        let cache = AssetCache::new(Duration::ZERO);
        let calls = AtomicUsize::new(0);
        for _ in 0..2 {
            cache
                .get_or_fetch("F", || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Some(TRADABLE)
                })
                .await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
