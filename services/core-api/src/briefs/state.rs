//! A strategy brief's lifecycle (DECISIONS 22), as a pure function: every SQL
//! update in `briefs::db` encodes one arm of [`next`], and the tests list
//! every pair that is allowed.
//!
//! The rule the rest follows: **once a run has registered a version, the
//! brief is never authored again.** Spending a second run would mint a second
//! version of a lineage whose first version core-api is already judging; the
//! answer is whatever core-api's own gate records for the version that exists.

use contracts::brief_ops::brief_status as s;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BriefStatus {
    Queued,
    Authoring,
    Done,
    Failed,
    Cancelled,
    Expired,
}

impl BriefStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            BriefStatus::Queued => s::QUEUED,
            BriefStatus::Authoring => s::AUTHORING,
            BriefStatus::Done => s::DONE,
            BriefStatus::Failed => s::FAILED,
            BriefStatus::Cancelled => s::CANCELLED,
            BriefStatus::Expired => s::EXPIRED,
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        Some(match v {
            s::QUEUED => BriefStatus::Queued,
            s::AUTHORING => BriefStatus::Authoring,
            s::DONE => BriefStatus::Done,
            s::FAILED => BriefStatus::Failed,
            s::CANCELLED => BriefStatus::Cancelled,
            s::EXPIRED => BriefStatus::Expired,
            _ => return None,
        })
    }
}

/// `status_reason` values.
pub mod reason {
    /// The registered version has no promotion record.
    pub const UNPROMOTED: &str = "unpromoted";
    /// A run failed after registering a version; never authored again.
    pub const FAILED_AFTER_REGISTER: &str = "failed_after_register";
    /// A lease lapsed after registering a version that is not judged yet.
    pub const LAPSED_AFTER_REGISTER: &str = "lapsed_after_register";
    pub const FAILED: &str = "failed";
    pub const LAPSED: &str = "lapsed";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Claim,
    /// The worker reported a registered version; `judged` when core-api has
    /// a promotion record for it.
    Result {
        judged: bool,
    },
    Fail {
        registered: bool,
        retryable: bool,
        /// Attempts so far, this one included (counted at claim).
        attempts: i16,
        max: i16,
    },
    LeaseLapsed {
        registered: bool,
        judged: bool,
        attempts: i16,
        max: i16,
    },
    Cancel,
    Expire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Next {
    pub to: BriefStatus,
    pub reason: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a {from:?} brief cannot take {event:?}")]
pub struct Invalid {
    pub from: BriefStatus,
    pub event: Event,
}

fn to(to: BriefStatus, reason: Option<&'static str>) -> Result<Next, Invalid> {
    Ok(Next { to, reason })
}

/// The brief's next status. `from_reason` matters for one arm: a late result
/// may still close a brief that failed only because its lease lapsed after
/// it registered.
pub fn next(from: BriefStatus, from_reason: Option<&str>, event: Event) -> Result<Next, Invalid> {
    use BriefStatus::*;
    match (from, event) {
        (Queued, Event::Claim) => to(Authoring, None),

        (Authoring, Event::Result { judged: true }) => to(Done, None),
        (Authoring, Event::Result { judged: false }) => to(Failed, Some(reason::UNPROMOTED)),
        // A result that arrives after the sweep re-queued the brief, or
        // failed it for a lapse after registering: the version exists and is
        // judged, so the brief is done.
        (Queued, Event::Result { judged: true }) => to(Done, None),
        (Failed, Event::Result { judged: true })
            if from_reason == Some(reason::LAPSED_AFTER_REGISTER) =>
        {
            to(Done, None)
        }

        (
            Authoring,
            Event::Fail {
                registered: true, ..
            },
        ) => to(Failed, Some(reason::FAILED_AFTER_REGISTER)),
        (
            Authoring,
            Event::Fail {
                retryable: true,
                attempts,
                max,
                ..
            },
        ) if attempts < max => to(Queued, None),
        (Authoring, Event::Fail { .. }) => to(Failed, Some(reason::FAILED)),

        (Authoring, Event::LeaseLapsed { judged: true, .. }) => to(Done, None),
        (
            Authoring,
            Event::LeaseLapsed {
                registered: true, ..
            },
        ) => to(Failed, Some(reason::LAPSED_AFTER_REGISTER)),
        (Authoring, Event::LeaseLapsed { attempts, max, .. }) if attempts < max => to(Queued, None),
        (Authoring, Event::LeaseLapsed { .. }) => to(Failed, Some(reason::LAPSED)),

        (Queued, Event::Cancel) => to(Cancelled, None),
        (Queued, Event::Expire) => to(Expired, None),

        (from, event) => Err(Invalid { from, event }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use BriefStatus::*;

    const ALL: [BriefStatus; 6] = [Queued, Authoring, Done, Failed, Cancelled, Expired];

    fn fail(registered: bool, retryable: bool, attempts: i16) -> Event {
        Event::Fail {
            registered,
            retryable,
            attempts,
            max: 2,
        }
    }

    fn lapse(registered: bool, judged: bool, attempts: i16) -> Event {
        Event::LeaseLapsed {
            registered,
            judged,
            attempts,
            max: 2,
        }
    }

    #[test]
    fn the_allowed_transitions() {
        let n = |f, r, e| next(f, r, e).map(|n| (n.to, n.reason));
        assert_eq!(n(Queued, None, Event::Claim), Ok((Authoring, None)));
        assert_eq!(
            n(Authoring, None, Event::Result { judged: true }),
            Ok((Done, None))
        );
        assert_eq!(
            n(Authoring, None, Event::Result { judged: false }),
            Ok((Failed, Some(reason::UNPROMOTED)))
        );
        assert_eq!(
            n(Queued, None, Event::Result { judged: true }),
            Ok((Done, None))
        );
        assert_eq!(
            n(
                Failed,
                Some(reason::LAPSED_AFTER_REGISTER),
                Event::Result { judged: true }
            ),
            Ok((Done, None))
        );
        assert_eq!(n(Authoring, None, fail(false, true, 1)), Ok((Queued, None)));
        assert_eq!(
            n(Authoring, None, fail(false, true, 2)),
            Ok((Failed, Some(reason::FAILED)))
        );
        assert_eq!(
            n(Authoring, None, fail(false, false, 1)),
            Ok((Failed, Some(reason::FAILED)))
        );
        assert_eq!(
            n(Authoring, None, lapse(false, false, 1)),
            Ok((Queued, None))
        );
        assert_eq!(
            n(Authoring, None, lapse(false, false, 2)),
            Ok((Failed, Some(reason::LAPSED)))
        );
        assert_eq!(n(Authoring, None, lapse(true, true, 2)), Ok((Done, None)));
        assert_eq!(n(Queued, None, Event::Cancel), Ok((Cancelled, None)));
        assert_eq!(n(Queued, None, Event::Expire), Ok((Expired, None)));
    }

    /// Once a version is registered the brief is never queued again,
    /// whatever the retry flag or the attempts left.
    #[test]
    fn a_registered_version_is_never_authored_again() {
        for attempts in 0..5 {
            for retryable in [false, true] {
                let n = next(Authoring, None, fail(true, retryable, attempts)).unwrap();
                assert_eq!(
                    (n.to, n.reason),
                    (Failed, Some(reason::FAILED_AFTER_REGISTER))
                );
            }
            let n = next(Authoring, None, lapse(true, false, attempts)).unwrap();
            assert_eq!(
                (n.to, n.reason),
                (Failed, Some(reason::LAPSED_AFTER_REGISTER))
            );
        }
    }

    #[test]
    fn everything_else_is_invalid() {
        let events = [
            Event::Claim,
            Event::Result { judged: true },
            Event::Result { judged: false },
            fail(false, true, 1),
            lapse(false, false, 1),
            Event::Cancel,
            Event::Expire,
        ];
        let allowed = |f: BriefStatus, e: &Event| {
            matches!(
                (f, e),
                (Queued, Event::Claim | Event::Cancel | Event::Expire)
                    | (Queued, Event::Result { judged: true })
                    | (
                        Authoring,
                        Event::Result { .. } | Event::Fail { .. } | Event::LeaseLapsed { .. }
                    )
            )
        };
        for f in ALL {
            for e in events {
                assert_eq!(next(f, None, e).is_ok(), allowed(f, &e), "{f:?} + {e:?}");
            }
        }
        // A brief being authored cannot be cancelled: it finishes within its cap.
        assert!(next(Authoring, None, Event::Cancel).is_err());
        // A plain failure is final; only a lapse-after-register can still close.
        assert!(next(Failed, Some(reason::FAILED), Event::Result { judged: true }).is_err());
        assert!(next(
            Failed,
            Some(reason::LAPSED_AFTER_REGISTER),
            Event::Result { judged: false }
        )
        .is_err());
    }

    #[test]
    fn statuses_round_trip_their_wire_names() {
        for st in ALL {
            assert_eq!(BriefStatus::parse(st.as_str()), Some(st));
        }
        assert_eq!(BriefStatus::parse("running"), None);
    }
}
