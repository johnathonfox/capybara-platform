//! The detector, pure: each tick hands it one price per name, with the name's
//! reference facts and the clock, and it returns the events to post. No
//! network and no clock of its own, so every rule is a unit test.
//!
//! The rules (DECISIONS 44):
//! - **move**: the last price against the oldest sample inside the window,
//!   in ATRs. Down past the threshold warns (pages at `severe_mult` times
//!   it) and notifies; up is recorded on the board and never notifies. One
//!   report per name and direction per cooldown.
//! - **gap**: the day's first pre-market trade, and the first regular-hours
//!   trade before 10:00 ET, against the last completed close, in ATRs. Each
//!   is judged once a day; down notifies.
//! - **volume**: in regular hours, the day's volume against its 20-session
//!   average paced by how much of the session has passed. Once a day, on the
//!   board, never notifies (a heavy down day is already a move).
//!
//! Samples are kept per name for the current New York day only, so a
//! restart or a new day starts the window empty: the first report after
//! either can come no sooner than prices move inside the new window.

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::NaiveDate;
use contracts::watch::{kind, severity, NewWatchEvent};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::config::Thresholds;

/// The session phase, as core-api names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    PreMarket,
    Regular,
    AfterHours,
    Closed,
}

impl Phase {
    pub fn from_token(s: &str) -> Phase {
        match s {
            "pre_market" => Phase::PreMarket,
            "regular" => Phase::Regular,
            "after_hours" => Phase::AfterHours,
            _ => Phase::Closed,
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            Phase::PreMarket => "pre_market",
            Phase::Regular => "regular",
            Phase::AfterHours => "after_hours",
            Phase::Closed => "closed",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Phase::PreMarket => "pre-market",
            Phase::Regular => "regular hours",
            Phase::AfterHours => "after hours",
            Phase::Closed => "closed",
        }
    }
}

/// A name's reference facts, from completed daily bars only (never today's
/// partial bar).
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    pub atr: Decimal,
    /// The last completed session's close.
    pub ref_close: Decimal,
    pub avg_volume20: Option<Decimal>,
}

/// One name's price this tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    pub symbol: String,
    pub price: Decimal,
    /// The trade's own time, Unix ns.
    pub at_ns: i64,
    /// The trade's New York date and minutes after midnight.
    pub at_date: NaiveDate,
    pub at_minute: u32,
    /// Today's volume, when the vendor's daily bar is today's.
    pub day_volume: Option<Decimal>,
}

/// What the clock says this tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    pub now_ns: i64,
    pub today: NaiveDate,
    pub phase: Phase,
    /// The share of the regular session passed, 0..=1.
    pub session_elapsed: Decimal,
}

#[derive(Debug, Default)]
pub struct Detector {
    day: Option<NaiveDate>,
    samples: HashMap<String, VecDeque<(i64, Decimal)>>,
    last_fired: HashMap<String, i64>,
    judged: HashSet<String>,
}

/// What a tick produced for one name: its events, and the board's figures.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observed {
    pub events: Vec<NewWatchEvent>,
    pub move_window_atr: Option<Decimal>,
    pub rel_volume: Option<Decimal>,
}

const OPEN_MINUTE: u32 = 9 * 60 + 30;
const OPEN_GAP_UNTIL: u32 = 10 * 60;
const PRE_MARKET_MINUTE: u32 = 4 * 60;

fn pct(from: Decimal, to: Decimal) -> Decimal {
    if from.is_zero() {
        return Decimal::ZERO;
    }
    ((to - from) / from * dec!(100)).round_dp(2)
}

fn signed(d: Decimal) -> String {
    if d.is_sign_negative() {
        format!("{d}")
    } else {
        format!("+{d}")
    }
}

impl Detector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Judge one name's tick. `reference` is `None` until its daily bars have
    /// been read; then only the sample is kept.
    pub fn observe(
        &mut self,
        tick: &Tick,
        reference: Option<&Reference>,
        is_index: bool,
        clock: &Clock,
        th: &Thresholds,
    ) -> Observed {
        if self.day != Some(clock.today) {
            self.day = Some(clock.today);
            self.samples.clear();
            self.judged.clear();
        }
        let mut out = Observed::default();
        // A trade from another day is a price, not a move: the board shows
        // it, the detector does not judge it.
        let today_trade = tick.at_date == clock.today;
        if today_trade {
            let q = self.samples.entry(tick.symbol.clone()).or_default();
            if q.back().map(|(t, _)| *t) != Some(tick.at_ns) {
                q.push_back((tick.at_ns, tick.price));
            }
            while q
                .front()
                .is_some_and(|(t, _)| *t < clock.now_ns - th.window_ns)
            {
                q.pop_front();
            }
        }
        let Some(r) = reference.filter(|r| r.atr > Decimal::ZERO) else {
            return out;
        };
        let judging = today_trade && clock.phase != Phase::Closed;

        // Move.
        if let Some(&(_, oldest)) = self.samples.get(&tick.symbol).and_then(|q| q.front()) {
            if today_trade {
                let moved = ((tick.price - oldest) / r.atr).round_dp(2);
                out.move_window_atr = Some(moved);
                let thr = if is_index {
                    th.index_move_atr
                } else {
                    th.move_atr
                };
                if judging && moved.abs() >= thr {
                    let down = moved.is_sign_negative();
                    let dir = if down { "down" } else { "up" };
                    let cool = format!("move:{}:{dir}", tick.symbol);
                    let cooled = self
                        .last_fired
                        .get(&cool)
                        .is_none_or(|t| clock.now_ns - *t >= th.cooldown_ns);
                    if cooled {
                        self.last_fired.insert(cool, clock.now_ns);
                        let sev = match (down, moved.abs() >= thr * th.severe_mult) {
                            (true, true) => severity::PAGE,
                            (true, false) => severity::WARN,
                            (false, _) => severity::INFO,
                        };
                        let mins = th.window_ns / 60_000_000_000;
                        out.events.push(NewWatchEvent {
                            dedupe_key: format!(
                                "move:{}:{dir}:{}",
                                tick.symbol,
                                clock.now_ns / 60_000_000_000
                            ),
                            kind: kind::MOVE.into(),
                            symbol: tick.symbol.clone(),
                            severity: sev.into(),
                            title: format!(
                                "{} {} {} ATR IN {mins} MIN",
                                tick.symbol,
                                dir.to_uppercase(),
                                moved.abs().normalize()
                            ),
                            detail: format!(
                                "{} to {} ({}%) in {mins} min, {}. ATR {}. {}% on the day (last close {}).",
                                oldest,
                                tick.price,
                                signed(pct(oldest, tick.price)),
                                clock.phase.label(),
                                r.atr.round_dp(2),
                                signed(pct(r.ref_close, tick.price)),
                                r.ref_close
                            ),
                            url: None,
                            observed_at_ns: tick.at_ns,
                            notify: down,
                        });
                    }
                }
            }
        }

        // Gaps: the day's first pre-market trade, and the first regular one
        // before 10:00.
        let gap_slot = match clock.phase {
            Phase::PreMarket if tick.at_minute >= PRE_MARKET_MINUTE => Some("pre"),
            Phase::Regular if (OPEN_MINUTE..OPEN_GAP_UNTIL).contains(&tick.at_minute) => {
                Some("open")
            }
            _ => None,
        };
        if let (true, Some(slot)) = (judging, gap_slot) {
            let key = format!("gap:{}:{}:{slot}", tick.symbol, clock.today);
            if self.judged.insert(key.clone()) {
                let gap = ((tick.price - r.ref_close) / r.atr).round_dp(2);
                if gap.abs() >= th.gap_atr {
                    let down = gap.is_sign_negative();
                    let sev = match (down, gap.abs() >= th.gap_atr * th.severe_mult) {
                        (true, true) => severity::PAGE,
                        (true, false) => severity::WARN,
                        (false, _) => severity::INFO,
                    };
                    let when = if slot == "pre" {
                        "PRE-MARKET"
                    } else {
                        "AT THE OPEN"
                    };
                    out.events.push(NewWatchEvent {
                        dedupe_key: key,
                        kind: kind::GAP.into(),
                        symbol: tick.symbol.clone(),
                        severity: sev.into(),
                        title: format!(
                            "{} GAP {} {} ATR {when}",
                            tick.symbol,
                            if down { "DOWN" } else { "UP" },
                            gap.abs().normalize()
                        ),
                        detail: format!(
                            "{} against last close {} ({}%). ATR {}.",
                            tick.price,
                            r.ref_close,
                            signed(pct(r.ref_close, tick.price)),
                            r.atr.round_dp(2)
                        ),
                        url: None,
                        observed_at_ns: tick.at_ns,
                        notify: down,
                    });
                }
            }
        }

        // Volume, paced.
        if let (Some(vol), Some(avg)) = (tick.day_volume, r.avg_volume20) {
            let elapsed = clock.session_elapsed;
            let in_session = matches!(clock.phase, Phase::Regular | Phase::AfterHours);
            if in_session && elapsed >= dec!(0.1) && avg > Decimal::ZERO {
                let rel = (vol / (avg * elapsed.min(Decimal::ONE))).round_dp(2);
                out.rel_volume = Some(rel);
                if clock.phase == Phase::Regular && rel >= th.volume_x {
                    let key = format!("volume:{}:{}", tick.symbol, clock.today);
                    if self.judged.insert(key.clone()) {
                        out.events.push(NewWatchEvent {
                            dedupe_key: key,
                            kind: kind::VOLUME.into(),
                            symbol: tick.symbol.clone(),
                            severity: severity::INFO.into(),
                            title: format!("{} VOLUME {rel}x ITS PACE", tick.symbol),
                            detail: format!(
                                "{vol} shares with {}% of the session gone; 20-session average {}. {}% on the day.",
                                (elapsed * dec!(100)).round_dp(0),
                                avg.round_dp(0),
                                signed(pct(r.ref_close, tick.price))
                            ),
                            url: None,
                            observed_at_ns: tick.at_ns,
                            notify: false,
                        });
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000_000_000;

    fn th() -> Thresholds {
        Thresholds {
            move_atr: dec!(1.5),
            index_move_atr: dec!(1.0),
            window_ns: 30 * MIN,
            gap_atr: dec!(1.5),
            severe_mult: dec!(2),
            volume_x: dec!(3),
            cooldown_ns: 60 * MIN,
        }
    }

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
    }

    fn r() -> Reference {
        Reference {
            atr: dec!(2),
            ref_close: dec!(100),
            avg_volume20: Some(dec!(1000000)),
        }
    }

    /// A tick at `minute` after midnight New York (the clock's own time is
    /// the trade's).
    fn at(minute: u32, price: Decimal, phase: Phase) -> (Tick, Clock) {
        let ns = minute as i64 * MIN;
        (
            Tick {
                symbol: "NVDA".into(),
                price,
                at_ns: ns,
                at_date: day(),
                at_minute: minute,
                day_volume: None,
            },
            Clock {
                now_ns: ns,
                today: day(),
                phase,
                session_elapsed: Decimal::ZERO,
            },
        )
    }

    fn run(d: &mut Detector, minute: u32, price: Decimal, phase: Phase) -> Observed {
        let (t, c) = at(minute, price, phase);
        d.observe(&t, Some(&r()), false, &c, &th())
    }

    const NOON: u32 = 12 * 60;

    #[test]
    fn a_fall_of_the_threshold_inside_the_window_warns_and_notifies_once() {
        let mut d = Detector::new();
        assert!(run(&mut d, NOON, dec!(100), Phase::Regular)
            .events
            .is_empty());
        let o = run(&mut d, NOON + 10, dec!(97.2), Phase::Regular);
        assert_eq!(o.move_window_atr, Some(dec!(-1.4)));
        assert!(o.events.is_empty(), "1.4 ATR is under 1.5");
        let o = run(&mut d, NOON + 20, dec!(97), Phase::Regular);
        assert_eq!(o.events.len(), 1);
        let e = &o.events[0];
        assert_eq!(e.kind, "move");
        assert_eq!(e.severity, "warn");
        assert!(e.notify);
        assert_eq!(e.title, "NVDA DOWN 1.5 ATR IN 30 MIN");
        assert!(e
            .detail
            .starts_with("100 to 97 (-3.00%) in 30 min, regular hours."));
        // Still down, inside the cooldown: no second report.
        assert!(run(&mut d, NOON + 22, dec!(96), Phase::Regular)
            .events
            .is_empty());
    }

    #[test]
    fn a_fall_of_twice_the_threshold_pages() {
        let mut d = Detector::new();
        run(&mut d, NOON, dec!(100), Phase::Regular);
        let o = run(&mut d, NOON + 5, dec!(94), Phase::Regular);
        assert_eq!(o.events[0].severity, "page");
    }

    #[test]
    fn a_rise_is_recorded_and_never_notifies() {
        let mut d = Detector::new();
        run(&mut d, NOON, dec!(100), Phase::Regular);
        let o = run(&mut d, NOON + 5, dec!(104), Phase::Regular);
        assert_eq!(o.events[0].severity, "info");
        assert!(!o.events[0].notify);
    }

    #[test]
    fn the_window_forgets_old_samples() {
        let mut d = Detector::new();
        run(&mut d, NOON, dec!(100), Phase::Regular);
        run(&mut d, NOON + 20, dec!(98), Phase::Regular);
        // 35 minutes after the first sample: it has left the window, so the
        // move is measured from 98.
        let o = run(&mut d, NOON + 35, dec!(97.5), Phase::Regular);
        assert_eq!(o.move_window_atr, Some(dec!(-0.25)));
        assert!(o.events.is_empty());
    }

    #[test]
    fn the_index_has_its_own_threshold() {
        let mut d = Detector::new();
        let (mut t, c) = at(NOON, dec!(100), Phase::Regular);
        t.symbol = "INDEX".into();
        d.observe(&t, Some(&r()), true, &c, &th());
        let (mut t, c) = at(NOON + 5, dec!(98), Phase::Regular);
        t.symbol = "INDEX".into();
        let o = d.observe(&t, Some(&r()), true, &c, &th());
        assert_eq!(o.events.len(), 1, "1.0 ATR is the index's threshold");
    }

    #[test]
    fn nothing_is_judged_while_closed_or_on_another_days_trade() {
        let mut d = Detector::new();
        run(&mut d, NOON, dec!(100), Phase::Closed);
        assert!(run(&mut d, NOON + 5, dec!(90), Phase::Closed)
            .events
            .is_empty());
        let mut d = Detector::new();
        let (mut t, c) = at(NOON, dec!(90), Phase::Regular);
        t.at_date = day().pred_opt().unwrap();
        let o = d.observe(&t, Some(&r()), false, &c, &th());
        assert!(o.events.is_empty());
        assert_eq!(o.move_window_atr, None);
    }

    #[test]
    fn a_premarket_gap_down_is_judged_once_and_the_open_again() {
        let mut d = Detector::new();
        let o = run(&mut d, 4 * 60 + 2, dec!(96), Phase::PreMarket);
        assert_eq!(o.events.len(), 1);
        let e = &o.events[0];
        assert_eq!(e.kind, "gap");
        assert_eq!(e.title, "NVDA GAP DOWN 2 ATR PRE-MARKET");
        assert_eq!(e.dedupe_key, "gap:NVDA:2026-11-30:pre");
        assert!(e.notify);
        // Judged: a later pre-market trade is not a second gap.
        let o = run(&mut d, 5 * 60, dec!(95.5), Phase::PreMarket);
        assert!(o.events.iter().all(|e| e.kind != "gap"));
        // The open is its own judgement.
        let o = run(&mut d, 9 * 60 + 31, dec!(95), Phase::Regular);
        let gaps: Vec<_> = o.events.iter().filter(|e| e.kind == "gap").collect();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].title, "NVDA GAP DOWN 2.5 ATR AT THE OPEN");
        // A watch started after 10:00 judges no open gap.
        let mut late = Detector::new();
        let o = run(&mut late, 10 * 60 + 5, dec!(90), Phase::Regular);
        assert!(o.events.iter().all(|e| e.kind != "gap"));
    }

    #[test]
    fn a_small_gap_is_judged_and_quiet() {
        let mut d = Detector::new();
        assert!(run(&mut d, 4 * 60 + 2, dec!(98), Phase::PreMarket)
            .events
            .is_empty());
        assert!(run(&mut d, 4 * 60 + 4, dec!(96), Phase::PreMarket)
            .events
            .iter()
            .all(|e| e.kind != "gap"));
    }

    #[test]
    fn heavy_volume_is_on_the_board_once_and_never_notifies() {
        let mut d = Detector::new();
        let (mut t, mut c) = at(NOON, dec!(100), Phase::Regular);
        t.day_volume = Some(dec!(1500000));
        c.session_elapsed = dec!(0.5);
        let o = d.observe(&t, Some(&r()), false, &c, &th());
        assert_eq!(o.rel_volume, Some(dec!(3)));
        assert_eq!(o.events.len(), 1);
        assert_eq!(o.events[0].kind, "volume");
        assert!(!o.events[0].notify);
        let (mut t, mut c) = at(NOON + 2, dec!(100), Phase::Regular);
        t.day_volume = Some(dec!(1600000));
        c.session_elapsed = dec!(0.51);
        assert!(d
            .observe(&t, Some(&r()), false, &c, &th())
            .events
            .is_empty());
    }

    #[test]
    fn a_new_day_starts_the_window_and_judgements_afresh() {
        let mut d = Detector::new();
        run(&mut d, 4 * 60 + 2, dec!(96), Phase::PreMarket);
        let (mut t, mut c) = at(4 * 60 + 2, dec!(96), Phase::PreMarket);
        let next = day().succ_opt().unwrap();
        t.at_date = next;
        c.today = next;
        t.at_ns += 24 * 60 * MIN;
        c.now_ns = t.at_ns;
        let o = d.observe(&t, Some(&r()), false, &c, &th());
        assert_eq!(o.events.len(), 1, "the next day's gap is judged too");
    }

    #[test]
    fn no_reference_keeps_the_sample_and_judges_nothing() {
        let mut d = Detector::new();
        let (t, c) = at(NOON, dec!(100), Phase::Regular);
        assert_eq!(d.observe(&t, None, false, &c, &th()), Observed::default());
        // The sample was kept: once bars arrive, the window has its start.
        let o = run(&mut d, NOON + 5, dec!(96), Phase::Regular);
        assert_eq!(o.move_window_atr, Some(dec!(-2)));
    }
}
