//! `GET /ideas/scout` (UI gaps #69, #75): the scanner's own report
//! (`contracts::idea_ops::ScoutReport`): its schedule as it computes it, what
//! today's scan did, and the last attempt, failures included.
//!
//! Before this the only place a failed scan showed was this service's log:
//! `/ideas/scans/latest` holds successful scans only, so a scan that failed
//! three times read on the UI as "the last scan was yesterday's", and the UI
//! guessed the schedule ("after the US close") while the host ran premarket.
//!
//! Facts about this process only, relative to `started_at_ns`: a failure from
//! before a restart is gone, and the report says when the restart was. A
//! failure is a coarse class (vendor, kind, status), never the vendor's text.
//!
//! The daily-scan switch (`admin_settings::IDEA_DAILY_SCAN`, DECISIONS 26)
//! is reported as the scout last read it (`scan_paused`, and when). While it
//! is paused the schedule is never due and names no next slot, and a date the
//! scout has not ticked on yet reads `paused` (a weekend still reads
//! `weekend`). Who paused it, and when, is core-api's to say, not this
//! report's.

use std::sync::{Arc, Mutex};

use axum::{extract::State, routing::get, Json, Router};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::America::New_York;
use context_sources::{FailureKind, SourceError};
use contracts::feeds::exit;
use contracts::idea_ops::{
    kind, scan_failure, scan_note, scan_outcome, scan_source, scout_state, ScanAttempt, ScanDay,
    ScanFailure, ScanSchedule, ScoutReport,
};

use crate::core_api::CoreApiError;
use crate::scan::ScanError;

/// The schedule facts the scout runs on, fixed at boot.
#[derive(Debug, Clone)]
pub struct Schedule {
    pub run_at_et: NaiveTime,
    /// `scan_window`, from the scout's own close rule.
    pub window: &'static str,
    pub top_n: u32,
    pub max_attempts: u32,
    /// The funnel version the scan runs, one of `contracts::idea_ops::funnel`
    /// (F-44 D): the board's `schedule.funnel`, the same name its candidates
    /// carry as `rank_facts.funnel`.
    pub funnel: &'static str,
}

/// One New York date's scan state, as the scout's tick left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayState {
    pub date: NaiveDate,
    pub attempts: u32,
    pub done: bool,
}

struct Inner {
    report: ScoutReport,
    schedule: Option<Schedule>,
    day: Option<DayState>,
}

pub struct ScoutBoard {
    inner: Mutex<Inner>,
}

fn blank(started_at_ns: i64, enabled: bool, state: &str) -> ScoutReport {
    ScoutReport {
        kind: kind::IDEA_SCOUT.into(),
        generated_at_ns: started_at_ns,
        started_at_ns,
        enabled,
        state: state.into(),
        flag: None,
        exit: None,
        schedule: None,
        today: None,
        last_attempt: None,
        last_tick_at_ns: None,
        last_tick_error_at_ns: None,
        poll_secs: None,
        stale_after_secs: None,
        stalled: false,
        scan_paused: None,
        scan_switch_read_at_ns: None,
    }
}

fn ns(t: DateTime<Utc>) -> i64 {
    t.timestamp_nanos_opt().unwrap_or(i64::MAX)
}

/// `run_at` on `date` in New York, as UTC. A time inside a DST gap (none of
/// the plausible scan times) resolves to the earliest valid instant, else
/// `None`. The dry run (`dryrun::run`) puts a replayed scan at the same
/// instant.
pub(crate) fn slot(date: NaiveDate, run_at: NaiveTime) -> Option<DateTime<Utc>> {
    let local = New_York.from_local_datetime(&date.and_time(run_at));
    local
        .earliest()
        .or_else(|| local.latest())
        .map(|t| t.with_timezone(&Utc))
}

fn weekday(d: NaiveDate) -> bool {
    !matches!(d.weekday(), Weekday::Sat | Weekday::Sun)
}

/// The next scan slot and whether one is due now, as of `now`.
///
/// Today's slot counts while today is a weekday, its scan is not done and
/// attempts remain: it is `due` once its time has passed (the returned slot
/// is then today's, in the past). Otherwise the next weekday's slot. Holidays
/// are not known here: the scan finds them (it posts `no_session`).
pub fn next_scan_at(
    now: DateTime<Utc>,
    run_at: NaiveTime,
    day: Option<DayState>,
    max_attempts: u32,
) -> (Option<DateTime<Utc>>, bool) {
    let et = now.with_timezone(&New_York);
    let today = et.date_naive();
    let (attempts, done) = match day {
        Some(d) if d.date == today => (d.attempts, d.done),
        _ => (0, false),
    };
    if weekday(today) && !done && attempts < max_attempts {
        let due = et.time() >= run_at;
        return (slot(today, run_at), due);
    }
    let mut d = today;
    for _ in 0..8 {
        d = match d.succ_opt() {
            Some(n) => n,
            None => return (None, false),
        };
        if weekday(d) {
            if let Some(t) = slot(d, run_at) {
                return (Some(t), false);
            }
        }
    }
    (None, false)
}

/// The coarse class of a failed scan: which source, what kind, what status.
/// Never the vendor's message.
pub fn failure_of(e: &anyhow::Error) -> ScanFailure {
    if let Some(ScanError::Source(s)) = e.downcast_ref::<ScanError>() {
        return source_failure(s);
    }
    if let Some(s) = e.downcast_ref::<SourceError>() {
        return source_failure(s);
    }
    match e.downcast_ref::<CoreApiError>() {
        Some(CoreApiError::Status { status, .. }) => ScanFailure {
            source: scan_source::CORE_API.into(),
            kind: scan_failure::STATUS.into(),
            status: Some(*status),
        },
        // The tick reads this one as a paused day, not a failure; classed
        // here as what it is on the wire should it ever be reported.
        Some(CoreApiError::ScanPaused) => ScanFailure {
            source: scan_source::CORE_API.into(),
            kind: scan_failure::STATUS.into(),
            status: Some(409),
        },
        // A transport failure, or an error this mapping does not know: both
        // are "core-api could not be asked" from the scan's side.
        _ => ScanFailure {
            source: scan_source::CORE_API.into(),
            kind: scan_failure::TRANSPORT.into(),
            status: None,
        },
    }
}

fn source_failure(s: &SourceError) -> ScanFailure {
    let kind = match s.kind {
        FailureKind::Refused => scan_failure::REFUSED,
        FailureKind::RateLimited => scan_failure::RATE_LIMITED,
        FailureKind::NotFound => scan_failure::NOT_FOUND,
        FailureKind::Upstream => scan_failure::UPSTREAM,
        FailureKind::Malformed => scan_failure::MALFORMED,
    };
    ScanFailure {
        source: s.vendor.as_str().into(),
        kind: kind.into(),
        status: s.status,
    }
}

impl ScoutBoard {
    pub fn disabled(flag: &str, started_at_ns: i64) -> Arc<Self> {
        let mut report = blank(started_at_ns, false, scout_state::DISABLED);
        report.flag = Some(flag.into());
        Arc::new(Self {
            inner: Mutex::new(Inner {
                report,
                schedule: None,
                day: None,
            }),
        })
    }

    pub fn running(
        started_at_ns: i64,
        schedule: Schedule,
        poll_secs: u64,
        stale_after_secs: u64,
    ) -> Arc<Self> {
        let mut report = blank(started_at_ns, true, scout_state::RUNNING);
        report.poll_secs = Some(poll_secs);
        report.stale_after_secs = Some(stale_after_secs);
        Arc::new(Self {
            inner: Mutex::new(Inner {
                report,
                schedule: Some(schedule),
                day: None,
            }),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        f(&mut self.inner.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn tick_started(&self, now_ns: i64) {
        self.with(|i| i.report.last_tick_at_ns = Some(now_ns));
    }

    pub fn tick_failed(&self, now_ns: i64) {
        self.with(|i| i.report.last_tick_error_at_ns = Some(now_ns));
    }

    /// Today's state after a tick, with the reason it did not scan when that
    /// is one of `scan_note`.
    pub fn day(&self, day: DayState, note: Option<&str>, deferred_at_ns: Option<i64>) {
        self.with(|i| {
            i.day = Some(day);
            i.report.today = Some(ScanDay {
                date_et: day.date.to_string(),
                attempts: day.attempts,
                done: day.done,
                note: note.map(Into::into),
                deferred_at_ns,
            });
        });
    }

    pub fn attempt(&self, attempt: ScanAttempt) {
        self.with(|i| i.report.last_attempt = Some(attempt));
    }

    /// The daily-scan switch as a tick read it from core-api at
    /// `read_at_ns`. A failed read leaves the last one in place.
    pub fn scan_switch(&self, paused: bool, read_at_ns: i64) {
        self.with(|i| {
            i.report.scan_paused = Some(paused);
            i.report.scan_switch_read_at_ns = Some(read_at_ns);
        });
    }

    fn stopped(&self, how: &str) {
        self.with(|i| {
            i.report.state = scout_state::STOPPED.into();
            i.report.exit = Some(how.into());
        });
    }

    /// The report as of `now`: the schedule's next slot and whether one is
    /// due, a day that has rolled over since the last tick read fresh, and
    /// `stalled` when a running loop has not ticked within its bound. While
    /// the daily scan is paused no slot is next and none is due.
    pub fn snapshot(&self, now: DateTime<Utc>) -> ScoutReport {
        self.with(|i| {
            let mut out = i.report.clone();
            let now_ns = ns(now);
            out.generated_at_ns = now_ns;
            let paused = out.scan_paused == Some(true);
            let today = now.with_timezone(&New_York).date_naive();
            let current = i.day.filter(|d| d.date == today);
            if current.is_none() {
                // The last tick was on an earlier date: today has not started.
                let note = if !weekday(today) {
                    Some(scan_note::WEEKEND)
                } else if paused {
                    Some(scan_note::PAUSED)
                } else {
                    None
                };
                out.today = Some(ScanDay {
                    date_et: today.to_string(),
                    attempts: 0,
                    done: false,
                    note: note.map(Into::into),
                    deferred_at_ns: None,
                });
            }
            if let Some(s) = &i.schedule {
                let (next, due) = if paused {
                    (None, false)
                } else {
                    next_scan_at(now, s.run_at_et, current, s.max_attempts)
                };
                out.schedule = Some(ScanSchedule {
                    at_et: s.run_at_et.format("%H:%M").to_string(),
                    window: s.window.into(),
                    weekdays_only: true,
                    top_n: Some(s.top_n),
                    max_attempts: Some(s.max_attempts),
                    funnel: Some(s.funnel.into()),
                    next_at_ns: next.map(ns),
                    due,
                });
            }
            out.stalled = match (out.state.as_str(), out.stale_after_secs) {
                (scout_state::RUNNING, Some(secs)) => {
                    let since = out.last_tick_at_ns.unwrap_or(out.started_at_ns);
                    now_ns.saturating_sub(since) > (secs as i64).saturating_mul(1_000_000_000)
                }
                _ => false,
            };
            out
        })
    }
}

/// A failed attempt at `at`.
pub fn failed_attempt(at: DateTime<Utc>, e: &anyhow::Error) -> ScanAttempt {
    ScanAttempt {
        at_ns: ns(at),
        outcome: scan_outcome::FAILED.into(),
        as_of: None,
        session_date: None,
        universe: None,
        ranked: None,
        posted: None,
        inserted: None,
        macro_stored: None,
        failure: Some(failure_of(e)),
    }
}

/// Moved into the scout's loop task; marks it stopped however it ends.
pub struct ExitGuard {
    board: Arc<ScoutBoard>,
}

impl ExitGuard {
    pub fn new(board: Arc<ScoutBoard>) -> Self {
        Self { board }
    }
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        // The loop never returns on its own (tick errors are retried), so an
        // end is a panic or a cancelled runtime.
        let how = if std::thread::panicking() {
            exit::PANICKED
        } else {
            exit::RETURNED
        };
        self.board.stopped(how);
    }
}

pub fn router(board: Arc<ScoutBoard>) -> Router {
    Router::new()
        .route("/ideas/scout", get(report))
        .with_state(board)
}

async fn report(State(board): State<Arc<ScoutBoard>>) -> Json<ScoutReport> {
    Json(board.snapshot(Utc::now()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::idea_ops::{funnel, scan_window};

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }
    fn hm(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }
    fn day(date: &str, attempts: u32, done: bool) -> Option<DayState> {
        Some(DayState {
            date: date.parse().unwrap(),
            attempts,
            done,
        })
    }

    #[test]
    fn before_the_slot_on_a_weekday_the_slot_is_today_and_not_due() {
        // Friday 2026-10-09, 07:00 ET (EDT, UTC-4).
        let (next, due) = next_scan_at(at("2026-10-09T11:00:00Z"), hm(8, 30), None, 3);
        assert_eq!(next, Some(at("2026-10-09T12:30:00Z")));
        assert!(!due);
    }

    #[test]
    fn after_the_slot_it_is_due_until_done_or_out_of_attempts() {
        let now = at("2026-10-09T13:00:00Z"); // 09:00 ET
        assert_eq!(
            next_scan_at(now, hm(8, 30), day("2026-10-09", 1, false), 3),
            (Some(at("2026-10-09T12:30:00Z")), true)
        );
        // Done, or out of attempts: next is Monday (Friday → Monday).
        for d in [day("2026-10-09", 1, true), day("2026-10-09", 3, false)] {
            assert_eq!(
                next_scan_at(now, hm(8, 30), d, 3),
                (Some(at("2026-10-12T12:30:00Z")), false)
            );
        }
    }

    #[test]
    fn a_weekend_waits_for_monday_and_a_stale_day_reads_fresh() {
        // Saturday 2026-10-10 noon ET.
        let sat = at("2026-10-10T16:00:00Z");
        assert_eq!(
            next_scan_at(sat, hm(8, 30), None, 3),
            (Some(at("2026-10-12T12:30:00Z")), false)
        );
        // Thursday's state does not carry into Friday.
        let fri = at("2026-10-09T13:00:00Z");
        assert!(next_scan_at(fri, hm(8, 30), day("2026-10-08", 3, true), 3).1);
    }

    #[test]
    fn slots_follow_new_york_daylight_saving() {
        // 2026-11-02 is a Monday after DST ends (EST, UTC-5).
        let (next, _) = next_scan_at(at("2026-11-02T10:00:00Z"), hm(8, 30), None, 3);
        assert_eq!(next, Some(at("2026-11-02T13:30:00Z")));
        // A time that does not exist in New York (the spring-forward hour,
        // always a Sunday) has no slot rather than a wrong one.
        let change_day: NaiveDate = "2027-03-14".parse().unwrap();
        assert_eq!(slot(change_day, hm(2, 30)), None);
    }

    #[test]
    fn failures_are_classes_never_messages() {
        let core = anyhow::Error::from(CoreApiError::Status {
            status: 503,
            body: "secret-ish body".into(),
        });
        let f = failure_of(&core);
        assert_eq!(
            (f.source.as_str(), f.kind.as_str(), f.status),
            ("core_api", "status", Some(503))
        );
        let t = failure_of(&anyhow::Error::from(CoreApiError::Transport("x".into())));
        assert_eq!(
            (t.source.as_str(), t.kind.as_str()),
            ("core_api", "transport")
        );
        let json = serde_json::to_string(&f).unwrap();
        assert!(!json.contains("secret-ish"), "{json}");
    }

    fn board() -> Arc<ScoutBoard> {
        ScoutBoard::running(
            ns(at("2026-10-09T10:00:00Z")),
            Schedule {
                run_at_et: hm(8, 30),
                window: scan_window::PREVIOUS_SESSION,
                top_n: 5,
                max_attempts: 3,
                funnel: funnel::MOVERS_V1,
            },
            30,
            660,
        )
    }

    #[test]
    fn the_snapshot_carries_schedule_day_and_stall() {
        let b = board();
        let now = at("2026-10-09T13:00:00Z");
        b.tick_started(ns(now));
        b.day(
            DayState {
                date: "2026-10-09".parse().unwrap(),
                attempts: 1,
                done: false,
            },
            None,
            None,
        );
        b.attempt(failed_attempt(
            now,
            &anyhow::Error::from(CoreApiError::Transport("down".into())),
        ));
        let r = b.snapshot(now);
        let s = r.schedule.unwrap();
        assert_eq!(
            (s.at_et.as_str(), s.window.as_str(), s.due),
            ("08:30", "previous_session", true)
        );
        assert_eq!(s.funnel.as_deref(), Some(funnel::MOVERS_V1));
        assert_eq!(r.today.unwrap().attempts, 1);
        assert_eq!(r.last_attempt.unwrap().outcome, scan_outcome::FAILED);
        assert!(!r.stalled);
        // No tick for longer than the bound.
        assert!(b.snapshot(at("2026-10-09T13:12:00Z")).stalled);
    }

    #[test]
    fn a_day_with_no_tick_yet_reads_fresh_and_names_a_weekend() {
        let b = board();
        let r = b.snapshot(at("2026-10-10T16:00:00Z"));
        let today = r.today.unwrap();
        assert_eq!(today.date_et, "2026-10-10");
        assert_eq!(today.note.as_deref(), Some(scan_note::WEEKEND));
    }

    #[test]
    fn disabled_names_its_flag_and_the_guard_marks_a_stop() {
        let d = ScoutBoard::disabled("IDEA_SCOUT_ENABLED", 0);
        let r = d.snapshot(at("2026-10-09T13:00:00Z"));
        assert_eq!(
            (r.state.as_str(), r.flag.as_deref()),
            ("disabled", Some("IDEA_SCOUT_ENABLED"))
        );
        assert!(r.schedule.is_none() && !r.stalled);

        let b = board();
        drop(ExitGuard::new(b.clone()));
        let r = b.snapshot(at("2026-10-09T13:00:00Z"));
        assert_eq!(r.state, scout_state::STOPPED);
        assert_eq!(r.exit.as_deref(), Some(exit::RETURNED));
        assert!(!r.stalled);
    }

    #[test]
    fn the_board_names_the_funnel_it_booted_with_even_once_stopped() {
        let b = ScoutBoard::running(
            ns(at("2026-10-09T10:00:00Z")),
            Schedule {
                run_at_et: hm(8, 30),
                window: scan_window::PREVIOUS_SESSION,
                top_n: 5,
                max_attempts: 3,
                funnel: funnel::SWING_V1,
            },
            30,
            660,
        );
        let now = at("2026-10-09T13:00:00Z");
        let r = b.snapshot(now);
        assert_eq!(
            r.schedule.as_ref().unwrap().funnel.as_deref(),
            Some(funnel::SWING_V1)
        );
        // On the wire as the board's `schedule.funnel`, the version's name.
        let wire = serde_json::to_value(&r).unwrap();
        assert_eq!(wire["schedule"]["funnel"], "swing_v1");

        // A stopped scout still says which funnel its scans ran.
        drop(ExitGuard::new(b.clone()));
        let stopped = b.snapshot(now);
        assert_eq!(stopped.state, scout_state::STOPPED);
        assert_eq!(
            stopped.schedule.unwrap().funnel.as_deref(),
            Some(funnel::SWING_V1)
        );
    }

    #[test]
    fn paused_after_the_slot_nothing_is_due_or_next_and_the_switch_shows() {
        let b = board();
        // Friday 2026-10-09 09:00 ET, after the 08:30 slot, no attempt yet:
        // on, the slot is due.
        let now = at("2026-10-09T13:00:00Z");
        b.day(
            DayState {
                date: "2026-10-09".parse().unwrap(),
                attempts: 0,
                done: false,
            },
            None,
            None,
        );
        assert!(b.snapshot(now).schedule.unwrap().due);
        // Paused (the tick marks the day done with the note `paused`).
        b.scan_switch(true, ns(now));
        b.day(
            DayState {
                date: "2026-10-09".parse().unwrap(),
                attempts: 0,
                done: true,
            },
            Some(scan_note::PAUSED),
            None,
        );
        let r = b.snapshot(now);
        let s = r.schedule.unwrap();
        assert_eq!((s.due, s.next_at_ns), (false, None));
        assert_eq!(s.at_et, "08:30");
        assert_eq!(
            (r.scan_paused, r.scan_switch_read_at_ns),
            (Some(true), Some(ns(now)))
        );
        assert_eq!(r.today.unwrap().note.as_deref(), Some(scan_note::PAUSED));
        // Even a day the tick left due (paused between ticks) is not due.
        b.day(
            DayState {
                date: "2026-10-09".parse().unwrap(),
                attempts: 1,
                done: false,
            },
            None,
            None,
        );
        let s = b.snapshot(now).schedule.unwrap();
        assert_eq!((s.due, s.next_at_ns), (false, None));
        // Resumed: the schedule is the scout's own again (done today, so
        // Monday's slot).
        b.scan_switch(false, ns(now));
        b.day(
            DayState {
                date: "2026-10-09".parse().unwrap(),
                attempts: 0,
                done: true,
            },
            Some(scan_note::PAUSED),
            None,
        );
        let r = b.snapshot(now);
        let s = r.schedule.unwrap();
        assert_eq!(
            (s.due, s.next_at_ns),
            (false, Some(ns(at("2026-10-12T12:30:00Z"))))
        );
        assert_eq!(r.scan_paused, Some(false));
    }

    #[test]
    fn a_new_date_while_paused_reads_paused_and_a_weekend_still_reads_weekend() {
        let b = board();
        // The last tick was Thursday's, paused.
        b.scan_switch(true, ns(at("2026-10-08T23:59:00Z")));
        b.day(
            DayState {
                date: "2026-10-08".parse().unwrap(),
                attempts: 0,
                done: true,
            },
            Some(scan_note::PAUSED),
            None,
        );
        // Friday before any tick: a weekday, so `paused`.
        let fri = b.snapshot(at("2026-10-09T11:00:00Z")).today.unwrap();
        assert_eq!((fri.date_et.as_str(), fri.done), ("2026-10-09", false));
        assert_eq!(fri.note.as_deref(), Some(scan_note::PAUSED));
        // Saturday: a weekend never scans, paused or not.
        let sat = b.snapshot(at("2026-10-10T16:00:00Z"));
        assert_eq!(sat.today.unwrap().note.as_deref(), Some(scan_note::WEEKEND));
        assert_eq!(sat.schedule.unwrap().next_at_ns, None);
        // On, a new weekday has no note, as before the switch existed.
        b.scan_switch(false, ns(at("2026-10-08T23:59:30Z")));
        assert_eq!(
            b.snapshot(at("2026-10-09T11:00:00Z")).today.unwrap().note,
            None
        );
    }

    #[test]
    fn a_board_that_never_read_the_switch_reports_none_and_schedules_as_before() {
        let d = ScoutBoard::disabled("IDEA_SCOUT_ENABLED", 0);
        let r = d.snapshot(at("2026-10-09T13:00:00Z"));
        assert_eq!((r.scan_paused, r.scan_switch_read_at_ns), (None, None));
        let r = board().snapshot(at("2026-10-09T13:00:00Z"));
        assert_eq!((r.scan_paused, r.scan_switch_read_at_ns), (None, None));
        assert!(r.schedule.unwrap().due);
        assert_eq!(r.today.unwrap().note, None);
    }

    #[test]
    fn a_paused_refusal_is_classed_as_core_apis_409() {
        let f = failure_of(&anyhow::Error::from(CoreApiError::ScanPaused));
        assert_eq!(
            (f.source.as_str(), f.kind.as_str(), f.status),
            ("core_api", "status", Some(409))
        );
    }
}
