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

use std::sync::Arc;
use std::time::Duration;

use chrono::{Datelike, NaiveDate, NaiveTime, Utc, Weekday};
use chrono_tz::America::New_York;
use context_sources::alpaca::Alpaca;
use context_sources::finnhub::Finnhub;
use context_sources::fred::Fred;
use context_sources::massive::Massive;
use contracts::idea_ops::{scan_note, scan_outcome, scan_window, ScanAttempt};
use idea_scout::config::{Funnel, ScoutConfig};
use idea_scout::core_api::CoreApi;
use idea_scout::facts::RedisFacts;
use idea_scout::status::{self, DayState, ScoutBoard};
use idea_scout::{context, scan, swing};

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
    /// The universe facts hash (`REDIS_URL`), read only by the swing
    /// funnel: it connects per read, so the movers funnel never touches
    /// Redis.
    facts: RedisFacts,
    /// Today's scan attempts and whether one succeeded. Bounded so a vendor
    /// outage costs a few retries, not a scan every tick all evening. A
    /// restart repeats at most one scan; core-api dedupes open ideas.
    scan_day: Option<(NaiveDate, u32, bool)>,
    /// The last session this process posted. A run that resolves to the same
    /// session again (a premarket run after a holiday) posts nothing.
    scanned_session: Option<NaiveDate>,
    /// Why a date did not scan, kept for the rest of that date (today: only
    /// "already ran before this restart").
    day_note: Option<(NaiveDate, &'static str)>,
    /// What `GET /ideas/scout` reports.
    board: Arc<ScoutBoard>,
}

fn unix_ns(t: chrono::DateTime<Utc>) -> i64 {
    t.timestamp_nanos_opt().unwrap_or(i64::MAX)
}

/// An attempt that did not fail, before its counts are known.
fn attempt(at: chrono::DateTime<Utc>, outcome: &str, as_of: NaiveDate) -> ScanAttempt {
    ScanAttempt {
        at_ns: unix_ns(at),
        outcome: outcome.into(),
        as_of: Some(as_of.to_string()),
        session_date: None,
        universe: None,
        ranked: None,
        posted: None,
        inserted: None,
        macro_stored: None,
        failure: None,
    }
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

/// Whether a scan that finished at `finished_at` already covers `today_et`
/// (a New York date). The scout's own record of that is in memory and is
/// lost on restart; without this, any restart after the scan time (a deploy
/// during the day) scanned again and sent more ideas to the committee
/// (seen 2026-10-05: 3 extra ideas after a 09:43 ET deploy).
fn already_scanned(finished_at: Option<chrono::DateTime<Utc>>, today_et: NaiveDate) -> bool {
    finished_at.is_some_and(|t| t.with_timezone(&New_York).date_naive() == today_et)
}

/// Scan attempts per New York date before giving up until tomorrow.
const MAX_SCAN_ATTEMPTS: u32 = 3;

impl Scout {
    async fn tick(&mut self) -> anyhow::Result<()> {
        let now = Utc::now();
        self.board.tick_started(unix_ns(now));
        let mut note: Option<&'static str> = None;
        let mut deferred_at_ns = None;
        let et = now.with_timezone(&New_York);
        let today = et.date_naive();
        let (attempts, done) = match self.scan_day {
            Some((d, a, done)) if d == today => (a, done),
            _ => (0, false),
        };
        // A weekend never scans, so it never asks core-api either (a failed
        // check there would read as "waiting for core-api" on a day with no
        // scan at all).
        let scan_date = scan_as_of(today, et.time());
        let mut due = scan_date.is_some()
            && et.time() >= self.cfg.scan.run_at_et
            && !done
            && attempts < MAX_SCAN_ATTEMPTS;
        // First due tick of the day in this process: ask core-api whether
        // today's scan already happened (before a restart). If core-api
        // can't answer, wait for the next tick rather than scan: a scan
        // needs core-api to post its candidates anyway, and a deploy
        // restarts both at once (2026-10-05: scanning on "can't tell" ran a
        // third scan the moment core-api was still starting).
        if due && attempts == 0 {
            match self.core.latest_scan_finished_at().await {
                Ok(finished) if already_scanned(finished, today) => {
                    tracing::info!(
                        "today's scan already ran before this restart; not repeating it"
                    );
                    self.scan_day = Some((today, 0, true));
                    self.day_note = Some((today, scan_note::ALREADY_RAN_TODAY));
                    due = false;
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "could not check for today's scan; retrying next tick");
                    note = Some(scan_note::CORE_API_UNREACHABLE);
                    deferred_at_ns = Some(unix_ns(now));
                    due = false;
                }
            }
        }
        if let Some(as_of) = scan_date.filter(|_| due) {
            let result = self.scan(as_of, now).await;
            self.scan_day = Some((today, attempts + 1, result.is_ok()));
            match result {
                Ok(a) => self.board.attempt(a),
                Err(e) => {
                    self.board.attempt(status::failed_attempt(now, &e));
                    tracing::error!(error = %e, attempt = attempts + 1, "scan failed");
                    metrics::counter!("idea_scout_errors_total").increment(1);
                }
            }
        }
        let (attempts, done) = match self.scan_day {
            Some((d, a, done)) if d == today => (a, done),
            _ => (0, false),
        };
        let note = note
            .or(self.day_note.filter(|(d, _)| *d == today).map(|(_, n)| n))
            .or_else(|| {
                if matches!(today.weekday(), Weekday::Sat | Weekday::Sun) {
                    Some(scan_note::WEEKEND)
                } else if !done && attempts >= MAX_SCAN_ATTEMPTS {
                    Some(scan_note::GAVE_UP)
                } else {
                    None
                }
            });
        self.board.day(
            DayState {
                date: today,
                attempts,
                done,
            },
            note,
            deferred_at_ns,
        );
        self.contexts(today, now).await
    }

    /// One scan attempt. `Ok` is what it did (posted, nothing to scan, or a
    /// session already posted); `Err` is a failure, classified for the report
    /// by `status::failure_of`.
    async fn scan(
        &mut self,
        as_of: NaiveDate,
        now: chrono::DateTime<Utc>,
    ) -> anyhow::Result<ScanAttempt> {
        let held = self.core.held_symbols().await.unwrap_or_else(|e| {
            // core-api re-checks held names on insert; this is a pre-filter.
            tracing::warn!(error = %e, "held-symbol prefilter unavailable");
            Default::default()
        });
        // `IDEA_SCAN_FUNNEL`: movers exactly as before, or the swing funnel
        // (F-44 D). Both take Massive's grouped bars and Finnhub's calendar;
        // swing takes the asset list, the multi-symbol bars, the corporate
        // actions, the snapshots and the news from Alpaca, and the facts
        // from Redis.
        let result = match self.cfg.scan.funnel {
            Funnel::Movers => {
                scan::run(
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
            }
            Funnel::Swing => {
                swing::run(
                    as_of,
                    now,
                    &held,
                    &self.massive,
                    &self.alpaca,
                    &self.facts,
                    &self.alpaca,
                    &self.alpaca,
                    &self.alpaca,
                    &self.finnhub,
                    &self.alpaca,
                    &self.cfg.scan,
                )
                .await
            }
        };
        let req = match result {
            Ok(r) => r,
            Err(scan::ScanError::NoSession(d)) => {
                tracing::info!(date = %d, "no session to scan");
                return Ok(attempt(now, scan_outcome::NO_SESSION, as_of));
            }
            Err(e) => return Err(e.into()),
        };
        let session = req.scan_date;
        if self.scanned_session == Some(session) {
            tracing::info!(session = %session, "session already scanned; nothing new");
            let mut a = attempt(now, scan_outcome::SESSION_ALREADY_POSTED, as_of);
            a.session_date = Some(session.to_string());
            return Ok(a);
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
        let macro_stored = match self.core.put_macro(session, &payload, &status).await {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "macro snapshot not stored");
                false
            }
        };
        let mut a = attempt(now, scan_outcome::POSTED, as_of);
        a.session_date = Some(session.to_string());
        a.universe = Some(i64::from(req.universe));
        a.ranked = Some(i64::from(req.ranked));
        a.posted = Some(req.candidates.len() as i64);
        a.inserted = Some(resp.inserted.len() as i64);
        a.macro_stored = Some(macro_stored);
        Ok(a)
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

    let started_at_ns = common::time::now_unix_ns();
    let board = match ScoutConfig::from_env()? {
        Some(cfg) => {
            let poll = cfg.context.poll;
            // A tick can include a whole scan (vendor calls, paced), so the
            // bound allows two polls plus ten minutes before "not ticking".
            let stale_after: u64 =
                common::config::env_parse("IDEA_SCOUT_STALE_AFTER_SECS", 2 * poll.as_secs() + 600);
            let window = if cfg.scan.run_at_et >= us_close() {
                scan_window::SAME_SESSION
            } else {
                scan_window::PREVIOUS_SESSION
            };
            let board = ScoutBoard::running(
                started_at_ns,
                status::Schedule {
                    run_at_et: cfg.scan.run_at_et,
                    window,
                    top_n: u32::try_from(cfg.scan.top_n).unwrap_or(u32::MAX),
                    max_attempts: MAX_SCAN_ATTEMPTS,
                    // The funnel the scan runs (`IDEA_SCAN_FUNNEL`), the
                    // same version its candidates carry as
                    // `rank_facts.funnel`.
                    funnel: cfg.scan.funnel.version(),
                },
                poll.as_secs(),
                stale_after,
            );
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
                facts: RedisFacts {
                    url: cfg.scan.swing.redis_url.clone(),
                },
                scan_day: None,
                scanned_session: None,
                day_note: None,
                board: board.clone(),
                cfg,
            };
            tracing::info!(
                scan_at_et = %scout.cfg.scan.run_at_et,
                top_n = scout.cfg.scan.top_n,
                funnel = scout.cfg.scan.funnel.version(),
                ?poll,
                "idea-scout armed"
            );
            let guard_board = board.clone();
            tokio::spawn(async move {
                // Marks the report stopped if this loop ever ends (a panic).
                let _guard = status::ExitGuard::new(guard_board);
                loop {
                    if let Err(e) = scout.tick().await {
                        scout.board.tick_failed(common::time::now_unix_ns());
                        tracing::error!(error = %e, "idea-scout tick failed; retrying next tick");
                        metrics::counter!("idea_scout_errors_total").increment(1);
                    }
                    tokio::time::sleep(poll).await;
                }
            });
            board
        }
        None => {
            tracing::info!("idea-scout disabled (IDEA_SCOUT_ENABLED is not true)");
            ScoutBoard::disabled("IDEA_SCOUT_ENABLED", started_at_ns)
        }
    };
    common::run_service("idea-scout", status::router(board)).await
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_scan_finished_today_in_new_york_counts_and_yesterdays_does_not() {
        let today: NaiveDate = "2026-10-05".parse().unwrap();
        let t = |s: &str| Some(s.parse::<chrono::DateTime<Utc>>().unwrap());
        assert!(already_scanned(t("2026-10-05T12:30:44Z"), today));
        // 23:30 ET on the 4th is 03:30 UTC on the 5th: still the 4th in New York.
        assert!(!already_scanned(t("2026-10-05T03:30:00Z"), today));
        assert!(!already_scanned(t("2026-10-02T12:30:00Z"), today));
        assert!(!already_scanned(None, today));
    }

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
