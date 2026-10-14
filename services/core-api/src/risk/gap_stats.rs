//! Per-instrument overnight gap statistics with a short-TTL in-memory cache.
//!
//! Deliberately I/O-agnostic in the same way as [`super::shortability`]:
//! [`GapStatsCache::get_or_fetch`] takes the fetch as a closure, so production
//! wires it to the marketdata pool while tests inject values and assert cache
//! hits without ever touching a database.

use std::collections::HashMap;
use std::future::Future;
use std::time::{Duration, Instant};

use rust_decimal::Decimal;
use tokio::sync::Mutex;

/// Why a statistic could not be used. Never collapsed into "no risk".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownReason {
    /// No row at all — a new instrument, or the stats job has never run.
    NoRow,
    /// Too few observed gaps to characterise a 1st percentile.
    TooFewSamples,
    /// The window is old enough that the distribution may no longer hold.
    Stale,
}

impl UnknownReason {
    /// The stable wire name, for read routes.
    pub fn wire(self) -> &'static str {
        match self {
            UnknownReason::NoRow => "no_row",
            UnknownReason::TooFewSamples => "too_few_samples",
            UnknownReason::Stale => "stale",
        }
    }
}

/// Three-valued by design.
///
/// `Unknown` must never behave as `Known { p1_pct: 0 }`. "We could not judge
/// this" and "this cannot gap" are different facts, and collapsing them is the
/// shape that has already bitten this repo twice: SP3 finding B5, where
/// core-api's empty `unprotected` list returned WITH errors was printed as a
/// green "Clean sweep"; and `F-7`, where a broker query that hid a bracket's
/// `held` stop leg made the sweep call a guarded position naked.
#[derive(Debug, Clone, PartialEq)]
pub enum GapStat {
    Known {
        /// Downside tail, signed (negative): what a gap costs a long.
        p1_pct: Decimal,
        /// Upside tail, signed (positive): what a gap costs a short. `None`
        /// for a row written before the column existed.
        p99_pct: Option<Decimal>,
        sample_count: i32,
    },
    /// Crypto: trades continuously, so there is no overnight gap to measure.
    /// Distinct from `Unknown` — this is a correct, final answer.
    NotApplicable,
    Unknown(UnknownReason),
}

/// One row as read from `instrument_gap_stats`.
#[derive(Debug, Clone)]
pub struct GapRow {
    pub p1_gap_pct: Decimal,
    pub p99_gap_pct: Option<Decimal>,
    pub sample_count: i32,
    /// How long ago the row was computed. Passed in rather than derived from a
    /// clock here so the staleness rule stays testable.
    pub age: Duration,
}

pub struct GapStatsCache {
    ttl: Duration,
    min_samples: i32,
    max_age: Duration,
    entries: Mutex<HashMap<String, (Instant, GapStat)>>,
}

impl GapStatsCache {
    pub fn new(ttl: Duration, min_samples: i32, max_age: Duration) -> Self {
        Self {
            ttl,
            min_samples,
            max_age,
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn min_samples(&self) -> i32 {
        self.min_samples
    }

    pub fn max_age(&self) -> Duration {
        self.max_age
    }

    /// The statistic a row yields, by the same rules and in the same order
    /// as [`Self::get_or_fetch`] (a proptest pins the two together), without
    /// the cache: for display, never for the order gate.
    pub fn classify(&self, row: Option<&GapRow>) -> GapStat {
        match row {
            None => GapStat::Unknown(UnknownReason::NoRow),
            Some(row) if row.sample_count < self.min_samples => {
                GapStat::Unknown(UnknownReason::TooFewSamples)
            }
            Some(row) if row.age > self.max_age => GapStat::Unknown(UnknownReason::Stale),
            Some(row) => GapStat::Known {
                p1_pct: row.p1_gap_pct,
                p99_pct: row.p99_gap_pct,
                sample_count: row.sample_count,
            },
        }
    }

    /// Resolve one instrument's gap statistic.
    ///
    /// `is_crypto` short-circuits before any I/O: a continuously traded
    /// instrument has no overnight gap, and querying for one would either find
    /// nothing (reported as `Unknown`, which is wrong) or find a fabricated row.
    pub async fn get_or_fetch<F, Fut>(
        &self,
        instrument_id: &str,
        is_crypto: bool,
        fetch: F,
    ) -> GapStat
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<GapRow>>,
    {
        if is_crypto {
            return GapStat::NotApplicable;
        }
        {
            let entries = self.entries.lock().await;
            if let Some((at, stat)) = entries.get(instrument_id) {
                if at.elapsed() < self.ttl {
                    return stat.clone();
                }
            }
        }
        let stat = match fetch().await {
            None => GapStat::Unknown(UnknownReason::NoRow),
            Some(row) if row.sample_count < self.min_samples => {
                GapStat::Unknown(UnknownReason::TooFewSamples)
            }
            Some(row) if row.age > self.max_age => GapStat::Unknown(UnknownReason::Stale),
            Some(row) => GapStat::Known {
                p1_pct: row.p1_gap_pct,
                p99_pct: row.p99_gap_pct,
                sample_count: row.sample_count,
            },
        };
        // Only a definitive answer is cached, mirroring `ShortabilityCache`: a
        // transient database failure is retried on the next order rather than
        // pinned for the whole TTL.
        if matches!(stat, GapStat::Known { .. }) {
            self.entries
                .lock()
                .await
                .insert(instrument_id.to_string(), (Instant::now(), stat.clone()));
        }
        stat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display_row(samples: i32, age_days: u64) -> GapRow {
        GapRow {
            p1_gap_pct: Decimal::new(-1444, 2),
            p99_gap_pct: Some(Decimal::new(1120, 2)),
            sample_count: samples,
            age: Duration::from_secs(age_days * 86_400),
        }
    }

    #[test]
    fn classify_boundaries_match_the_gate() {
        let c = cache();
        assert_eq!(c.classify(None), GapStat::Unknown(UnknownReason::NoRow));
        assert!(matches!(
            c.classify(Some(&display_row(100, 30))),
            GapStat::Known { .. }
        ));
        assert_eq!(
            c.classify(Some(&display_row(99, 1))),
            GapStat::Unknown(UnknownReason::TooFewSamples)
        );
        // Too few outranks stale, as in get_or_fetch.
        assert_eq!(
            c.classify(Some(&display_row(99, 40))),
            GapStat::Unknown(UnknownReason::TooFewSamples)
        );
        let mut stale = display_row(100, 30);
        stale.age += Duration::from_secs(1);
        assert_eq!(
            c.classify(Some(&stale)),
            GapStat::Unknown(UnknownReason::Stale)
        );
        assert_eq!(UnknownReason::TooFewSamples.wire(), "too_few_samples");
    }

    proptest::proptest! {
        /// The display classifier never disagrees with the order gate.
        #[test]
        fn classify_agrees_with_get_or_fetch(
            present in proptest::bool::ANY,
            samples in 0i32..300,
            age_secs in 0u64..(60 * 86_400),
        ) {
            let r = present.then(|| GapRow {
                p1_gap_pct: Decimal::new(-500, 2),
                p99_gap_pct: None,
                sample_count: samples,
                age: Duration::from_secs(age_secs),
            });
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let fresh = cache();
            let r2 = r.clone();
            let gated = rt.block_on(fresh.get_or_fetch("X.US", false, || async move { r2 }));
            proptest::prop_assert_eq!(cache().classify(r.as_ref()), gated);
        }
    }

    fn cache() -> GapStatsCache {
        GapStatsCache::new(
            Duration::from_secs(60),
            100,
            Duration::from_secs(60 * 60 * 24 * 30),
        )
    }

    fn row(samples: i32, age_secs: u64) -> GapRow {
        GapRow {
            p1_gap_pct: Decimal::from_str_exact("-14.44").unwrap(),
            p99_gap_pct: Some(Decimal::from_str_exact("11.2").unwrap()),
            sample_count: samples,
            age: Duration::from_secs(age_secs),
        }
    }

    #[tokio::test]
    async fn crypto_is_not_applicable_and_never_queries() {
        let mut called = false;
        let stat = cache()
            .get_or_fetch("BTC-USD.X", true, || {
                called = true;
                async { None }
            })
            .await;
        assert_eq!(stat, GapStat::NotApplicable);
        assert!(!called, "crypto must not hit the database at all");
    }

    #[tokio::test]
    async fn a_missing_row_is_unknown_not_zero() {
        let stat = cache()
            .get_or_fetch("NEW.US", false, || async { None })
            .await;
        assert_eq!(stat, GapStat::Unknown(UnknownReason::NoRow));
    }

    #[tokio::test]
    async fn too_few_samples_is_unknown() {
        let stat = cache()
            .get_or_fetch("THIN.US", false, || async { Some(row(3, 0)) })
            .await;
        assert_eq!(stat, GapStat::Unknown(UnknownReason::TooFewSamples));
    }

    #[tokio::test]
    async fn a_stale_window_is_unknown_rather_than_quietly_trusted() {
        // The stats job stopping is the failure mode that would silently disable
        // the entire cap, so staleness has to be visible rather than assumed.
        let stat = cache()
            .get_or_fetch("OLD.US", false, || async {
                Some(row(500, 60 * 60 * 24 * 400))
            })
            .await;
        assert_eq!(stat, GapStat::Unknown(UnknownReason::Stale));
    }

    #[tokio::test]
    async fn a_good_row_is_known() {
        let stat = cache()
            .get_or_fetch("SOXL.US", false, || async { Some(row(500, 0)) })
            .await;
        match stat {
            GapStat::Known {
                p1_pct,
                p99_pct,
                sample_count,
            } => {
                assert_eq!(p1_pct, Decimal::from_str_exact("-14.44").unwrap());
                assert_eq!(p99_pct, Some(Decimal::from_str_exact("11.2").unwrap()));
                assert_eq!(sample_count, 500);
            }
            other => panic!("expected Known, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_second_call_within_the_ttl_does_not_refetch() {
        let c = cache();
        let mut calls = 0;
        for _ in 0..2 {
            c.get_or_fetch("SOXL.US", false, || {
                calls += 1;
                async { Some(row(500, 0)) }
            })
            .await;
        }
        assert_eq!(calls, 1, "the TTL cache must absorb the second call");
    }

    #[tokio::test]
    async fn an_unknown_result_is_not_cached() {
        let c = cache();
        let mut calls = 0;
        for _ in 0..2 {
            c.get_or_fetch("NEW.US", false, || {
                calls += 1;
                async { None }
            })
            .await;
        }
        assert_eq!(calls, 2, "a non-answer must be retried, not pinned");
    }
}
