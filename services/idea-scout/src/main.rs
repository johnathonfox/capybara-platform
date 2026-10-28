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
//!
//! An admin can pause the scan from the web UI (`admin_settings::
//! IDEA_DAILY_SCAN`, DECISIONS 26); every tick reads that switch from
//! core-api. Paused when a scan is due, today is done without a scan or an
//! attempt used, so lifting the pause later that day waits for the next slot;
//! a switch that cannot be read defers a due scan. The env flag still decides
//! whether the scout runs at all. Context gathering runs on every tick either
//! way: the operator's Analyze requests do not wait on the scan.

use std::sync::Arc;
use std::time::Duration;

use chrono::{Datelike, NaiveDate, NaiveTime, Utc, Weekday};
use chrono_tz::America::New_York;
use context_sources::alpaca::Alpaca;
use context_sources::finnhub::Finnhub;
use context_sources::fred::Fred;
use context_sources::massive::Massive;
use contracts::admin_settings::idea_daily_scan;
use contracts::idea_ops::{scan_note, scan_outcome, scan_window, ScanAttempt};
use idea_scout::config::{Funnel, ScoutConfig};
use idea_scout::core_api::{CoreApi, CoreApiError, ScanSwitch};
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
    /// Today's scan attempts and whether today is done (a scan succeeded,
    /// one ran before a restart, or the daily scan was paused when due).
    /// Bounded so a vendor outage costs a few retries, not a scan every tick
    /// all evening. A restart repeats at most one scan; core-api dedupes open
    /// ideas.
    scan_day: Option<(NaiveDate, u32, bool)>,
    /// The last session this process posted. A run that resolves to the same
    /// session again (a premarket run after a holiday) posts nothing.
    scanned_session: Option<NaiveDate>,
    /// Why a date did not scan, kept for the rest of that date ("already ran
    /// before this restart", or "paused").
    day_note: Option<(NaiveDate, &'static str)>,
    /// The daily-scan switch as last read from core-api (`Some(true)`:
    /// paused); `None` until the first read succeeds. A failed read keeps it.
    scan_paused: Option<bool>,
    /// Whether the last read of the switch failed: the failure is logged
    /// once, not every tick.
    switch_unreadable: bool,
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

/// Whether a scan is due at `time` (New York) on a date whose latest
/// scannable session is `scan_date` (`None`: a weekend), with `attempts` made
/// and the date `done` or not.
fn scan_due(
    scan_date: Option<NaiveDate>,
    time: NaiveTime,
    run_at: NaiveTime,
    attempts: u32,
    done: bool,
) -> bool {
    scan_date.is_some() && time >= run_at && !done && attempts < MAX_SCAN_ATTEMPTS
}

/// Whether today's scan already ran, as core-api answered on a due tick with
/// no attempt made yet in this process (its first, or the first since a
/// restart). Later due ticks do not ask: this process's own attempts failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ran {
    NotAsked,
    Yes,
    No,
    /// core-api could not say.
    Unknown,
}

/// What a due tick does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gate {
    /// Scan.
    Open,
    /// Today's scan ran before this process started: today is done.
    AlreadyRan,
    /// Wait for the next tick: core-api could not say whether today's scan
    /// already ran, or whether the daily scan is paused.
    Defer,
    /// The daily scan is paused, or was at today's slot: today is done
    /// without a scan, and no attempt is used.
    Pause,
}

/// Whether the daily scan, now on, was paused at today's slot: an admin
/// changed it today (New York) at or after `run_at`, so it was paused until
/// then. Kept in core-api, not in this process, so a restart after the
/// resume (any deploy) does not scan a day the pause covered. It errs
/// towards not scanning: a pause that began after the slot, while no scout
/// was running, counts as covering the slot too.
fn paused_through_slot(switch: ScanSwitch, today_et: NaiveDate, run_at: NaiveTime) -> bool {
    !switch.paused
        && switch.set_at.is_some_and(|t| {
            let et = t.with_timezone(&New_York);
            et.date_naive() == today_et && et.time() >= run_at
        })
}

/// A due tick's decision, from core-api's answers alone (`switch` is `None`
/// when the setting could not be read), so a restart does not change it. A
/// scan that already ran wins, so a pause set after it does not read as a
/// paused day; then an unanswered question waits; then a pause, current or
/// through the slot, stops the scan. Asked on every due tick, not only the
/// first: a pause between failed attempts stops the retries.
fn gate(ran: Ran, switch: Option<ScanSwitch>, today_et: NaiveDate, run_at: NaiveTime) -> Gate {
    match (ran, switch) {
        (Ran::Yes, _) => Gate::AlreadyRan,
        (Ran::Unknown, _) | (_, None) => Gate::Defer,
        (_, Some(s)) if s.paused || paused_through_slot(s, today_et, run_at) => Gate::Pause,
        _ => Gate::Open,
    }
}

/// Today's note on the report: this tick's own (a deferral), else the one
/// kept for the date (already ran, paused), else what the day is: a weekend,
/// out of attempts, or paused before today's scan (`paused` is the last
/// known switch, kept across a failed read). A day whose scan already ran
/// keeps its own line; the schedule shows the pause.
fn today_note(
    tick: Option<&'static str>,
    kept: Option<&'static str>,
    day: DayState,
    paused: bool,
) -> Option<&'static str> {
    tick.or(kept).or_else(|| {
        if matches!(day.date.weekday(), Weekday::Sat | Weekday::Sun) {
            Some(scan_note::WEEKEND)
        } else if !day.done && day.attempts >= MAX_SCAN_ATTEMPTS {
            Some(scan_note::GAVE_UP)
        } else if paused && !day.done {
            Some(scan_note::PAUSED)
        } else {
            None
        }
    })
}

/// Whether a failed scan was core-api refusing its candidates because an
/// admin paused the daily scan after it started: a paused day, not a failed
/// attempt.
fn paused_refusal(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<CoreApiError>(),
        Some(CoreApiError::ScanPaused)
    )
}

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
        // The admin switch, read on every tick (before the slot and at
        // weekends too, so the report shows a pause before it matters). A
        // failed read only defers a due scan; never `?` here, or a core-api
        // blip would also skip the context loop below.
        let switch = self.read_switch(now).await;
        // A weekend never scans, so it never asks core-api whether it
        // already did (a failed check there would read as "waiting for
        // core-api" on a day with no scan at all).
        let scan_date = scan_as_of(today, et.time());
        let mut due = scan_due(
            scan_date,
            et.time(),
            self.cfg.scan.run_at_et,
            attempts,
            done,
        );
        if due {
            // A due tick with no attempt made in this process (its first of
            // the day, or the first since a restart): ask core-api whether
            // today's scan already happened. If core-api can't answer, wait
            // for the next tick rather than scan: a scan needs core-api to
            // post its candidates anyway, and a deploy restarts both at once
            // (2026-10-05: scanning on "can't tell" ran a third scan the
            // moment core-api was still starting).
            let ran = if attempts == 0 {
                match self.core.latest_scan_finished_at().await {
                    Ok(finished) if already_scanned(finished, today) => Ran::Yes,
                    Ok(_) => Ran::No,
                    Err(e) => {
                        tracing::warn!(error = %e, "could not check for today's scan; retrying next tick");
                        Ran::Unknown
                    }
                }
            } else {
                Ran::NotAsked
            };
            match gate(ran, switch, today, self.cfg.scan.run_at_et) {
                Gate::Open => {}
                Gate::AlreadyRan => {
                    tracing::info!(
                        "today's scan already ran before this restart; not repeating it"
                    );
                    self.scan_day = Some((today, 0, true));
                    self.day_note = Some((today, scan_note::ALREADY_RAN_TODAY));
                    due = false;
                }
                Gate::Defer => {
                    note = Some(scan_note::CORE_API_UNREACHABLE);
                    deferred_at_ns = Some(unix_ns(now));
                    due = false;
                }
                Gate::Pause => {
                    tracing::info!(
                        resumed = switch.is_some_and(|s| !s.paused),
                        "the daily scan is paused, or was at today's slot; not scanning today"
                    );
                    self.pause_today(today, attempts);
                    due = false;
                }
            }
        }
        if let Some(as_of) = scan_date.filter(|_| due) {
            match self.scan(as_of, now).await {
                Ok(a) => {
                    self.scan_day = Some((today, attempts + 1, true));
                    self.board.attempt(a);
                }
                // Paused after this scan started: core-api refused its
                // candidates and recorded no scan. Today is paused, as if the
                // pause had come first; the attempt is not counted.
                Err(e) if paused_refusal(&e) => {
                    tracing::info!(
                        "the daily scan was paused during this scan; core-api refused its candidates"
                    );
                    self.pause_today(today, attempts);
                }
                Err(e) => {
                    self.scan_day = Some((today, attempts + 1, false));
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
        let day = DayState {
            date: today,
            attempts,
            done,
        };
        let kept = self.day_note.filter(|(d, _)| *d == today).map(|(_, n)| n);
        let note = today_note(note, kept, day, self.scan_paused == Some(true));
        self.board.day(day, note, deferred_at_ns);
        self.contexts(today, now).await
    }

    /// The daily-scan switch for this tick, or `None` when core-api could not
    /// say (the last known value stays, here and on the report). Logs only
    /// when the value, or whether it can be read, changes: the tick runs every
    /// poll.
    async fn read_switch(&mut self, now: chrono::DateTime<Utc>) -> Option<ScanSwitch> {
        match self.core.scan_switch().await {
            Ok(switch) => {
                let paused = switch.paused;
                let value = if paused {
                    idea_daily_scan::PAUSED
                } else {
                    idea_daily_scan::ON
                };
                if self.scan_paused != Some(paused) {
                    tracing::info!(value, "daily scan setting");
                } else if self.switch_unreadable {
                    tracing::info!(value, "daily scan setting readable again");
                }
                self.scan_paused = Some(paused);
                self.switch_unreadable = false;
                self.board.scan_switch(paused, unix_ns(now));
                Some(switch)
            }
            Err(e) => {
                if !self.switch_unreadable {
                    tracing::warn!(
                        error = %e,
                        "could not read the daily scan setting; keeping the last known value"
                    );
                }
                self.switch_unreadable = true;
                None
            }
        }
    }

    /// Marks `today` done without a scan because the daily scan is paused:
    /// the `attempts` already made stay, none is added, and lifting the pause
    /// later today waits for the next slot.
    fn pause_today(&mut self, today: NaiveDate, attempts: u32) {
        self.scan_day = Some((today, attempts, true));
        self.day_note = Some((today, scan_note::PAUSED));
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
                &self.massive,
                &self.finnhub,
                &self.cfg.scan,
                &self.cfg.context,
            )
            .await;
            match context::build(&g, &self.cfg.scan, &self.cfg.context) {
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
                scan_paused: None,
                switch_unreadable: false,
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

    fn day(date: NaiveDate, attempts: u32, done: bool) -> DayState {
        DayState {
            date,
            attempts,
            done,
        }
    }

    /// 08:30 ET, the default slot.
    const SLOT: (u32, u32) = (8, 30);

    fn on() -> Option<ScanSwitch> {
        Some(ScanSwitch {
            paused: false,
            set_at: None,
        })
    }
    fn paused() -> Option<ScanSwitch> {
        Some(ScanSwitch {
            paused: true,
            set_at: Some(et(2026, 10, 9, 7, 0)),
        })
    }
    /// On since an admin resumed it at `h:m` ET on Fri 2026-10-09.
    fn resumed_at(h: u32, m: u32) -> Option<ScanSwitch> {
        Some(ScanSwitch {
            paused: false,
            set_at: Some(et(2026, 10, 9, h, m)),
        })
    }
    fn et(y: i32, mo: u32, day: u32, h: u32, m: u32) -> chrono::DateTime<Utc> {
        use chrono::TimeZone;
        New_York
            .with_ymd_and_hms(y, mo, day, h, m, 0)
            .unwrap()
            .with_timezone(&Utc)
    }
    fn gate_fri(ran: Ran, switch: Option<ScanSwitch>) -> Gate {
        gate(ran, switch, d(2026, 10, 9), t(SLOT.0, SLOT.1))
    }

    #[test]
    fn the_switch_gates_a_due_scan() {
        for ran in [Ran::No, Ran::NotAsked] {
            // Paused when due: no scan, today done.
            assert_eq!(gate_fri(ran, paused()), Gate::Pause);
            // Unreadable when due: defer to the next tick.
            assert_eq!(gate_fri(ran, None), Gate::Defer);
            // On: as before the switch existed.
            assert_eq!(gate_fri(ran, on()), Gate::Open);
        }
        // core-api could not say whether today's scan ran: wait, whatever
        // the switch says.
        for switch in [on(), paused(), None] {
            assert_eq!(gate_fri(Ran::Unknown, switch), Gate::Defer);
        }
    }

    /// Review C2: a scout restarted after today's scan posted, while the
    /// scan is paused, reads "already ran", not "paused": the already-ran
    /// check comes first, whatever the switch says.
    #[test]
    fn a_scan_that_already_ran_wins_over_a_pause_set_after_it() {
        for switch in [paused(), resumed_at(11, 0), on(), None] {
            assert_eq!(gate_fri(Ran::Yes, switch), Gate::AlreadyRan);
        }
    }

    #[test]
    fn a_resume_today_at_or_after_the_slot_means_the_pause_covered_it() {
        let fri = d(2026, 10, 9);
        let slot = t(SLOT.0, SLOT.1);
        let through = |s: Option<ScanSwitch>| paused_through_slot(s.unwrap(), fri, slot);
        assert!(through(resumed_at(11, 0)));
        assert!(through(resumed_at(8, 30)));
        // Resumed before the slot: today scans.
        assert!(!through(resumed_at(8, 29)));
        // Never changed, or still paused (the gate pauses for that itself).
        assert!(!through(on()));
        assert!(!through(paused()));
        // Resumed on an earlier date, even after that date's slot.
        let thursday = ScanSwitch {
            paused: false,
            set_at: Some(et(2026, 10, 8, 11, 0)),
        };
        assert!(!paused_through_slot(thursday, fri, slot));
        // The date is New York's: 23:30 ET on Thursday is Friday in UTC.
        let late_thursday = ScanSwitch {
            paused: false,
            set_at: Some(et(2026, 10, 8, 23, 30)),
        };
        assert_eq!(
            late_thursday.set_at.unwrap().date_naive(),
            fri,
            "a UTC Friday"
        );
        assert!(!paused_through_slot(late_thursday, fri, slot));
    }

    /// Review C1/C3: paused at the slot, resumed at 11:00, then restarted
    /// (a deploy) the same afternoon. The new process has no memory of the
    /// paused day and core-api recorded no scan, so only the switch's change
    /// time can say the day was paused: it must not scan.
    #[test]
    fn a_restart_after_a_resume_the_same_day_does_not_scan() {
        let fri = d(2026, 10, 9);
        // The restarted process: no attempts, not done, so due at 13:00.
        assert!(scan_due(
            scan_as_of(fri, t(13, 0)),
            t(13, 0),
            t(SLOT.0, SLOT.1),
            0,
            false
        ));
        assert_eq!(gate_fri(Ran::No, resumed_at(11, 0)), Gate::Pause);
        // Also when the resume came between two failed attempts' ticks.
        assert_eq!(gate_fri(Ran::NotAsked, resumed_at(11, 0)), Gate::Pause);
        // Resumed before the slot, the restarted process scans.
        assert_eq!(gate_fri(Ran::No, resumed_at(8, 0)), Gate::Open);
        // And the next weekday is a new date: it scans.
        let mon = gate(
            Ran::No,
            resumed_at(11, 0),
            d(2026, 10, 12),
            t(SLOT.0, SLOT.1),
        );
        assert_eq!(mon, Gate::Open);
    }

    #[test]
    fn a_due_unreadable_switch_says_core_api_and_a_not_due_one_says_nothing() {
        let fri = d(2026, 10, 9);
        // Due and deferred: the tick's own note, over a pause known from an
        // earlier read.
        assert_eq!(
            today_note(
                Some(scan_note::CORE_API_UNREACHABLE),
                None,
                day(fri, 0, false),
                true
            ),
            Some(scan_note::CORE_API_UNREACHABLE)
        );
        // Not due: no note of its own; the last known value still shows.
        assert_eq!(today_note(None, None, day(fri, 0, false), false), None);
        assert_eq!(
            today_note(None, None, day(fri, 0, false), true),
            Some(scan_note::PAUSED)
        );
    }

    #[test]
    fn paused_reads_paused_unless_today_already_scanned_or_is_a_weekend() {
        let fri = d(2026, 10, 9);
        let sat = d(2026, 10, 10);
        // Before the slot, paused.
        assert_eq!(
            today_note(None, None, day(fri, 0, false), true),
            Some(scan_note::PAUSED)
        );
        // The pause came after today's scan: that scan's line stands.
        assert_eq!(today_note(None, None, day(fri, 1, true), true), None);
        assert_eq!(
            today_note(
                None,
                Some(scan_note::ALREADY_RAN_TODAY),
                day(fri, 0, true),
                true
            ),
            Some(scan_note::ALREADY_RAN_TODAY)
        );
        // A weekend never scans, paused or not.
        assert_eq!(
            today_note(None, None, day(sat, 0, false), true),
            Some(scan_note::WEEKEND)
        );
        // Out of attempts before the pause: it gave up.
        assert_eq!(
            today_note(None, None, day(fri, 3, false), true),
            Some(scan_note::GAVE_UP)
        );
        // On: no note, as before the switch existed.
        assert_eq!(today_note(None, None, day(fri, 0, false), false), None);
    }

    /// The tick's sequence for a pause when the scan is due, then lifted
    /// later the same day: the gate pauses, today is done without an
    /// attempt and reads `paused`, and the lifted switch does not make it
    /// due again before the next slot.
    #[test]
    fn a_pause_when_due_marks_today_done_and_lifting_it_waits_for_the_next_slot() {
        let fri = d(2026, 10, 9);
        let scan_date = scan_as_of(fri, t(9, 0));
        assert!(scan_due(scan_date, t(9, 0), t(8, 30), 0, false));
        assert_eq!(gate_fri(Ran::No, paused()), Gate::Pause);
        // What `pause_today` leaves: no attempt, done, the date's note.
        let paused_day = day(fri, 0, true);
        assert_eq!(
            today_note(None, Some(scan_note::PAUSED), paused_day, true),
            Some(scan_note::PAUSED)
        );
        // Lifted at 11:00: not due, so the gate is not asked, and the day
        // keeps its note.
        let due = scan_due(scan_as_of(fri, t(11, 0)), t(11, 0), t(8, 30), 0, true);
        assert!(!due);
        assert_eq!(
            today_note(None, Some(scan_note::PAUSED), paused_day, false),
            Some(scan_note::PAUSED)
        );
        // Monday (a new date) is due at its slot again.
        let mon = d(2026, 10, 12);
        assert!(scan_due(
            scan_as_of(mon, t(8, 30)),
            t(8, 30),
            t(8, 30),
            0,
            false
        ));
    }

    #[test]
    fn only_core_apis_paused_refusal_reads_as_a_paused_day() {
        assert!(paused_refusal(&anyhow::Error::from(
            CoreApiError::ScanPaused
        )));
        for e in [
            anyhow::Error::from(CoreApiError::Status {
                status: 409,
                body: "{\"error\":\"duplicate\"}".into(),
            }),
            anyhow::Error::from(CoreApiError::Transport("down".into())),
            anyhow::anyhow!("scan_paused"),
        ] {
            assert!(!paused_refusal(&e), "{e}");
        }
    }
}
