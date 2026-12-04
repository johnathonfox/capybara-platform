//! Gaps outside regular hours, every `check_mins` (operator 2026-12-02:
//! "can you send me alerts on significant price gaps up or down and check
//! every 15 minutes, deterministic code should be able to handle that";
//! "price change greater than 2%").
//!
//! A gap is a name's last trade against the last regular-session close,
//! in percent. Each check reads every constituent and the index composite;
//! a gap past `pct` (2%) sends one alert, and another each time it reaches a
//! further step of `pct` (4%, 6%, ...), up or down, per close. Pre-market
//! and after-hours read the platform's feed; the overnight session
//! (20:00–04:00 ET) reads Alpaca's overnight feed, whose trading is thin, so
//! an overnight step must hold at the next check too before it alerts
//! (operator: "Yes, with a guard"). In regular hours only the open (09:30–
//! 10:00) is checked; the day's moves are the move rule's.
//!
//! Pure: run.rs hands it readings, it returns the events. No clock or
//! network of its own.

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use chrono_tz::America::New_York;
use context_sources::{DailyBar, Snapshot};
use contracts::watch::{kind, severity, NewWatchEvent};
use rust_decimal::Decimal;

/// The gap rule's settings.
#[derive(Debug, Clone, PartialEq)]
pub struct GapConfig {
    /// A gap this far from the close, in percent, alerts; each further
    /// multiple alerts again (`WATCH_GAP_PCT`, 2).
    pub pct: Decimal,
    /// How often the gaps are checked (`WATCH_GAP_CHECK_MINS`, 15).
    pub check_ns: i64,
    /// A trade older than this is not a price for the check
    /// (`WATCH_GAP_STALE_MINS`, 60).
    pub stale_ns: i64,
    /// Read the overnight session at all (`WATCH_GAP_OVERNIGHT`, true).
    pub overnight: bool,
}

/// When a reading was taken, for the title and the overnight guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    PreMarket,
    Open,
    AfterHours,
    Overnight,
}

impl Window {
    fn title(self) -> &'static str {
        match self {
            Window::PreMarket => "PRE-MARKET",
            Window::Open => "AT THE OPEN",
            Window::AfterHours => "AFTER HOURS",
            Window::Overnight => "OVERNIGHT",
        }
    }
}

/// One name's gap this check.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub symbol: String,
    /// The session whose close is the baseline.
    pub session: NaiveDate,
    /// The gap from that close, in percent.
    pub pct: Decimal,
    pub window: Window,
    /// What the alert's detail says about the price (built by the caller,
    /// who knows the price, the close and the source).
    pub detail: String,
    pub at_ns: i64,
}

#[derive(Debug, Default)]
pub struct GapWatch {
    last_check_ns: Option<i64>,
    /// The highest step alerted, per name, close and direction.
    alerted: HashMap<(String, NaiveDate, bool), u32>,
    /// Each overnight name's step at the previous check, per direction, and
    /// that check's time: the guard.
    seen: HashMap<(String, bool), u32>,
    seen_at_ns: Option<i64>,
}

/// The whole steps of `step` in `|pct|`: 2.1% at 2 is 1, 4.0% is 2.
fn steps(pct: Decimal, step: Decimal) -> u32 {
    if step <= Decimal::ZERO {
        return 0;
    }
    use rust_decimal::prelude::ToPrimitive;
    (pct.abs() / step).floor().to_u32().unwrap_or(0)
}

impl GapWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a check is due at `now_ns`.
    pub fn due(&self, now_ns: i64, cfg: &GapConfig) -> bool {
        self.last_check_ns
            .is_none_or(|t| now_ns - t >= cfg.check_ns)
    }

    /// Judge one check's readings; returns the alerts. Marks the check done.
    pub fn check(
        &mut self,
        now_ns: i64,
        readings: &[Reading],
        cfg: &GapConfig,
    ) -> Vec<NewWatchEvent> {
        self.last_check_ns = Some(now_ns);
        // The guard only trusts the previous check if it was the one just
        // before this (a gap in checks, a restart: start over).
        let prev_valid = self
            .seen_at_ns
            .is_some_and(|t| now_ns - t <= cfg.check_ns * 2);
        let prev = std::mem::take(&mut self.seen);
        let mut out = Vec::new();
        for r in readings {
            let down = r.pct.is_sign_negative();
            let now_steps = steps(r.pct, cfg.pct);
            let confirmed = if r.window == Window::Overnight {
                self.seen.insert((r.symbol.clone(), down), now_steps);
                let before = if prev_valid {
                    prev.get(&(r.symbol.clone(), down)).copied().unwrap_or(0)
                } else {
                    0
                };
                now_steps.min(before)
            } else {
                now_steps
            };
            if confirmed == 0 {
                continue;
            }
            let key = (r.symbol.clone(), r.session, down);
            let done = self.alerted.get(&key).copied().unwrap_or(0);
            if confirmed <= done {
                continue;
            }
            self.alerted.insert(key, confirmed);
            let dir = if down { "down" } else { "up" };
            let sev = if down && confirmed >= 2 {
                severity::PAGE
            } else {
                severity::WARN
            };
            out.push(NewWatchEvent {
                dedupe_key: format!("gap:{}:{}:{dir}:{confirmed}", r.symbol, r.session),
                kind: kind::GAP.into(),
                symbol: r.symbol.clone(),
                severity: sev.into(),
                title: format!(
                    "{} GAP {} {}% {}",
                    r.symbol,
                    dir.to_uppercase(),
                    r.pct.abs().round_dp(1),
                    r.window.title()
                ),
                detail: r.detail.clone(),
                url: None,
                observed_at_ns: r.at_ns,
                notify: true,
            });
        }
        self.seen_at_ns = Some(now_ns);
        // Closes more than a week old will not be read again.
        if let Some(newest) = readings.iter().map(|r| r.session).max() {
            self.alerted
                .retain(|(_, s, _), _| (newest - *s).num_days() <= 7);
        }
        out
    }
}

/// The baseline: the regular close of `session`. Today's from the
/// platform feed's snapshot (its daily bar is the regular session's: MRVL's
/// 2026-12-02 bar closed at 153.92, the 15:59 minute's close, while its
/// after-hours trades ran to 152.11); an earlier session's from the daily
/// bars. `None` when neither holds that session.
pub fn close_of(
    session: NaiveDate,
    snapshot: Option<&Snapshot>,
    bars: Option<&Vec<DailyBar>>,
) -> Option<Decimal> {
    let from_snapshot = snapshot
        .and_then(|s| s.daily.as_ref())
        .filter(|d| d.session == session)
        .map(|d| d.close);
    from_snapshot.or_else(|| {
        bars.and_then(|b| b.iter().find(|d| d.session == session))
            .map(|d| d.close)
    })
}

/// One check's readings: each constituent with a fresh trade and a known
/// close, then the index composite from them at the index weights (the
/// composite's own coverage rule decides whether there is one). `prices`
/// are the snapshots the price comes from (the overnight feed's overnight,
/// else the platform's); `regular` are the platform feed's, for today's
/// close.
#[allow(clippy::too_many_arguments)]
pub fn readings(
    constituents: &[String],
    weights: &BTreeMap<String, Decimal>,
    prices: &BTreeMap<String, Snapshot>,
    regular: &BTreeMap<String, Snapshot>,
    bars: &BTreeMap<String, Vec<DailyBar>>,
    session: NaiveDate,
    window: Window,
    now_ns: i64,
    stale_ns: i64,
) -> Vec<Reading> {
    let mut out = Vec::new();
    let mut changes: BTreeMap<String, Decimal> = BTreeMap::new();
    let mut latest_ns = 0_i64;
    for sym in constituents {
        let Some(t) = prices.get(sym).and_then(|s| s.last_trade.as_ref()) else {
            continue;
        };
        let at_ns = t.at.timestamp_nanos_opt().unwrap_or(0);
        if now_ns - at_ns > stale_ns {
            continue;
        }
        let Some(close) = close_of(session, regular.get(sym), bars.get(sym)) else {
            continue;
        };
        if close.is_zero() {
            continue;
        }
        let pct = ((t.price - close) / close * Decimal::ONE_HUNDRED).round_dp(2);
        changes.insert(sym.clone(), pct);
        latest_ns = latest_ns.max(at_ns);
        let at = t.at.with_timezone(&New_York).format("%-I:%M %p ET");
        let source = if window == Window::Overnight {
            " on Alpaca's overnight feed, where trading is thin; held at two checks"
        } else {
            ""
        };
        let sign = if pct.is_sign_negative() { "" } else { "+" };
        out.push(Reading {
            symbol: sym.clone(),
            session,
            pct,
            window,
            detail: format!(
                "{} at {at}{source}, against the {session} close of {close} ({sign}{pct}%).",
                t.price.round_dp(2)
            ),
            at_ns,
        });
    }
    if let Some(pct) = crate::composite::live_change_pct(&changes, weights) {
        let pct = pct.round_dp(2);
        let sign = if pct.is_sign_negative() { "" } else { "+" };
        out.push(Reading {
            symbol: crate::composite::SYMBOL.into(),
            session,
            pct,
            window,
            detail: format!(
                "The index's stocks at their weights, {} of {} with a fresh trade: {sign}{pct}% from the {session} close.",
                changes.len(),
                constituents.len()
            ),
            at_ns: latest_ns,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    const MIN: i64 = 60_000_000_000;

    fn cfg() -> GapConfig {
        GapConfig {
            pct: dec!(2),
            check_ns: 15 * MIN,
            stale_ns: 60 * MIN,
            overnight: true,
        }
    }

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn r(sym: &str, pct: Decimal, window: Window) -> Reading {
        Reading {
            symbol: sym.into(),
            session: d("2026-12-02"),
            pct,
            window,
            detail: "detail".into(),
            at_ns: 1,
        }
    }

    #[test]
    fn up_and_down_past_two_percent_alert_and_notify() {
        let mut g = GapWatch::new();
        let ev = g.check(
            0,
            &[
                r("MRVL", dec!(2.3), Window::AfterHours),
                r("NVDA", dec!(-2.04), Window::AfterHours),
                r("AMD", dec!(1.99), Window::AfterHours),
            ],
            &cfg(),
        );
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].title, "MRVL GAP UP 2.3% AFTER HOURS");
        assert_eq!(ev[0].severity, severity::WARN);
        assert!(ev[0].notify);
        assert_eq!(ev[1].title, "NVDA GAP DOWN 2.0% AFTER HOURS");
        assert_eq!(ev[1].dedupe_key, "gap:NVDA:2026-12-02:down:1");
        assert!(ev[1].notify);
    }

    #[test]
    fn once_per_step_then_again_at_the_next_and_down_pages_from_four() {
        let mut g = GapWatch::new();
        let c = cfg();
        assert_eq!(
            g.check(0, &[r("NVDA", dec!(-2.5), Window::AfterHours)], &c)
                .len(),
            1
        );
        assert!(g
            .check(15 * MIN, &[r("NVDA", dec!(-3.9), Window::AfterHours)], &c)
            .is_empty());
        let ev = g.check(30 * MIN, &[r("NVDA", dec!(-4.1), Window::AfterHours)], &c);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].severity, severity::PAGE);
        assert_eq!(ev[0].dedupe_key, "gap:NVDA:2026-12-02:down:2");
        // Back inside 2% and out again: the steps already sent stay sent.
        assert!(g
            .check(45 * MIN, &[r("NVDA", dec!(-1.0), Window::AfterHours)], &c)
            .is_empty());
        assert!(g
            .check(60 * MIN, &[r("NVDA", dec!(-2.2), Window::AfterHours)], &c)
            .is_empty());
        // The other direction is its own count; up never pages.
        let up = g.check(75 * MIN, &[r("NVDA", dec!(4.5), Window::AfterHours)], &c);
        assert_eq!(up[0].severity, severity::WARN);
        assert_eq!(up[0].title, "NVDA GAP UP 4.5% AFTER HOURS");
    }

    #[test]
    fn a_new_close_starts_the_steps_again() {
        let mut g = GapWatch::new();
        let c = cfg();
        assert_eq!(
            g.check(0, &[r("NVDA", dec!(-2.5), Window::AfterHours)], &c)
                .len(),
            1
        );
        let mut next = r("NVDA", dec!(-2.5), Window::PreMarket);
        next.session = d("2026-12-03");
        let ev = g.check(15 * MIN, &[next], &c);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].dedupe_key, "gap:NVDA:2026-12-03:down:1");
    }

    #[test]
    fn overnight_must_hold_across_two_checks() {
        let mut g = GapWatch::new();
        let c = cfg();
        // One stray print: nothing.
        assert!(g
            .check(0, &[r("MRVL", dec!(2.4), Window::Overnight)], &c)
            .is_empty());
        // Held at the next check: one alert, at the step both checks reached.
        let ev = g.check(15 * MIN, &[r("MRVL", dec!(4.2), Window::Overnight)], &c);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].title, "MRVL GAP UP 4.2% OVERNIGHT");
        assert_eq!(ev[0].dedupe_key, "gap:MRVL:2026-12-02:up:1");
        // 4% held too: the second step.
        let ev = g.check(30 * MIN, &[r("MRVL", dec!(4.0), Window::Overnight)], &c);
        assert_eq!(ev[0].dedupe_key, "gap:MRVL:2026-12-02:up:2");
    }

    #[test]
    fn the_overnight_guard_does_not_trust_a_stale_previous_check() {
        let mut g = GapWatch::new();
        let c = cfg();
        assert!(g
            .check(0, &[r("MRVL", dec!(2.4), Window::Overnight)], &c)
            .is_empty());
        // An hour later (a restart, a dropped feed): not "the next check".
        assert!(g
            .check(60 * MIN, &[r("MRVL", dec!(2.4), Window::Overnight)], &c)
            .is_empty());
        assert_eq!(
            g.check(75 * MIN, &[r("MRVL", dec!(2.4), Window::Overnight)], &c)
                .len(),
            1
        );
    }

    #[test]
    fn a_flip_overnight_is_not_confirmation() {
        let mut g = GapWatch::new();
        let c = cfg();
        assert!(g
            .check(0, &[r("MRVL", dec!(2.4), Window::Overnight)], &c)
            .is_empty());
        assert!(g
            .check(15 * MIN, &[r("MRVL", dec!(-2.4), Window::Overnight)], &c)
            .is_empty());
    }

    fn snap(sym: &str, price: Decimal, at_min: i64, daily: Option<(&str, Decimal)>) -> Snapshot {
        use chrono::TimeZone;
        // 2026-12-03T01:00Z is 20:00 ET on 2026-12-02.
        let base = chrono::Utc.with_ymd_and_hms(2026, 12, 3, 1, 0, 0).unwrap();
        Snapshot {
            symbol: sym.into(),
            last_trade: Some(context_sources::TradeFacts {
                price,
                size: dec!(100),
                at: base + chrono::Duration::minutes(at_min),
            }),
            quote: None,
            daily: daily.map(|(day, close)| bar(sym, day, close)),
            prev_daily: None,
        }
    }

    fn bar(sym: &str, day: &str, close: Decimal) -> DailyBar {
        DailyBar {
            symbol: sym.into(),
            session: d(day),
            open: close,
            high: close,
            low: close,
            close,
            volume: dec!(1),
            vwap: None,
            trades: None,
        }
    }

    fn now(min: i64) -> i64 {
        1_796_259_600_000_000_000 + min * MIN
    }

    #[test]
    fn readings_against_todays_close_overnight_from_the_regular_snapshot() {
        let names: Vec<String> = vec!["MRVL".into(), "NVDA".into(), "AMD".into()];
        let weights: BTreeMap<String, Decimal> =
            [("MRVL", dec!(50)), ("NVDA", dec!(40)), ("AMD", dec!(10))]
                .into_iter()
                .map(|(s, w)| (s.to_string(), w))
                .collect();
        // Overnight prices; today's closes from the regular feed.
        let prices: BTreeMap<String, Snapshot> = [
            snap("MRVL", dec!(157.25), 51, None),
            snap("NVDA", dec!(150.42), 30, None),
            snap("AMD", dec!(99), -120, None), // stale: 2 h before now
        ]
        .into_iter()
        .map(|s| (s.symbol.clone(), s))
        .collect();
        let regular: BTreeMap<String, Snapshot> = [
            snap("MRVL", dec!(152.11), -1, Some(("2026-12-02", dec!(153.92)))),
            snap("NVDA", dec!(150.42), -1, Some(("2026-12-02", dec!(151.72)))),
        ]
        .into_iter()
        .map(|s| (s.symbol.clone(), s))
        .collect();
        let rs = readings(
            &names,
            &weights,
            &prices,
            &regular,
            &BTreeMap::new(),
            d("2026-12-02"),
            Window::Overnight,
            now(60),
            60 * MIN,
        );
        assert_eq!(rs.len(), 3, "MRVL, NVDA and the composite; AMD stale");
        assert_eq!(rs[0].pct, dec!(2.16));
        assert_eq!(
            rs[0].detail,
            "157.25 at 8:51 PM ET on Alpaca's overnight feed, where trading is thin; \
             held at two checks, against the 2026-12-02 close of 153.92 (+2.16%)."
        );
        assert_eq!(rs[1].pct, dec!(-0.86));
        // 90% of the weight priced: (50 x 2.16 + 40 x -0.86) / 90.
        assert_eq!(rs[2].symbol, "INDEX");
        assert_eq!(rs[2].pct, dec!(0.82));
    }

    #[test]
    fn an_earlier_close_comes_from_the_daily_bars() {
        let names: Vec<String> = vec!["NVDA".into()];
        let weights: BTreeMap<String, Decimal> = [("NVDA".to_string(), dec!(100))].into();
        let prices: BTreeMap<String, Snapshot> = [(
            "NVDA".to_string(),
            snap("NVDA", dec!(147), 0, Some(("2026-12-02", dec!(151.72)))),
        )]
        .into();
        let bars: BTreeMap<String, Vec<DailyBar>> = [(
            "NVDA".to_string(),
            vec![bar("NVDA", "2026-12-01", dec!(150))],
        )]
        .into();
        let rs = readings(
            &names,
            &weights,
            &prices,
            &prices,
            &bars,
            d("2026-12-01"),
            Window::PreMarket,
            now(0),
            60 * MIN,
        );
        assert_eq!(rs[0].pct, dec!(-2.00));
        // No bar for the close asked: no reading rather than a wrong one.
        let rs = readings(
            &names,
            &weights,
            &prices,
            &prices,
            &bars,
            d("2026-11-30"),
            Window::PreMarket,
            now(0),
            60 * MIN,
        );
        assert!(rs.is_empty());
    }

    #[test]
    fn due_every_check_interval() {
        let mut g = GapWatch::new();
        let c = cfg();
        assert!(g.due(0, &c));
        g.check(0, &[], &c);
        assert!(!g.due(14 * MIN, &c));
        assert!(g.due(15 * MIN, &c));
    }
}
