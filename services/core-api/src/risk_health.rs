//! Whether the risk path's optional dependencies are working right now, for
//! `GET /capabilities` (gap #47) and an alertable gauge.
//!
//! Both dependencies fail open by design: a lost quote cache leaves risk on
//! Alpaca's REST quote, and lost gap statistics make the overnight-gap check
//! answer Unknown, which allows the order. Failing open is right for trading;
//! failing open *silently* is not, because bots trade unattended. So a probe
//! re-checks every [`PROBE_INTERVAL`] and this module reports what it saw.
//!
//! Three facts, each tried and observed rather than assumed:
//! - `quote_cache`: the Redis connection answers `PING`. The connection made
//!   at boot is never rebuilt, so a Redis restart is reported here until
//!   core-api is restarted.
//! - `gap_stats`: the marketdata database answers. Its pool opens connections
//!   on demand, so a database that comes back clears this on the next probe.
//!   `gap_stats_unconnected` instead: boot never connected, no pool exists,
//!   and only a restart builds one.
//! - `gap_stats_stale`: it answers, but no instrument has a usable row (fresh
//!   within the cache's age bound, with enough samples), so the check is
//!   Unknown for every equity. Only a host whose overlay enables the
//!   `gap-stats` CronJob (`deploy/k8s/base/jobs.yaml`, F-21; the devbox)
//!   refreshes the table, so everywhere else this is the likeliest degraded
//!   state, not an exotic one.
//!
//! - `quote_feed`: the pinned equity quote feed (`ALPACA_QUOTE_FEED`) was
//!   refused within [`QUOTE_FEED_REFUSAL_WINDOW`], so equity quotes came from
//!   the account's default feed instead (`TradingClient::latest_quote_detailed`).
//!   Observed on real reads, not probed: it clears once no read has been
//!   refused for the window. Built only while a feed is pinned, and never in
//!   [`RiskHealth::checked`]: with no probe, its absence from `degraded` means
//!   "no refusal seen", not "answering". Risk keeps the default feed's quote,
//!   so unlike the others it does not make risk checks fail open.
//!
//! A dependency this configuration never built (no submission arm, so no
//! marketdata pool) is `None` and never reported as degraded; `checked`
//! names the ones that are, so "nothing degraded" is never read as "every
//! dependency answers".

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const RISK_DEP_QUOTE_CACHE: &str = "quote_cache";
pub const RISK_DEP_GAP_STATS: &str = "gap_stats";
pub const RISK_DEP_GAP_STATS_STALE: &str = "gap_stats_stale";
pub const RISK_DEP_GAP_STATS_UNCONNECTED: &str = "gap_stats_unconnected";
pub const RISK_DEP_QUOTE_FEED: &str = "quote_feed";

/// How long one refused read of the pinned quote feed keeps `quote_feed`
/// degraded. Refusals recur on every equity quote read while it lasts.
pub const QUOTE_FEED_REFUSAL_WINDOW: Duration = Duration::from_secs(30 * 60);

/// How often the probe re-checks.
pub const PROBE_INTERVAL: Duration = Duration::from_secs(60);
/// One probe call's budget; a hung dependency is a down one.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// A probe's answer for one dependency, `None` when it is not built.
#[derive(Debug, Default)]
pub struct RiskHealth {
    quote_cache_ok: Option<AtomicBool>,
    gap_stats_ok: Option<AtomicBool>,
    /// Starts true: "not probed yet" is not reported as stale.
    gap_stats_usable: Option<AtomicBool>,
    /// Boot built the marketdata pool, so the probe can see it recover.
    gap_stats_pool: bool,
    /// Built only while an equity quote feed is pinned.
    quote_feed_ok: Option<AtomicBool>,
}

impl RiskHealth {
    /// From what boot connected: `Some(true)` connected, `Some(false)` tried
    /// and failed, `None` not built here.
    pub fn new(quote_cache: Option<bool>, gap_stats: Option<bool>) -> Self {
        Self {
            quote_cache_ok: quote_cache.map(AtomicBool::new),
            gap_stats_ok: gap_stats.map(AtomicBool::new),
            gap_stats_usable: gap_stats.map(|_| AtomicBool::new(true)),
            gap_stats_pool: gap_stats == Some(true),
            quote_feed_ok: None,
        }
    }

    /// Watch the pinned equity quote feed too, when one is pinned.
    pub fn with_quote_feed(mut self, pinned: bool) -> Self {
        self.quote_feed_ok = pinned.then(|| AtomicBool::new(true));
        self
    }

    pub fn set_quote_feed(&self, ok: bool) {
        if let Some(a) = &self.quote_feed_ok {
            a.store(ok, Ordering::Relaxed);
        }
    }

    /// The dependencies built here, so probed: the only ones whose absence
    /// from [`Self::degraded`] means "answering".
    pub fn checked(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.quote_cache_ok.is_some() {
            out.push(RISK_DEP_QUOTE_CACHE);
        }
        if self.gap_stats_ok.is_some() {
            out.push(RISK_DEP_GAP_STATS);
        }
        out
    }

    pub fn set_quote_cache(&self, ok: bool) {
        if let Some(a) = &self.quote_cache_ok {
            a.store(ok, Ordering::Relaxed);
        }
    }

    /// `usable_rows`: `Err` the database did not answer, `Ok(n)` it did and
    /// `n` instruments have usable statistics.
    pub fn set_gap_stats(&self, usable_rows: Result<i64, ()>) {
        if let (Some(ok), Some(usable)) = (&self.gap_stats_ok, &self.gap_stats_usable) {
            ok.store(usable_rows.is_ok(), Ordering::Relaxed);
            // Unknown while unreachable: the `gap_stats` code already says so.
            if let Ok(n) = usable_rows {
                usable.store(n > 0, Ordering::Relaxed);
            }
        }
    }

    /// The degraded codes, in a fixed order.
    pub fn degraded(&self) -> Vec<&'static str> {
        let down = |a: &Option<AtomicBool>| a.as_ref().is_some_and(|a| !a.load(Ordering::Relaxed));
        let mut out = Vec::new();
        if down(&self.quote_cache_ok) {
            out.push(RISK_DEP_QUOTE_CACHE);
        }
        if down(&self.gap_stats_ok) {
            out.push(if self.gap_stats_pool {
                RISK_DEP_GAP_STATS
            } else {
                RISK_DEP_GAP_STATS_UNCONNECTED
            });
        } else if down(&self.gap_stats_usable) {
            out.push(RISK_DEP_GAP_STATS_STALE);
        }
        if down(&self.quote_feed_ok) {
            out.push(RISK_DEP_QUOTE_FEED);
        }
        out
    }

    /// `risk_dependency_degraded{dep}` = 1 per degraded code, 0 otherwise,
    /// for every dependency built here: alertable without the UI open.
    pub fn publish_gauges(&self) {
        let degraded = self.degraded();
        let mut deps = Vec::new();
        if self.quote_cache_ok.is_some() {
            deps.push(RISK_DEP_QUOTE_CACHE);
        }
        if self.gap_stats_ok.is_some() {
            deps.extend([
                RISK_DEP_GAP_STATS,
                RISK_DEP_GAP_STATS_STALE,
                RISK_DEP_GAP_STATS_UNCONNECTED,
            ]);
        }
        if self.quote_feed_ok.is_some() {
            deps.push(RISK_DEP_QUOTE_FEED);
        }
        for dep in deps {
            let v = if degraded.contains(&dep) { 1.0 } else { 0.0 };
            metrics::gauge!("risk_dependency_degraded", "dep" => dep).set(v);
        }
    }
}

/// What the probe reads, and the usability rule the risk cache applies
/// (`risk::gap_stats::GapStatsCache`): the same sample floor and age bound.
pub struct ProbeDeps {
    pub quote_cache: Option<redis::aio::MultiplexedConnection>,
    pub marketdata: Option<sqlx::PgPool>,
    pub gap_min_samples: i32,
    pub gap_max_age: Duration,
    /// The broker client, whose reads record a refused pinned quote feed.
    pub trading: Option<Arc<crate::submit::alpaca::TradingClient>>,
}

/// Instruments whose statistics the risk path would use.
pub async fn usable_gap_rows(
    pool: &sqlx::PgPool,
    min_samples: i32,
    max_age: Duration,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM instrument_gap_stats \
         WHERE sample_count >= $1 AND computed_at > now() - make_interval(secs => $2)",
    )
    .bind(min_samples)
    .bind(max_age.as_secs_f64())
    .fetch_one(pool)
    .await
}

/// One pass: probe each built dependency, update `health`, log transitions,
/// publish the gauges.
pub async fn probe_once(health: &RiskHealth, deps: &ProbeDeps) {
    let before = health.degraded();
    if let Some(conn) = &deps.quote_cache {
        let mut conn = conn.clone();
        let ping = tokio::time::timeout(
            PROBE_TIMEOUT,
            redis::cmd("PING").query_async::<String>(&mut conn),
        )
        .await;
        health.set_quote_cache(matches!(ping, Ok(Ok(_))));
    }
    if let Some(pool) = &deps.marketdata {
        let rows = tokio::time::timeout(
            PROBE_TIMEOUT,
            usable_gap_rows(pool, deps.gap_min_samples, deps.gap_max_age),
        )
        .await;
        health.set_gap_stats(match rows {
            Ok(Ok(n)) => Ok(n),
            _ => Err(()),
        });
    }
    if let Some(client) = &deps.trading {
        let since = common::time::now_unix_ns()
            - i64::try_from(QUOTE_FEED_REFUSAL_WINDOW.as_nanos()).unwrap_or(i64::MAX);
        health.set_quote_feed(!client.quote_feed_refused_since(since));
    }
    let after = health.degraded();
    if after != before {
        if after.is_empty() {
            tracing::info!("risk dependencies healthy again");
        } else if after == [RISK_DEP_QUOTE_FEED] {
            // Not fail-open: equity quotes came from the account's default
            // feed instead.
            tracing::warn!(
                degraded = ?after,
                "pinned equity quote feed refused; quotes come from the account's default feed"
            );
        } else {
            tracing::warn!(degraded = ?after, "risk dependencies degraded; risk checks fail open");
        }
    }
    health.publish_gauges();
}

/// Probe forever, first pass immediately.
pub fn spawn_probe(health: Arc<RiskHealth>, deps: ProbeDeps) {
    tokio::spawn(async move {
        loop {
            probe_once(&health, &deps).await;
            tokio::time::sleep(PROBE_INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_built_and_failed_is_reported() {
        assert!(RiskHealth::new(Some(true), Some(true))
            .degraded()
            .is_empty());
        assert_eq!(
            RiskHealth::new(Some(false), Some(true)).degraded(),
            [RISK_DEP_QUOTE_CACHE]
        );
        // Boot never connected: no pool, so only a restart repairs it.
        assert_eq!(
            RiskHealth::new(Some(true), Some(false)).degraded(),
            [RISK_DEP_GAP_STATS_UNCONNECTED]
        );
        assert_eq!(
            RiskHealth::new(Some(false), Some(false)).degraded(),
            [RISK_DEP_QUOTE_CACHE, RISK_DEP_GAP_STATS_UNCONNECTED]
        );
        // Not built is not degraded.
        assert!(RiskHealth::new(None, None).degraded().is_empty());
        assert_eq!(
            RiskHealth::new(Some(false), None).degraded(),
            [RISK_DEP_QUOTE_CACHE]
        );
    }

    /// The boot connection is never rebuilt: a dependency that dies later is
    /// reported, and one that answers again clears.
    #[test]
    fn the_probe_reports_a_dependency_lost_after_boot() {
        let h = RiskHealth::new(Some(true), Some(true));
        h.set_quote_cache(false);
        assert_eq!(h.degraded(), [RISK_DEP_QUOTE_CACHE]);
        h.set_quote_cache(true);
        assert!(h.degraded().is_empty());
        h.set_gap_stats(Err(()));
        assert_eq!(h.degraded(), [RISK_DEP_GAP_STATS]);
    }

    /// A refused pin is reported only where a feed is pinned, and clears.
    #[test]
    fn a_refused_quote_feed_is_reported_while_pinned() {
        let unpinned = RiskHealth::new(Some(true), Some(true)).with_quote_feed(false);
        unpinned.set_quote_feed(false);
        assert!(unpinned.degraded().is_empty());

        let pinned = RiskHealth::new(Some(true), Some(true)).with_quote_feed(true);
        assert!(pinned.degraded().is_empty(), "nothing refused yet");
        // Observed on reads, never probed: not claimed as checked.
        assert!(!pinned.checked().contains(&RISK_DEP_QUOTE_FEED));
        pinned.set_quote_feed(false);
        assert_eq!(pinned.degraded(), [RISK_DEP_QUOTE_FEED]);
        pinned.set_quote_feed(true);
        assert!(pinned.degraded().is_empty());
    }

    #[test]
    fn a_reachable_database_with_no_usable_rows_is_stale() {
        let h = RiskHealth::new(Some(true), Some(true));
        assert!(h.degraded().is_empty(), "not probed yet is not stale");
        h.set_gap_stats(Ok(0));
        assert_eq!(h.degraded(), [RISK_DEP_GAP_STATS_STALE]);
        h.set_gap_stats(Ok(3));
        assert!(h.degraded().is_empty());
        // Unreachable says so; stale is not claimed on no evidence.
        h.set_gap_stats(Ok(0));
        h.set_gap_stats(Err(()));
        assert_eq!(h.degraded(), [RISK_DEP_GAP_STATS]);
    }

    #[test]
    fn checked_names_only_what_was_built() {
        assert_eq!(
            RiskHealth::new(Some(true), Some(false)).checked(),
            [RISK_DEP_QUOTE_CACHE, RISK_DEP_GAP_STATS]
        );
        // The disarmed host: no marketdata pool is ever built.
        assert_eq!(
            RiskHealth::new(Some(true), None).checked(),
            [RISK_DEP_QUOTE_CACHE]
        );
        assert!(RiskHealth::new(None, None).checked().is_empty());
    }

    #[test]
    fn setting_an_unbuilt_dependency_is_a_no_op() {
        let h = RiskHealth::new(None, None);
        h.set_quote_cache(false);
        h.set_gap_stats(Ok(0));
        assert!(h.degraded().is_empty());
    }
}
