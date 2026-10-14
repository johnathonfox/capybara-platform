//! The idea lifecycle, as one pure function. Every status change in
//! `ideas::db` is checked here first, so the rules live in one place and are
//! testable without a database.
//!
//! ```text
//! pending --claim ctx--> gathering --context--> ready --claim--> analyzing
//!    ^                       | lapse/retryable fail      ^          | analyzed | rejected
//!    +-----------------------+ (attempts < max)          +----------+ lapse/retryable fail
//! analyzed --load--> loaded --submit--> submitted
//! any open --dismiss--> dismissed ; any open --expire--> expired
//! too many attempts, or a non-retryable failure --> failed
//! ```
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdeaStatus {
    Pending,
    Gathering,
    Ready,
    Analyzing,
    Analyzed,
    Rejected,
    Failed,
    Loaded,
    Submitted,
    Expired,
    Dismissed,
}

pub const ALL: [IdeaStatus; 11] = [
    IdeaStatus::Pending,
    IdeaStatus::Gathering,
    IdeaStatus::Ready,
    IdeaStatus::Analyzing,
    IdeaStatus::Analyzed,
    IdeaStatus::Rejected,
    IdeaStatus::Failed,
    IdeaStatus::Loaded,
    IdeaStatus::Submitted,
    IdeaStatus::Expired,
    IdeaStatus::Dismissed,
];

impl IdeaStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            IdeaStatus::Pending => "pending",
            IdeaStatus::Gathering => "gathering",
            IdeaStatus::Ready => "ready",
            IdeaStatus::Analyzing => "analyzing",
            IdeaStatus::Analyzed => "analyzed",
            IdeaStatus::Rejected => "rejected",
            IdeaStatus::Failed => "failed",
            IdeaStatus::Loaded => "loaded",
            IdeaStatus::Submitted => "submitted",
            IdeaStatus::Expired => "expired",
            IdeaStatus::Dismissed => "dismissed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        ALL.into_iter().find(|st| st.as_str() == s)
    }

    /// No further transition is possible.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            IdeaStatus::Rejected
                | IdeaStatus::Failed
                | IdeaStatus::Submitted
                | IdeaStatus::Expired
                | IdeaStatus::Dismissed
        )
    }

    /// Counts against "one open idea per symbol" (the migration's partial
    /// unique index lists exactly these).
    pub fn is_open(self) -> bool {
        !self.is_terminal()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    ClaimContext,
    ContextStored,
    Claim,
    Analyzed,
    Rejected,
    /// A worker gave up. `attempts_after` is the count including this one.
    Fail {
        attempts_after: i16,
        retryable: bool,
    },
    /// A worker's lease ran out without a word.
    LeaseLapsed {
        attempts_after: i16,
    },
    Load,
    Submit,
    Dismiss,
    Expire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid {
    pub from: IdeaStatus,
    pub event: Event,
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot apply {:?} to an idea that is {}",
            self.event,
            self.from.as_str()
        )
    }
}

/// The status after `event`, or `Invalid` if the event doesn't apply.
pub fn next(from: IdeaStatus, event: Event, max_attempts: i16) -> Result<IdeaStatus, Invalid> {
    use Event as E;
    use IdeaStatus as S;
    let retry = |attempts_after: i16, back: S| {
        if attempts_after >= max_attempts {
            S::Failed
        } else {
            back
        }
    };
    let to = match (from, event) {
        (S::Pending, E::ClaimContext) => S::Gathering,
        (S::Gathering, E::ContextStored) => S::Ready,
        (S::Gathering, E::LeaseLapsed { attempts_after }) => retry(attempts_after, S::Pending),
        (
            S::Gathering,
            E::Fail {
                attempts_after,
                retryable,
            },
        ) => {
            if retryable {
                retry(attempts_after, S::Pending)
            } else {
                S::Failed
            }
        }
        (S::Ready, E::Claim) => S::Analyzing,
        (S::Analyzing, E::Analyzed) => S::Analyzed,
        (S::Analyzing, E::Rejected) => S::Rejected,
        (S::Analyzing, E::LeaseLapsed { attempts_after }) => retry(attempts_after, S::Ready),
        (
            S::Analyzing,
            E::Fail {
                attempts_after,
                retryable,
            },
        ) => {
            if retryable {
                retry(attempts_after, S::Ready)
            } else {
                S::Failed
            }
        }
        // Loading twice is harmless: the operator reopened the ticket.
        (S::Analyzed | S::Loaded, E::Load) => S::Loaded,
        (S::Analyzed | S::Loaded, E::Submit) => S::Submitted,
        (s, E::Dismiss) if s.is_open() => S::Dismissed,
        (s, E::Expire) if s.is_open() => S::Expired,
        _ => return Err(Invalid { from, event }),
    };
    Ok(to)
}

/// What a reader should be told, even if the expiry sweep hasn't run yet: an
/// open idea past its expiry is expired. A dead sweep must never make a stale
/// idea look live.
pub fn effective_status(
    status: IdeaStatus,
    expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> IdeaStatus {
    if status.is_open() && expires_at <= now {
        IdeaStatus::Expired
    } else {
        status
    }
}

/// When an analyzed idea stops being good: 16:00 New York time on the first
/// weekday at or after `now` whose 16:00 is still ahead. Legacy ideas became
/// DAY brackets, so an idea is good for one session. Exchange holidays are
/// not modelled; on one, the idea simply expires a session early, which is
/// the safe direction.
pub fn session_close_after(now: DateTime<Utc>) -> DateTime<Utc> {
    use chrono::{Datelike, Duration, NaiveTime, TimeZone, Weekday};
    use chrono_tz::America::New_York;
    let close = NaiveTime::from_hms_opt(16, 0, 0).expect("valid time");
    let mut day = now.with_timezone(&New_York).date_naive();
    for _ in 0..8 {
        let weekend = matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        if !weekend {
            if let Some(at) = New_York
                .from_local_datetime(&day.and_time(close))
                .earliest()
                .map(|t| t.with_timezone(&Utc))
            {
                if at > now {
                    return at;
                }
            }
        }
        day += Duration::days(1);
    }
    // Unreachable: within 8 days there is always a weekday 16:00 ahead.
    now + Duration::hours(24)
}

/// 00:00 New York time today, as UTC: the start of the day the daily caps
/// count from.
pub fn et_day_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let day = now
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive();
    et_date_start(day).unwrap_or(now)
}

/// 00:00 New York time on `day`, as UTC. Day arithmetic belongs on the
/// calendar date: 24 hours before a New York midnight is not one when the
/// clocks change between them.
pub fn et_date_start(day: chrono::NaiveDate) -> Option<DateTime<Utc>> {
    use chrono::{NaiveTime, TimeZone};
    chrono_tz::America::New_York
        .from_local_datetime(&day.and_time(NaiveTime::MIN))
        .earliest()
        .map(|t| t.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use Event as E;
    use IdeaStatus as S;

    #[test]
    fn status_strings_round_trip() {
        for s in ALL {
            assert_eq!(IdeaStatus::parse(s.as_str()), Some(s));
        }
        assert_eq!(IdeaStatus::parse("PENDING"), None);
    }

    #[test]
    fn the_happy_path() {
        let mut s = S::Pending;
        for e in [
            E::ClaimContext,
            E::ContextStored,
            E::Claim,
            E::Analyzed,
            E::Load,
            E::Load,
            E::Submit,
        ] {
            s = next(s, e, 3).unwrap();
        }
        assert_eq!(s, S::Submitted);
    }

    #[test]
    fn retries_go_back_one_step_until_attempts_run_out() {
        assert_eq!(
            next(S::Gathering, E::LeaseLapsed { attempts_after: 1 }, 3),
            Ok(S::Pending)
        );
        assert_eq!(
            next(S::Gathering, E::LeaseLapsed { attempts_after: 3 }, 3),
            Ok(S::Failed)
        );
        assert_eq!(
            next(
                S::Analyzing,
                E::Fail {
                    attempts_after: 2,
                    retryable: true
                },
                3
            ),
            Ok(S::Ready)
        );
        assert_eq!(
            next(
                S::Analyzing,
                E::Fail {
                    attempts_after: 3,
                    retryable: true
                },
                3
            ),
            Ok(S::Failed)
        );
        // e.g. the symbol isn't tradable: no point retrying.
        assert_eq!(
            next(
                S::Gathering,
                E::Fail {
                    attempts_after: 1,
                    retryable: false
                },
                3
            ),
            Ok(S::Failed)
        );
    }

    #[test]
    fn a_result_needs_a_claimed_idea() {
        for from in [S::Pending, S::Ready, S::Analyzed, S::Dismissed, S::Expired] {
            assert!(next(from, E::Analyzed, 3).is_err(), "{from:?}");
        }
        // A worker posting after the operator dismissed gets a clean refusal.
        assert!(next(S::Dismissed, E::Rejected, 3).is_err());
    }

    #[test]
    fn only_analyzed_ideas_load_or_submit() {
        for from in ALL {
            let ok = matches!(from, S::Analyzed | S::Loaded);
            assert_eq!(next(from, E::Load, 3).is_ok(), ok, "{from:?}");
            assert_eq!(next(from, E::Submit, 3).is_ok(), ok, "{from:?}");
        }
    }

    #[test]
    fn terminal_states_take_no_events() {
        let events = [
            E::ClaimContext,
            E::ContextStored,
            E::Claim,
            E::Analyzed,
            E::Rejected,
            E::Fail {
                attempts_after: 1,
                retryable: true,
            },
            E::LeaseLapsed { attempts_after: 1 },
            E::Load,
            E::Submit,
            E::Dismiss,
            E::Expire,
        ];
        for from in ALL.into_iter().filter(|s| s.is_terminal()) {
            for e in events {
                assert!(next(from, e, 3).is_err(), "{from:?} {e:?}");
            }
        }
    }

    #[test]
    fn effective_status_never_shows_a_stale_open_idea_as_live() {
        let t = Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap();
        let past = t - chrono::Duration::seconds(1);
        assert_eq!(effective_status(S::Analyzed, past, t), S::Expired);
        assert_eq!(
            effective_status(S::Analyzed, t + chrono::Duration::hours(1), t),
            S::Analyzed
        );
        // Terminal states keep their real outcome.
        assert_eq!(effective_status(S::Submitted, past, t), S::Submitted);
    }

    #[test]
    fn session_close_is_the_next_weekday_4pm_new_york() {
        // Thu 2026-10-01 12:00 ET (16:00 UTC, EDT) -> same day 16:00 ET = 20:00 UTC.
        let thu_noon = Utc.with_ymd_and_hms(2026, 10, 1, 16, 0, 0).unwrap();
        assert_eq!(
            session_close_after(thu_noon),
            Utc.with_ymd_and_hms(2026, 10, 1, 20, 0, 0).unwrap()
        );
        // Thu 16:30 ET (post-close scan) -> Fri 16:00 ET.
        let thu_after = Utc.with_ymd_and_hms(2026, 10, 1, 20, 30, 0).unwrap();
        assert_eq!(
            session_close_after(thu_after),
            Utc.with_ymd_and_hms(2026, 10, 2, 20, 0, 0).unwrap()
        );
        // Fri after close -> Mon.
        let fri_after = Utc.with_ymd_and_hms(2026, 10, 2, 21, 0, 0).unwrap();
        assert_eq!(
            session_close_after(fri_after),
            Utc.with_ymd_and_hms(2026, 10, 5, 20, 0, 0).unwrap()
        );
        // Across the DST change (Nov 2 2026): Fri Oct 30 after close -> Mon Nov 2 16:00 EST = 21:00 UTC.
        let before_dst = Utc.with_ymd_and_hms(2026, 10, 30, 21, 0, 0).unwrap();
        assert_eq!(
            session_close_after(before_dst),
            Utc.with_ymd_and_hms(2026, 11, 2, 21, 0, 0).unwrap()
        );
    }

    #[test]
    fn et_day_starts_at_new_york_midnight() {
        // 02:00 UTC Oct 2 is still Oct 1 in New York (22:00 EDT).
        let t = Utc.with_ymd_and_hms(2026, 10, 2, 2, 0, 0).unwrap();
        assert_eq!(
            et_day_start(t),
            Utc.with_ymd_and_hms(2026, 10, 1, 4, 0, 0).unwrap()
        );
    }

    proptest::proptest! {
        /// Total, and nothing ever leaves a terminal state.
        #[test]
        fn next_is_total_and_terminal_is_final(
            from in 0usize..11, ev in 0usize..11, attempts in -2i16..6, retryable in proptest::bool::ANY, max in 1i16..5,
        ) {
            let events = [
                E::ClaimContext, E::ContextStored, E::Claim, E::Analyzed, E::Rejected,
                E::Fail { attempts_after: attempts, retryable }, E::LeaseLapsed { attempts_after: attempts },
                E::Load, E::Submit, E::Dismiss, E::Expire,
            ];
            let from = ALL[from];
            let r = next(from, events[ev], max);
            if from.is_terminal() {
                proptest::prop_assert!(r.is_err());
            }
            if let Ok(to) = r {
                proptest::prop_assert!(to != S::Pending || from == S::Gathering);
            }
        }
    }
}
