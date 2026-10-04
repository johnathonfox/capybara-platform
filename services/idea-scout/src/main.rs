//! idea-scout: the daily scan and the context loop (PLAN B4).
//!
//! The scan runs once per weekday at `IDEA_SCAN_AT_ET`. At or after the 16:00
//! close it scans that day's session; before it (premarket) it scans the
//! latest session before today. Saturday and Sunday never scan: their latest
//! session is Friday's, which Friday evening or Monday premarket covers.
//!
//! `loop { tick; sleep }`, like the scanner and strategy-controller. A tick
//! failure is logged, metered and retried next tick, never fatal. Off unless
//! `IDEA_SCOUT_ENABLED=true` (base overlay leaves it off).

use std::time::Duration;

use chrono::{Datelike, NaiveDate, NaiveTime, Utc, Weekday};
use chrono_tz::America::New_York;
use context_sources::alpaca::Alpaca;
use context_sources::finnhub::Finnhub;
use context_sources::fred::Fred;
use context_sources::massive::Massive;
use idea_scout::config::ScoutConfig;
use idea_scout::core_api::CoreApi;
use idea_scout::{context, scan};

fn describe_metrics() {
    metrics::describe_counter!(
        "idea_scout_scans_total",
        "post-close scans that posted candidates"
    );
    metrics::describe_counter!(
        "idea_scout_candidates_total",
        "candidates core-api inserted"
    );
    metrics::describe_counter!("idea_scout_contexts_total", "contexts stored");
    metrics::describe_counter!(
        "idea_scout_context_failures_total",
        "ideas failed by the scout"
    );
    metrics::describe_counter!(
        "idea_scout_errors_total",
        "ticks that errored (retried next tick)"
    );
}

struct Scout {
    cfg: ScoutConfig,
    core: CoreApi,
    alpaca: Alpaca,
    massive: Massive,
    finnhub: Finnhub,
    fred: Fred,
    /// Today's scan attempts and whether one succeeded. Bounded so a vendor
    /// outage costs a few retries, not a scan every tick all evening. A
    /// restart repeats at most one scan; core-api dedupes open ideas.
    scan_day: Option<(NaiveDate, u32, bool)>,
    /// The last session this process posted. A run that resolves to the same
    /// session again (a premarket run after a holiday) posts nothing.
    scanned_session: Option<NaiveDate>,
}

/// The regular-session close. A market fact, not configuration: a scan at or
/// after it may scan today's session.
fn us_close() -> NaiveTime {
    NaiveTime::from_hms_opt(16, 0, 0).expect("valid time")
}

/// The latest date a scan run on `today` at `time` (New York) may scan, or
/// `None` on a weekend.
fn scan_as_of(today: NaiveDate, time: NaiveTime) -> Option<NaiveDate> {
    if matches!(today.weekday(), Weekday::Sat | Weekday::Sun) {
        return None;
    }
    if time >= us_close() {
        Some(today)
    } else {
        today.pred_opt()
    }
}

/// Scan attempts per New York date before giving up until tomorrow.
const MAX_SCAN_ATTEMPTS: u32 = 3;

impl Scout {
    async fn tick(&mut self) -> anyhow::Result<()> {
        let now = Utc::now();
        let et = now.with_timezone(&New_York);
        let today = et.date_naive();
        let (attempts, done) = match self.scan_day {
            Some((d, a, done)) if d == today => (a, done),
            _ => (0, false),
        };
        let due = et.time() >= self.cfg.scan.run_at_et && !done && attempts < MAX_SCAN_ATTEMPTS;
        if let Some(as_of) = scan_as_of(today, et.time()).filter(|_| due) {
            let result = self.scan(as_of, now).await;
            self.scan_day = Some((today, attempts + 1, result.is_ok()));
            if let Err(e) = result {
                tracing::error!(error = %e, attempt = attempts + 1, "scan failed");
                metrics::counter!("idea_scout_errors_total").increment(1);
            }
        }
        self.contexts(today, now).await
    }

    async fn scan(&mut self, as_of: NaiveDate, now: chrono::DateTime<Utc>) -> anyhow::Result<()> {
        let held = self.core.held_symbols().await.unwrap_or_else(|e| {
            // core-api re-checks held names on insert; this is a pre-filter.
            tracing::warn!(error = %e, "held-symbol prefilter unavailable");
            Default::default()
        });
        let req = match scan::run(
            as_of,
            now,
            &held,
            &self.massive,
            &self.alpaca,
            &self.alpaca,
            &self.alpaca,
            &self.finnhub,
            &self.alpaca,
            &self.cfg.scan,
        )
        .await
        {
            Ok(r) => r,
            Err(scan::ScanError::NoSession(d)) => {
                tracing::info!(date = %d, "no session to scan");
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        let session = req.scan_date;
        if self.scanned_session == Some(session) {
            tracing::info!(session = %session, "session already scanned; nothing new");
            return Ok(());
        }
        let resp = self.core.post_candidates(&req).await?;
        metrics::counter!("idea_scout_scans_total").increment(1);
        metrics::counter!("idea_scout_candidates_total").increment(resp.inserted.len() as u64);
        self.scanned_session = Some(session);
        tracing::info!(
            session = %session,
            universe = req.universe,
            ranked = req.ranked,
            posted = req.candidates.len(),
            inserted = resp.inserted.len(),
            core_dropped = ?resp.dropped,
            "scan posted"
        );
        // Macro is shared context, not part of the scan's success: a FRED or
        // store failure must not make the scan retry and repost candidates.
        // Keyed by the SESSION, because a claim joins it on its context's
        // `as_of_session`; keyed by the run date, a premarket scan's macro
        // would never be found.
        let (payload, status) = context::gather_macro(&self.fred, &self.cfg.context).await;
        if let Err(e) = self.core.put_macro(session, &payload, &status).await {
            tracing::warn!(error = %e, "macro snapshot not stored");
        }
        Ok(())
    }

    async fn contexts(&self, today: NaiveDate, now: chrono::DateTime<Utc>) -> anyhow::Result<()> {
        for idea in self
            .core
            .claim_context(self.cfg.context.claim_limit)
            .await?
        {
            let g = context::gather(
                &idea.symbol,
                today,
                now,
                &self.alpaca,
                &self.alpaca,
                &self.alpaca,
                &self.finnhub,
                &self.alpaca,
                &self.finnhub,
                &self.cfg.scan,
                &self.cfg.context,
            )
            .await;
            match context::build(&g, &self.cfg.scan) {
                Ok(ctx) => {
                    self.core.put_context(&idea.id, &ctx).await?;
                    metrics::counter!("idea_scout_contexts_total").increment(1);
                    tracing::info!(id = %idea.id, symbol = %idea.symbol, origin = %idea.origin, "context stored");
                }
                Err(f) => {
                    self.core.fail(&idea.id, &f.reason, f.retryable).await?;
                    metrics::counter!("idea_scout_context_failures_total").increment(1);
                    tracing::warn!(id = %idea.id, symbol = %idea.symbol, reason = %f.reason, retryable = f.retryable, "idea failed");
                }
            }
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    describe_metrics();

    match ScoutConfig::from_env()? {
        Some(cfg) => {
            let mut scout = Scout {
                core: CoreApi::new(
                    &cfg.core_api_url,
                    &cfg.service_token,
                    Duration::from_secs(30),
                )?,
                alpaca: Alpaca::new(&cfg.alpaca)?,
                massive: Massive::new(&cfg.massive)?,
                finnhub: Finnhub::new(&cfg.finnhub),
                fred: Fred::new(&cfg.fred)?,
                scan_day: None,
                scanned_session: None,
                cfg,
            };
            let poll = scout.cfg.context.poll;
            tracing::info!(
                scan_at_et = %scout.cfg.scan.run_at_et,
                top_n = scout.cfg.scan.top_n,
                ?poll,
                "idea-scout armed"
            );
            tokio::spawn(async move {
                loop {
                    if let Err(e) = scout.tick().await {
                        tracing::error!(error = %e, "idea-scout tick failed; retrying next tick");
                        metrics::counter!("idea_scout_errors_total").increment(1);
                    }
                    tokio::time::sleep(poll).await;
                }
            });
        }
        None => tracing::info!("idea-scout disabled (IDEA_SCOUT_ENABLED is not true)"),
    }
    common::run("idea-scout").await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }
    fn t(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }

    #[test]
    fn premarket_scans_the_day_before_and_after_close_scans_today() {
        // Mon 2026-10-05 premarket: Sunday, which the scan walks back to Friday.
        assert_eq!(scan_as_of(d(2026, 10, 5), t(8, 30)), Some(d(2026, 10, 4)));
        // Tue premarket: Monday.
        assert_eq!(scan_as_of(d(2026, 10, 6), t(8, 30)), Some(d(2026, 10, 5)));
        // After the close: today.
        assert_eq!(scan_as_of(d(2026, 10, 5), t(17, 0)), Some(d(2026, 10, 5)));
        assert_eq!(scan_as_of(d(2026, 10, 5), t(16, 0)), Some(d(2026, 10, 5)));
    }

    #[test]
    fn weekends_never_scan() {
        assert_eq!(scan_as_of(d(2026, 10, 3), t(8, 30)), None);
        assert_eq!(scan_as_of(d(2026, 10, 4), t(17, 0)), None);
    }
}
