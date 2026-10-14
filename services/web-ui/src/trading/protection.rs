//! Pure display logic for broker-held stop coverage (gap #1), from
//! `GET /positions/protection`.
//!
//! The one distinction that matters: a position that ASKED for a stop and
//! has none is an alarm; a manual position that never asked is normal and
//! reads "No stop". Unknown, loading and unavailable are never green.

use std::collections::BTreeMap;

use crate::api::{PositionProtectionResponse, PositionProtectionView};
use crate::components::ui::Tone;

#[derive(Debug, Clone, PartialEq)]
pub enum ProtectionFetch {
    Loading,
    Unavailable,
    Ready {
        by_id: BTreeMap<String, PositionProtectionView>,
        checked_at_ns: i64,
        unchecked: Vec<crate::api::UncheckedView>,
        /// The answer may predate the latest order event.
        stale: bool,
    },
}

impl ProtectionFetch {
    /// The same answer, marked stale when `stale` (a re-read is in flight).
    pub fn marked_stale(self, stale: bool) -> Self {
        match self {
            ProtectionFetch::Ready {
                by_id,
                checked_at_ns,
                unchecked,
                stale: was,
            } => ProtectionFetch::Ready {
                by_id,
                checked_at_ns,
                unchecked,
                stale: was || stale,
            },
            other => other,
        }
    }

    pub fn from_result<E>(r: Option<&Result<PositionProtectionResponse, E>>) -> Self {
        match r {
            None => ProtectionFetch::Loading,
            Some(Err(_)) => ProtectionFetch::Unavailable,
            Some(Ok(resp)) => ProtectionFetch::Ready {
                by_id: resp
                    .positions
                    .iter()
                    .map(|p| (p.instrument_id.clone(), p.clone()))
                    .collect(),
                checked_at_ns: resp.checked_at_ns,
                unchecked: resp.unchecked.clone(),
                stale: resp.stale,
            },
        }
    }
}

fn qty(s: &str) -> Option<rust_decimal::Decimal> {
    rust_decimal::Decimal::from_str_exact(s.trim()).ok()
}

/// The Stop cell: `(label, tone, title)`. `broker_qty` is the row's own
/// broker quantity: an answer for a different quantity is out of date (a
/// fill moves positions without a broker mutation), and is never green.
pub fn stop_cell(
    fetch: &ProtectionFetch,
    instrument_id: &str,
    broker_qty: Option<&str>,
) -> (String, Tone, String) {
    let row_qty = broker_qty.and_then(qty).filter(|q| !q.is_zero());
    let (by_id, stale) = match fetch {
        ProtectionFetch::Loading => return ("Checking…".into(), Tone::Neutral, String::new()),
        ProtectionFetch::Unavailable => {
            return (
                "unavailable".into(),
                Tone::Warn,
                "Stop coverage could not be read. This is unknown, not unprotected or safe.".into(),
            )
        }
        ProtectionFetch::Ready { by_id, stale, .. } => (by_id, *stale),
    };
    let Some(p) = by_id.get(instrument_id) else {
        return match row_qty {
            Some(_) => (
                "Not yet checked".into(),
                Tone::Warn,
                "This position was not in the last stop check; it is re-checked shortly.".into(),
            ),
            None => ("—".into(), Tone::Neutral, "Not a broker position".into()),
        };
    };
    let moved = row_qty.is_some_and(|r| qty(&p.qty) != Some(r));
    let requested = p.requested.as_ref();
    let bot = requested.is_some_and(|r| r.by == "bot");
    match p.status.as_str() {
        "protected" if stale || moved => (
            "Re-checking…".into(),
            Tone::Warn,
            "The position or its orders changed since the last check; coverage is being re-read."
                .into(),
        ),
        "protected" => {
            let label = match p.stops.as_slice() {
                [one] => one
                    .stop_price
                    .as_deref()
                    .map(|px| format!("Stop {px}"))
                    .unwrap_or_else(|| "1 stop".into()),
                many => format!("{} stops", many.len()),
            };
            (
                label,
                Tone::Good,
                "Covered by live broker-held stop(s)".into(),
            )
        }
        "unprotected" | "partial" if p.alarm => {
            let word = if p.status == "partial" {
                "PARTIAL"
            } else {
                "UNPROTECTED"
            };
            if bot {
                (
                    format!("{word} · BOT"),
                    Tone::Alarm,
                    format!(
                        "A bot entry asked for a broker-held stop and the broker is not holding enough of one ({} uncovered).",
                        p.uncovered_qty.clone().unwrap_or_default()
                    ),
                )
            } else {
                (
                    if p.status == "partial" { "PARTIAL · requested".into() } else { "NO STOP · requested".into() },
                    Tone::Bad,
                    "A manual order on this side asked for a stop, and the broker is not holding enough of one.".into(),
                )
            }
        }
        "unprotected" => (
            "No stop".into(),
            Tone::Neutral,
            "No platform order on this side asked for a stop — normal for a manual position."
                .into(),
        ),
        "partial" => (
            "Partial stop".into(),
            Tone::Warn,
            "Stops cover part of the position.".into(),
        ),
        "pending" => (
            "Stop pending · entry working".into(),
            Tone::Warn,
            "The entry is still filling; its stop is placed when it settles.".into(),
        ),
        "arming" => (
            "Arming…".into(),
            Tone::Warn,
            "The entry just settled; its stop is being placed.".into(),
        ),
        _ => (
            "?".into(),
            Tone::Warn,
            p.reason
                .clone()
                .unwrap_or_else(|| "Coverage unknown".into()),
        ),
    }
}

pub fn alarms(resp: &PositionProtectionResponse) -> Vec<&PositionProtectionView> {
    resp.positions.iter().filter(|p| p.alarm).collect()
}

/// The Trading nav badge: the alarm count, or `?` on a failed read or any
/// unknown row. Nothing for zero alarms, nor on a disarmed host (where the
/// route does not exist).
pub fn nav_badge<E>(
    r: Option<&Result<PositionProtectionResponse, E>>,
    submit_enabled: Option<bool>,
) -> Option<(String, Tone, String)> {
    if submit_enabled == Some(false) {
        return None;
    }
    match r {
        None => None,
        Some(Err(_)) => Some((
            "?".into(),
            Tone::Warn,
            "Could not check broker-held stops (account-wide)".into(),
        )),
        Some(Ok(resp)) => {
            let n = alarms(resp).len();
            if n > 0 {
                Some((
                    n.to_string(),
                    Tone::Alarm,
                    format!(
                        "{n} position(s), account-wide, without the broker-held stop they asked for"
                    ),
                ))
            } else if resp.positions.iter().any(|p| p.status == "unknown") {
                Some((
                    "?".into(),
                    Tone::Warn,
                    "Some positions' stops could not be checked (account-wide)".into(),
                ))
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{RequestedStopView, StopOrderView};

    fn view(status: &str, alarm: bool, by: Option<&str>, stops: usize) -> PositionProtectionView {
        PositionProtectionView {
            instrument_id: "BTC-USD.X".into(),
            qty: "1".into(),
            status: status.into(),
            covered_qty: Some("0".into()),
            uncovered_qty: Some("1".into()),
            stops: (0..stops)
                .map(|_| StopOrderView {
                    id: None,
                    stop_price: Some("114.15".into()),
                    qty: "1".into(),
                    order_type: "stop".into(),
                    status: Some("held".into()),
                })
                .collect(),
            requested: by.map(|b| RequestedStopView {
                by: b.into(),
                strategy_ids: vec![],
                stop_px: None,
                requested_qty: "1".into(),
                pending: false,
            }),
            alarm,
            reason: None,
        }
    }

    fn ready(v: PositionProtectionView) -> ProtectionFetch {
        ProtectionFetch::from_result::<()>(Some(&Ok(PositionProtectionResponse {
            checked_at_ns: 1,
            stale: false,
            tolerance_pct: "1".into(),
            unchecked: vec![],
            positions: vec![v],
        })))
    }

    #[test]
    fn every_case_has_its_label_and_tone() {
        let cell = |v| stop_cell(&ready(v), "BTC-USD.X", Some("1"));
        assert_eq!(cell(view("protected", false, None, 1)).0, "Stop 114.15");
        assert_eq!(cell(view("protected", false, None, 2)).0, "2 stops");
        assert_eq!(
            cell(view("unprotected", true, Some("bot"), 0)),
            (
                "UNPROTECTED · BOT".to_string(),
                Tone::Alarm,
                cell(view("unprotected", true, Some("bot"), 0)).2
            )
        );
        assert_eq!(
            cell(view("partial", true, Some("bot"), 0)).0,
            "PARTIAL · BOT"
        );
        assert_eq!(
            cell(view("unprotected", true, Some("manual"), 0)).0,
            "NO STOP · requested"
        );
        assert_eq!(cell(view("unprotected", false, None, 0)).0, "No stop");
        assert_eq!(cell(view("partial", false, None, 0)).1, Tone::Warn);
        assert_eq!(
            cell(view("pending", false, Some("bot"), 0)).0,
            "Stop pending · entry working"
        );
        assert_eq!(cell(view("arming", false, Some("bot"), 0)).0, "Arming…");
        assert_eq!(cell(view("unknown", false, Some("bot"), 0)).0, "?");
    }

    /// The whole point: a bot that asked and lost its stop never looks like a
    /// manual position that never asked.
    #[test]
    fn a_bot_alarm_never_shares_a_tone_or_label_with_no_stop() {
        let alarm = stop_cell(
            &ready(view("unprotected", true, Some("bot"), 0)),
            "BTC-USD.X",
            Some("1"),
        );
        let normal = stop_cell(
            &ready(view("unprotected", false, None, 0)),
            "BTC-USD.X",
            Some("1"),
        );
        assert_ne!(alarm.0, normal.0);
        assert_ne!(alarm.1, normal.1);
    }

    #[test]
    fn unknown_loading_and_unavailable_are_never_green() {
        for f in [
            ProtectionFetch::Loading,
            ProtectionFetch::Unavailable,
            ready(view("unknown", false, None, 0)),
        ] {
            assert_ne!(stop_cell(&f, "BTC-USD.X", Some("1")).1, Tone::Good, "{f:?}");
        }
        assert_eq!(
            stop_cell(&ready(view("protected", false, None, 1)), "OTHER", None).0,
            "—"
        );
    }

    /// A fill after the pass: the answer is for another quantity, or the
    /// position is missing from it. Never green, never "not a position".
    #[test]
    fn an_answer_older_than_the_row_is_never_green() {
        let f = ready(view("protected", false, None, 1));
        assert_eq!(stop_cell(&f, "BTC-USD.X", Some("1.000")).1, Tone::Good);
        let moved = stop_cell(&f, "BTC-USD.X", Some("2"));
        assert_eq!((moved.0.as_str(), moved.1), ("Re-checking…", Tone::Warn));
        let missing = stop_cell(&f, "ETH-USD.X", Some("3"));
        assert_eq!(
            (missing.0.as_str(), missing.1),
            ("Not yet checked", Tone::Warn)
        );
        let stale = match f {
            ProtectionFetch::Ready {
                by_id,
                checked_at_ns,
                unchecked,
                ..
            } => ProtectionFetch::Ready {
                by_id,
                checked_at_ns,
                unchecked,
                stale: true,
            },
            other => other,
        };
        assert_eq!(stop_cell(&stale, "BTC-USD.X", Some("1")).1, Tone::Warn);
        // An alarm stays an alarm, stale or not.
        let alarm = ready(view("unprotected", true, Some("bot"), 0));
        assert_eq!(stop_cell(&alarm, "BTC-USD.X", Some("2")).1, Tone::Alarm);
    }

    #[test]
    fn the_nav_badge_counts_alarms_and_says_when_it_cannot_tell() {
        let resp = |v| PositionProtectionResponse {
            checked_at_ns: 1,
            stale: false,
            tolerance_pct: "1".into(),
            unchecked: vec![],
            positions: vec![v],
        };
        assert_eq!(
            nav_badge::<()>(
                Some(&Ok(resp(view("unprotected", true, Some("bot"), 0)))),
                Some(true)
            )
            .unwrap()
            .0,
            "1"
        );
        assert_eq!(
            nav_badge::<()>(Some(&Ok(resp(view("unknown", false, None, 0)))), Some(true))
                .unwrap()
                .0,
            "?"
        );
        assert_eq!(
            nav_badge::<()>(
                Some(&Ok(resp(view("protected", false, None, 1)))),
                Some(true)
            ),
            None
        );
        assert_eq!(
            nav_badge::<&str>(Some(&Err("x")), Some(true)).unwrap().0,
            "?"
        );
        assert_eq!(
            nav_badge::<&str>(Some(&Err("404")), Some(false)),
            None,
            "disarmed: no route"
        );
    }

    #[test]
    fn a_response_decodes() {
        let r: PositionProtectionResponse = serde_json::from_str(
            r#"{"scope":"account","checked_at_ns":1,"tolerance_pct":"1","unchecked":[{"broker_symbol":"XYZ","qty":"3","reason":"r"}],
               "positions":[{"instrument_id":"BTC-USD.X","qty":"0.00022948","status":"unprotected","covered_qty":"0",
                 "uncovered_qty":"0.00022948","stops":[],"requested":{"by":"bot","strategy_ids":["mom-1"],"stop_px":"60000",
                 "requested_qty":"0.00022948","pending":false},"alarm":true,"reason":null}]}"#,
        )
        .unwrap();
        assert!(r.positions[0].alarm);
        assert_eq!(r.unchecked[0].broker_symbol, "XYZ");
    }
}
