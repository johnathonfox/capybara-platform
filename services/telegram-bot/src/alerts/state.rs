//! The alert state machine, pure: `step` takes the previous entry for a key,
//! one observation, the clock, and the policy, and returns the next entry
//! with the effects to announce. No network, no clock of its own, so every
//! transition is a unit test.
//!
//! The rules it holds:
//! - a condition fires once (after its hold, if it has one), reminds every
//!   `remind_secs` while it keeps firing, and resolves once with its duration;
//! - a read that keeps failing is said once as "could not check", and never
//!   resolves anything: a firing alert stays firing, a clear one stays clear;
//! - no reminder is sent on stale data (while the check is unknown).

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Severity {
    /// Loses money or hides a loss: always loud.
    Page,
    Warn,
    Info,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Page => "PAGE",
            Severity::Warn => "WARN",
            Severity::Info => "INFO",
        }
    }
}

/// What one evaluation of a condition saw.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Clear,
    /// Firing, with the detail line the message shows.
    Firing(String),
    /// The read failed; the reason is a short kind, never server text.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    /// `condition:instance`, e.g. `protection:AAPL.US`, `risk:gap_stats`.
    pub key: String,
    /// The headline, e.g. "POSITION UNPROTECTED".
    pub title: String,
    pub severity: Severity,
    pub verdict: Verdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// A condition must hold this long before it fires (rides out a rolling
    /// deploy); 0 fires at once.
    pub hold_secs: i64,
    pub remind_secs: i64,
    /// Failed reads in a row before "could not check".
    pub unknown_after: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Clear,
    /// Seen firing, waiting out the hold.
    Holding {
        since_ns: i64,
        detail: String,
    },
    Firing {
        since_ns: i64,
        last_notified_ns: i64,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub key: String,
    pub title: String,
    pub severity: Severity,
    pub phase: Phase,
    /// Failed reads in a row, and whether "could not check" has been said.
    pub unknown_streak: u32,
    pub unknown_announced: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Fire { since_ns: i64, detail: String },
    Remind { since_ns: i64, detail: String },
    Resolve { since_ns: i64 },
    CouldNotCheck { reason: String, firing: bool },
    CheckRecovered { firing: bool },
}

impl Entry {
    /// A `check:` entry mid-streak, for render tests.
    #[cfg(test)]
    pub fn unknown_for_test(key: &str, streak: u32) -> Self {
        let mut e = Self::new(&Observation {
            key: key.to_string(),
            title: "COULD NOT CHECK".into(),
            severity: Severity::Warn,
            verdict: Verdict::Unknown("x".into()),
        });
        e.unknown_streak = streak;
        e
    }

    fn new(obs: &Observation) -> Self {
        Self {
            key: obs.key.clone(),
            title: obs.title.clone(),
            severity: obs.severity,
            phase: Phase::Clear,
            unknown_streak: 0,
            unknown_announced: false,
        }
    }

    pub fn is_firing(&self) -> bool {
        matches!(self.phase, Phase::Firing { .. })
    }

    pub fn detail(&self) -> Option<&str> {
        match &self.phase {
            Phase::Firing { detail, .. } | Phase::Holding { detail, .. } => Some(detail),
            Phase::Clear => None,
        }
    }
}

pub fn step(
    prev: Option<Entry>,
    obs: Observation,
    now_ns: i64,
    policy: &Policy,
) -> (Entry, Vec<Effect>) {
    let mut e = prev.unwrap_or_else(|| Entry::new(&obs));
    e.title = obs.title.clone();
    e.severity = obs.severity;
    let mut effects = Vec::new();
    let sec = 1_000_000_000i64;

    match obs.verdict {
        Verdict::Unknown(reason) => {
            e.unknown_streak = e.unknown_streak.saturating_add(1);
            if e.unknown_streak >= policy.unknown_after && !e.unknown_announced {
                e.unknown_announced = true;
                effects.push(Effect::CouldNotCheck {
                    reason,
                    firing: e.is_firing(),
                });
            }
            // A hold does not keep counting on stale data.
            return (e, effects);
        }
        Verdict::Clear => {
            if e.unknown_announced {
                effects.push(Effect::CheckRecovered { firing: false });
            }
            e.unknown_streak = 0;
            e.unknown_announced = false;
            match std::mem::replace(&mut e.phase, Phase::Clear) {
                Phase::Firing { since_ns, .. } => effects.push(Effect::Resolve { since_ns }),
                Phase::Holding { .. } | Phase::Clear => {}
            }
        }
        Verdict::Firing(detail) => {
            let recovered = e.unknown_announced;
            e.unknown_streak = 0;
            e.unknown_announced = false;
            e.phase = match std::mem::replace(&mut e.phase, Phase::Clear) {
                Phase::Clear => {
                    if policy.hold_secs <= 0 {
                        effects.push(Effect::Fire {
                            since_ns: now_ns,
                            detail: detail.clone(),
                        });
                        Phase::Firing {
                            since_ns: now_ns,
                            last_notified_ns: now_ns,
                            detail,
                        }
                    } else {
                        Phase::Holding {
                            since_ns: now_ns,
                            detail,
                        }
                    }
                }
                Phase::Holding { since_ns, .. } => {
                    if now_ns - since_ns >= policy.hold_secs * sec {
                        effects.push(Effect::Fire {
                            since_ns,
                            detail: detail.clone(),
                        });
                        Phase::Firing {
                            since_ns,
                            last_notified_ns: now_ns,
                            detail,
                        }
                    } else {
                        Phase::Holding { since_ns, detail }
                    }
                }
                Phase::Firing {
                    since_ns,
                    last_notified_ns,
                    ..
                } => {
                    if now_ns - last_notified_ns >= policy.remind_secs * sec {
                        effects.push(Effect::Remind {
                            since_ns,
                            detail: detail.clone(),
                        });
                        Phase::Firing {
                            since_ns,
                            last_notified_ns: now_ns,
                            detail,
                        }
                    } else {
                        Phase::Firing {
                            since_ns,
                            last_notified_ns,
                            detail,
                        }
                    }
                }
            };
            if recovered {
                // Said after the transition so the message can say what is
                // true now.
                effects.insert(0, Effect::CheckRecovered { firing: true });
            }
        }
    }
    (e, effects)
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    fn obs(v: Verdict) -> Observation {
        Observation {
            key: "risk:gap_stats".into(),
            title: "RISK CHECKS DEGRADED".into(),
            severity: Severity::Page,
            verdict: v,
        }
    }
    fn firing() -> Verdict {
        Verdict::Firing("gap_stats".into())
    }
    const P0: Policy = Policy {
        hold_secs: 0,
        remind_secs: 3600,
        unknown_after: 3,
    };

    #[test]
    fn fires_once_reminds_on_the_interval_and_resolves_with_its_duration() {
        let (e, fx) = step(None, obs(firing()), 10 * S, &P0);
        assert_eq!(
            fx,
            [Effect::Fire {
                since_ns: 10 * S,
                detail: "gap_stats".into()
            }]
        );
        assert!(e.is_firing());
        // Still firing, inside the reminder interval: silence.
        let (e, fx) = step(Some(e), obs(firing()), 20 * S, &P0);
        assert!(fx.is_empty());
        // Past the interval: one reminder, then silence again.
        let (e, fx) = step(Some(e), obs(firing()), 3620 * S, &P0);
        assert_eq!(
            fx,
            [Effect::Remind {
                since_ns: 10 * S,
                detail: "gap_stats".into()
            }]
        );
        let (e, fx) = step(Some(e), obs(firing()), 3630 * S, &P0);
        assert!(fx.is_empty());
        // Cleared: one resolve carrying the original start.
        let (e, fx) = step(Some(e), obs(Verdict::Clear), 4000 * S, &P0);
        assert_eq!(fx, [Effect::Resolve { since_ns: 10 * S }]);
        assert_eq!(e.phase, Phase::Clear);
        // Clear again says nothing.
        let (_, fx) = step(Some(e), obs(Verdict::Clear), 4010 * S, &P0);
        assert!(fx.is_empty());
    }

    #[test]
    fn a_hold_rides_out_a_blip_and_fires_from_when_it_began() {
        let p = Policy {
            hold_secs: 120,
            ..P0
        };
        let (e, fx) = step(None, obs(firing()), 0, &p);
        assert!(fx.is_empty() && !e.is_firing());
        // Cleared inside the hold: nothing was ever said.
        let (e, fx) = step(Some(e), obs(Verdict::Clear), 60 * S, &p);
        assert!(fx.is_empty() && e.phase == Phase::Clear);
        // Held the whole way: fires, dated from the first sighting.
        let (e, _) = step(Some(e), obs(firing()), 100 * S, &p);
        let (e, fx) = step(Some(e), obs(firing()), 160 * S, &p);
        assert!(fx.is_empty(), "60 s in, hold is 120 s");
        let (e, fx) = step(Some(e), obs(firing()), 221 * S, &p);
        assert_eq!(
            fx,
            [Effect::Fire {
                since_ns: 100 * S,
                detail: "gap_stats".into()
            }]
        );
        assert!(e.is_firing());
    }

    #[test]
    fn a_failing_read_is_said_once_after_the_streak_and_resolves_nothing() {
        let (e, _) = step(None, obs(firing()), 0, &P0);
        let unk = || obs(Verdict::Unknown("HTTP 503".into()));
        let (e, fx) = step(Some(e), unk(), 30 * S, &P0);
        assert!(fx.is_empty());
        let (e, fx) = step(Some(e), unk(), 60 * S, &P0);
        assert!(fx.is_empty());
        let (e, fx) = step(Some(e), unk(), 90 * S, &P0);
        assert_eq!(
            fx,
            [Effect::CouldNotCheck {
                reason: "HTTP 503".into(),
                firing: true
            }]
        );
        assert!(e.is_firing(), "unknown never resolves a firing alert");
        // A fourth failure does not repeat it; nor does a reminder fire on
        // stale data, however long it lasts.
        let (e, fx) = step(Some(e), unk(), 9000 * S, &P0);
        assert!(fx.is_empty());
        // The read recovers and the condition is clear: recovered, then
        // resolved.
        let (e, fx) = step(Some(e), obs(Verdict::Clear), 9030 * S, &P0);
        assert_eq!(
            fx,
            [
                Effect::CheckRecovered { firing: false },
                Effect::Resolve { since_ns: 0 }
            ]
        );
        assert_eq!(e.unknown_streak, 0);
    }

    #[test]
    fn a_read_that_recovers_into_a_firing_condition_says_both_in_order() {
        let unk = || obs(Verdict::Unknown("timeout".into()));
        let (e, _) = step(None, unk(), 0, &P0);
        let (e, _) = step(Some(e), unk(), 30 * S, &P0);
        let (e, fx) = step(Some(e), unk(), 60 * S, &P0);
        assert_eq!(
            fx,
            [Effect::CouldNotCheck {
                reason: "timeout".into(),
                firing: false
            }]
        );
        let (e, fx) = step(Some(e), obs(firing()), 90 * S, &P0);
        assert_eq!(
            fx,
            [
                Effect::CheckRecovered { firing: true },
                Effect::Fire {
                    since_ns: 90 * S,
                    detail: "gap_stats".into()
                }
            ]
        );
        assert!(e.is_firing());
    }

    #[test]
    fn the_detail_follows_the_latest_observation() {
        let (e, _) = step(None, obs(firing()), 0, &P0);
        let (e, _) = step(
            Some(e),
            obs(Verdict::Firing("gap_stats_stale".into())),
            S,
            &P0,
        );
        assert_eq!(e.detail(), Some("gap_stats_stale"));
    }
}
