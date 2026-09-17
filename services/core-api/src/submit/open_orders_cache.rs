//! A short-TTL, single-flight cache of the broker's account-wide open orders,
//! shared by every `GET /orders/working` caller (#154 review).
//!
//! Every signal-based bot reads its working orders once per bar, and the broker
//! read behind it (`TradingClient::list_open_orders`) is account-wide and
//! paced (~200 req/min shared with every order, close and sweep). Bars close on
//! the same minute for every bot, so without this N bots cost N paced reads for
//! one answer. Filtering to one strategy happens after the read, per caller.
//!
//! **Staleness must never hide an entry its caller just placed** -- that would
//! bring back the double entry. Two rules guarantee it:
//! - the cache is keyed on the broker client's mutation generation
//!   (`TradingClient::mutation_generation`), which every placement and every
//!   cancel bumps once the call returns (success or error: an error can arrive
//!   after the broker acted), so no list read before it is served afterwards --
//!   order submission, Close, panic and the protection sweep alike;
//! - a read that was in flight when the generation moved is returned to its own
//!   waiters but never stored, since it may predate the mutation.
//!
//! A bot reads its working orders on its NEXT bar, strictly after its own
//! placement returned, so it always sees a list fetched after that placement.
//! The one remaining window -- a different symbol of the same bot deciding in
//! the same instant -- is covered in the interpreter, which counts an entry it
//! has decided but not yet seen filled toward `max_positions`.
//!
//! **Per process, and that is only safe because of a margin.** core-api runs as
//! more than one replica with no session affinity, and nothing invalidates
//! across them: a placement through replica A leaves replica B's list as it
//! was. Invalidation alone therefore does not carry the property above -- the
//! TTL does. A bot reads its working orders once per bar, the shortest spec
//! timeframe is 1m, so a list no older than
//! `config::MAX_WORKING_ORDERS_CACHE_TTL_MS` (10s, enforced at startup) was
//! always read after the bot's own placement a whole bar earlier. Raising the
//! TTL toward a bar's width, or adding a sub-minute timeframe, breaks that and
//! must come with cross-replica invalidation.
//!
//! Like `risk::shortability`, I/O-agnostic: the fetch is a closure, so tests
//! drive it without a broker.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::value::RawValue;
use tokio::sync::Mutex;

pub type OpenOrders = Arc<Vec<Box<RawValue>>>;

struct Cached {
    read_at: Instant,
    generation: u64,
    orders: OpenOrders,
}

pub struct OpenOrdersCache {
    ttl: Duration,
    /// Held across the fetch on purpose: concurrent callers wait for the one
    /// broker read instead of each making their own (the broker calls are
    /// paced one at a time anyway).
    entry: Mutex<Option<Cached>>,
}

impl OpenOrdersCache {
    /// `ttl` of zero disables caching: every call reads the broker.
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entry: Mutex::new(None),
        }
    }

    /// The cached open orders if read within `ttl` at the current mutation
    /// generation (`generation_now`, the broker client's), else `fetch` them.
    /// A failed fetch is returned and never cached.
    pub async fn get_or_fetch<G, F, Fut, E>(
        &self,
        generation_now: G,
        fetch: F,
    ) -> Result<OpenOrders, E>
    where
        G: Fn() -> u64,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<Box<RawValue>>, E>>,
    {
        let mut entry = self.entry.lock().await;
        let generation = generation_now();
        if let Some(cached) = entry.as_ref() {
            if cached.generation == generation && cached.read_at.elapsed() < self.ttl {
                metrics::counter!("working_orders_cache_hits_total").increment(1);
                return Ok(cached.orders.clone());
            }
        }
        // Stamped BEFORE the read: the list is as old as the moment it was
        // asked for, not the moment it arrived.
        let read_at = Instant::now();
        let orders: OpenOrders = Arc::new(fetch().await?);
        metrics::counter!("working_orders_cache_misses_total").increment(1);
        *entry = (generation_now() == generation).then(|| Cached {
            read_at,
            generation,
            orders: orders.clone(),
        });
        Ok(orders)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    fn raw(n: usize) -> Vec<Box<RawValue>> {
        vec![RawValue::from_string(format!("{{\"n\":{n}}}")).unwrap()]
    }

    /// Stands in for `TradingClient::mutation_generation`.
    static NEVER_MUTATED: AtomicU64 = AtomicU64::new(0);

    async fn read_at(
        cache: &OpenOrdersCache,
        generation: &AtomicU64,
        calls: &AtomicUsize,
    ) -> OpenOrders {
        cache
            .get_or_fetch(
                || generation.load(Ordering::SeqCst),
                || async {
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok::<_, ()>(raw(n))
                },
            )
            .await
            .unwrap()
    }

    async fn read(cache: &OpenOrdersCache, calls: &AtomicUsize) -> OpenOrders {
        read_at(cache, &NEVER_MUTATED, calls).await
    }

    #[tokio::test]
    async fn callers_within_the_ttl_share_one_broker_read() {
        let cache = OpenOrdersCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);
        read(&cache, &calls).await;
        read(&cache, &calls).await;
        read(&cache, &calls).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn concurrent_callers_wait_for_the_one_read() {
        let cache = Arc::new(OpenOrdersCache::new(Duration::from_secs(60)));
        let calls = Arc::new(AtomicUsize::new(0));
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let cache = cache.clone();
                let calls = calls.clone();
                tokio::spawn(async move {
                    cache
                        .get_or_fetch(
                            || 0,
                            || async {
                                calls.fetch_add(1, Ordering::SeqCst);
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                Ok::<_, ()>(raw(1))
                            },
                        )
                        .await
                        .unwrap()
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_placement_invalidates_so_the_next_read_is_fresh() {
        let cache = OpenOrdersCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);
        let generation = AtomicU64::new(0);
        read_at(&cache, &generation, &calls).await;
        generation.fetch_add(1, Ordering::SeqCst); // a placement or cancel
        let after = read_at(&cache, &generation, &calls).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(after[0].get(), "{\"n\":2}");
    }

    /// A read that started before a placement may not list it. Its waiters get
    /// it, but it must not be served to anyone after the placement.
    #[tokio::test]
    async fn a_read_overtaken_by_a_placement_is_never_stored() {
        let cache = OpenOrdersCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);
        let generation = AtomicU64::new(0);
        cache
            .get_or_fetch(
                || generation.load(Ordering::SeqCst),
                || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    generation.fetch_add(1, Ordering::SeqCst); // a placement lands mid-read
                    Ok::<_, ()>(raw(1))
                },
            )
            .await
            .unwrap();
        read_at(&cache, &generation, &calls).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the overtaken read was not reused"
        );
    }

    #[tokio::test]
    async fn an_expired_or_failed_read_is_not_served() {
        let cache = OpenOrdersCache::new(Duration::ZERO);
        let calls = AtomicUsize::new(0);
        read(&cache, &calls).await;
        read(&cache, &calls).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "ttl 0 disables caching");

        let cache = OpenOrdersCache::new(Duration::from_secs(60));
        let failed = cache
            .get_or_fetch(|| 0, || async { Err::<Vec<Box<RawValue>>, _>("down") })
            .await;
        assert_eq!(failed.unwrap_err(), "down");
        read(&cache, &calls).await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
