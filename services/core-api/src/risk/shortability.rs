//! Per-asset shortability lookup with a short-TTL in-memory cache. Alpaca's
//! `GET /v2/assets/{symbol}` carries a boolean `"shortable"` flag; assets rarely
//! change, so a brief cache avoids a REST round-trip on every order.
//!
//! The cache is deliberately I/O-agnostic: [`ShortabilityCache::get_or_fetch`]
//! takes the fetch as a closure, so production wires it to the paced
//! `TradingClient` while tests inject an in-memory fake (and assert cache hits)
//! without ever touching the network. The vendor call itself lives in
//! `submit/alpaca.rs::fetch_shortable` — the ONLY place core-api calls the
//! broker.

use std::collections::HashMap;
use std::future::Future;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

/// A brief in-memory cache of per-asset `shortable` flags, keyed by the Alpaca
/// venue symbol. `None` results (unknown / fetch failed) are NOT cached — only
/// a definitive `Some(bool)` from the broker is stored, so a transient failure
/// is retried on the next order rather than pinned for the whole TTL.
pub struct ShortabilityCache {
    ttl: Duration,
    entries: Mutex<HashMap<String, (Instant, bool)>>,
}

impl ShortabilityCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Return the cached `shortable` flag for `symbol` if still fresh, else run
    /// `fetch`, cache any definitive answer, and return it. A `None` from
    /// `fetch` (unknown / vendor error) is returned but never cached. The lock
    /// is never held across the `await`, so concurrent lookups of different
    /// symbols do not serialize on the fetch.
    pub async fn get_or_fetch<F, Fut>(&self, symbol: &str, fetch: F) -> Option<bool>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<bool>>,
    {
        if let Some(hit) = self.fresh(symbol).await {
            return Some(hit);
        }
        let fetched = fetch().await;
        if let Some(flag) = fetched {
            self.entries
                .lock()
                .await
                .insert(symbol.to_string(), (Instant::now(), flag));
        }
        fetched
    }

    async fn fresh(&self, symbol: &str) -> Option<bool> {
        let entries = self.entries.lock().await;
        let (stored_at, flag) = entries.get(symbol)?;
        if stored_at.elapsed() <= self.ttl {
            Some(*flag)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn caches_a_definitive_flag_and_avoids_a_second_fetch() {
        let cache = ShortabilityCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);
        let fetch = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Some(true)
        };

        let a = cache.get_or_fetch("AAPL", fetch).await;
        let b = cache
            .get_or_fetch("AAPL", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Some(true)
            })
            .await;

        assert_eq!(a, Some(true));
        assert_eq!(b, Some(true));
        // Second lookup was a cache hit: exactly one underlying fetch ran.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_false_flag_gates_and_is_also_cached() {
        let cache = ShortabilityCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);

        let first = cache
            .get_or_fetch("SOXL", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Some(false)
            })
            .await;
        let second = cache
            .get_or_fetch("SOXL", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Some(false)
            })
            .await;

        assert_eq!(first, Some(false));
        assert_eq!(second, Some(false));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_unknown_result_is_not_cached_and_is_retried() {
        let cache = ShortabilityCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);

        let first = cache
            .get_or_fetch("BADSYM", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                None
            })
            .await;
        let second = cache
            .get_or_fetch("BADSYM", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Some(true)
            })
            .await;

        assert_eq!(first, None);
        // The None was not cached, so the second call fetched again.
        assert_eq!(second, Some(true));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn an_expired_entry_is_refetched() {
        let cache = ShortabilityCache::new(Duration::from_millis(0));
        let calls = AtomicUsize::new(0);

        let _ = cache
            .get_or_fetch("AAPL", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Some(true)
            })
            .await;
        // TTL is zero, so the stored entry is already stale on the next lookup.
        let _ = cache
            .get_or_fetch("AAPL", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Some(true)
            })
            .await;

        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
