//! The desk's read of the group, pure (DECISIONS 45): the direction score,
//! the risk level, news mood, the stance the design's decision table gives
//! them, and the "why" line, all from facts the watch already holds. No
//! network, no clock, no model.
//!
//! Every input and weight here is a starting hypothesis, not a tested model:
//! the page says so, and every recommendation is graded against what SOXL
//! did afterwards so the record, not this file, decides whether they mean
//! anything.

use context_sources::DailyBar;
use contracts::watch::{
    action, risk_level, BoardRow, Contribution, DirectionScore, NewsMood, RiskScore, WatchEvent,
    WatchNews,
};
use indicators::Ohlc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::detect::Phase;

/// Direction's horizon: daily inputs, so days, not minutes.
pub const DIRECTION_HORIZON: &str = "1-5d";
/// Fewer computable inputs than this is no direction score.
const MIN_INPUTS: usize = 4;
const DAY_NS: i64 = 86_400_000_000_000;

/// A constituent's facts for this tick.
pub struct NameFacts<'a> {
    pub row: &'a BoardRow,
    /// Completed daily bars, oldest first.
    pub done: &'a [&'a DailyBar],
}

fn clamp100(d: Decimal) -> Decimal {
    d.clamp(dec!(-100), dec!(100)).round_dp(0)
}

fn sma(closes: &[Decimal], n: usize) -> Option<Decimal> {
    (closes.len() >= n)
        .then(|| closes[closes.len() - n..].iter().sum::<Decimal>() / Decimal::from(n))
}

fn signed(d: Decimal) -> String {
    if d.is_sign_negative() && !d.is_zero() {
        format!("{d}")
    } else {
        format!("+{d}")
    }
}

fn input(name: &str, value: Decimal, observed: String) -> (Decimal, Contribution) {
    let v = clamp100(value);
    (
        v,
        Contribution {
            name: name.into(),
            value: signed(v),
            observed,
        },
    )
}

/// The share of names whose last price is above their `n`-session average,
/// as (above, counted).
fn above_average(names: &[NameFacts], n: usize) -> (usize, usize) {
    let mut above = 0;
    let mut counted = 0;
    for f in names {
        let closes: Vec<Decimal> = f.done.iter().map(|b| b.close).collect();
        if let (Some(last), Some(avg)) = (f.row.last, sma(&closes, n)) {
            counted += 1;
            if last > avg {
                above += 1;
            }
        }
    }
    (above, counted)
}

/// The direction score from the constituents and SOXL; `None` with fewer
/// than four inputs computable.
pub fn direction(names: &[NameFacts], soxl: Option<&NameFacts>) -> Option<DirectionScore> {
    let mut parts: Vec<(Decimal, Contribution)> = Vec::new();
    for n in [20usize, 50] {
        let (above, counted) = above_average(names, n);
        if counted >= 10 {
            let share = Decimal::from(above) / Decimal::from(counted);
            parts.push(input(
                &format!("Above {n}-day average"),
                (share - dec!(0.5)) * dec!(200),
                format!("{above} of {counted} names above their {n}-day average"),
            ));
        }
    }
    let (mut up, mut down) = (0i64, 0i64);
    for f in names {
        match f.row.change_pct {
            Some(c) if c > Decimal::ZERO => up += 1,
            Some(c) if c < Decimal::ZERO => down += 1,
            _ => {}
        }
    }
    if up + down >= 10 {
        parts.push(input(
            "Advancers vs decliners",
            Decimal::from(up - down) * dec!(100) / Decimal::from(up + down),
            format!("{up} up, {down} down on the day"),
        ));
    }
    let fives: Vec<Decimal> = names.iter().filter_map(|f| f.row.change_5d_pct).collect();
    if fives.len() >= 10 {
        let mean = (fives.iter().sum::<Decimal>() / Decimal::from(fives.len())).round_dp(2);
        parts.push(input(
            "Equal-weight 5-day change",
            mean * dec!(10),
            format!(
                "{}% on average over 5 sessions (±10% scores ±100)",
                signed(mean)
            ),
        ));
    }
    if let Some(s) = soxl {
        let closes: Vec<Decimal> = s.done.iter().map(|b| b.close).collect();
        if let (Some(last), Some(a20), Some(a50)) = (s.row.last, sma(&closes, 20), sma(&closes, 50))
        {
            let side = |avg: Decimal| if last > avg { dec!(50) } else { dec!(-50) };
            let word = |avg: Decimal| if last > avg { "above" } else { "below" };
            parts.push(input(
                "SOXL trend",
                side(a20) + side(a50),
                format!(
                    "{last} is {} its 20-day average {} and {} its 50-day {}",
                    word(a20),
                    a20.round_dp(2),
                    word(a50),
                    a50.round_dp(2)
                ),
            ));
        }
    }
    let (mut highs, mut lows, mut counted) = (0i64, 0i64, 0i64);
    for f in names {
        let window: Vec<Decimal> = f.done.iter().rev().take(20).map(|b| b.close).collect();
        if let (Some(last), true) = (f.row.last, window.len() == 20) {
            counted += 1;
            if window.iter().all(|c| last >= *c) {
                highs += 1;
            } else if window.iter().all(|c| last <= *c) {
                lows += 1;
            }
        }
    }
    if counted >= 10 {
        parts.push(input(
            "20-day highs vs lows",
            Decimal::from(highs - lows) * dec!(200) / Decimal::from(counted),
            format!("{highs} at a 20-day high, {lows} at a 20-day low"),
        ));
    }
    if parts.len() < MIN_INPUTS {
        return None;
    }
    let value =
        (parts.iter().map(|(v, _)| *v).sum::<Decimal>() / Decimal::from(parts.len())).round_dp(0);
    Some(DirectionScore {
        value,
        horizon: DIRECTION_HORIZON.into(),
        contributions: parts.into_iter().map(|(_, c)| c).collect(),
    })
}

fn level(name: &str, rank: u8, observed: String) -> (u8, Contribution) {
    (
        rank,
        Contribution {
            name: name.into(),
            value: risk_level::from_rank(rank).into(),
            observed,
        },
    )
}

/// SOXL's ATR(14) now, against its ATR(14) at each of the previous 40
/// sessions: the share of those it is above.
fn atr_percentile(done: &[&DailyBar]) -> Option<(Decimal, Decimal)> {
    let ohlc: Vec<Ohlc> = done
        .iter()
        .map(|b| Ohlc {
            high: b.high,
            low: b.low,
            close: b.close,
        })
        .collect();
    let now = indicators::atr(&ohlc, 14)?;
    let past: Vec<Decimal> = (1..=40)
        .filter_map(|k| {
            ohlc.len()
                .checked_sub(k)
                .and_then(|end| indicators::atr(&ohlc[..end], 14))
        })
        .collect();
    if past.len() < 20 {
        return None;
    }
    let below = past.iter().filter(|a| now > **a).count();
    Some((
        now,
        (Decimal::from(below) * dec!(100) / Decimal::from(past.len())).round_dp(0),
    ))
}

/// The risk level: the highest any input reaches.
pub fn risk(
    soxl: Option<&NameFacts>,
    names: &[NameFacts],
    events: &[WatchEvent],
    phase: Phase,
    today: chrono::NaiveDate,
    now_ns: i64,
) -> RiskScore {
    let mut parts: Vec<(u8, Contribution)> = Vec::new();
    if let Some(s) = soxl {
        if let Some((atr, pct)) = atr_percentile(s.done) {
            let relative = if pct < dec!(25) {
                0
            } else if pct < dec!(75) {
                1
            } else if pct < dec!(90) {
                2
            } else {
                3
            };
            // Against its own recent past alone, a calmer week after a crash
            // reads LOW while SOXL still swings a quarter of its price a day
            // (2026-11-30: ATR 28% of price, "above 10% of its last 40
            // sessions"). So the level is also judged against fixed bands of
            // ATR as a share of the last close: SOXL's ordinary range is
            // about 5–8%. The higher of the two counts.
            let atr_pct = s.row.atr_pct.unwrap_or_default();
            let absolute = if atr_pct < dec!(6) {
                0
            } else if atr_pct < dec!(10) {
                1
            } else if atr_pct < dec!(15) {
                2
            } else {
                3
            };
            parts.push(level(
                "Volatility regime",
                relative.max(absolute),
                format!(
                    "SOXL's ATR {} is {atr_pct}% of its price, and above {pct}% of its last 40 sessions' ATRs",
                    atr.round_dp(2)
                ),
            ));
        }
        if let (Some(chg), Some(atr_pct)) = (s.row.change_pct, s.row.atr_pct) {
            if atr_pct > Decimal::ZERO {
                let atrs = (chg.abs() / atr_pct).round_dp(1);
                let rank = if atrs < Decimal::ONE {
                    0
                } else if atrs < dec!(1.5) {
                    1
                } else if atrs < dec!(2.5) {
                    2
                } else {
                    3
                };
                parts.push(level(
                    "SOXL's move today",
                    rank,
                    format!("{}% on the day, {atrs} ATR", signed(chg)),
                ));
            }
        }
    }
    let recent: Vec<&WatchEvent> = events
        .iter()
        .filter(|e| e.notify && now_ns - e.observed_at_ns <= DAY_NS)
        .collect();
    let pages = recent.iter().filter(|e| e.severity == "page").count();
    let warns = recent.iter().filter(|e| e.severity == "warn").count();
    let rank = if pages >= 2 {
        3
    } else if pages == 1 || warns >= 3 {
        2
    } else if warns > 0 {
        1
    } else {
        0
    };
    parts.push(level(
        "Watch events (24h)",
        rank,
        format!("{pages} pages and {warns} warnings sent in the last 24 hours"),
    ));
    if phase != Phase::Closed {
        let traded = names
            .iter()
            .filter(|f| {
                f.row.last_trade_ns.is_some_and(|t| {
                    crate::board::ny(chrono::DateTime::from_timestamp_nanos(t)).0 == today
                })
            })
            .count();
        let stale = names.len().saturating_sub(traded);
        let share = if names.is_empty() {
            Decimal::ZERO
        } else {
            Decimal::from(stale) * dec!(100) / Decimal::from(names.len())
        };
        // Before the open most names have not traded yet; only regular hours
        // judge staleness.
        let rank = match phase {
            Phase::Regular if share > dec!(50) => 3,
            Phase::Regular if share > dec!(20) => 2,
            _ => 0,
        };
        parts.push(level(
            "Data freshness",
            rank,
            format!("{stale} of {} names have no trade today", names.len()),
        ));
    }
    let top = parts.iter().map(|(r, _)| *r).max().unwrap_or(1);
    RiskScore {
        level: risk_level::from_rank(top).into(),
        contributions: parts.into_iter().map(|(_, c)| c).collect(),
    }
}

/// News mood over the last 24 hours, from the triaged items.
pub fn mood(news: &[WatchNews], now_ns: i64) -> NewsMood {
    let mut m = NewsMood {
        value: None,
        positive: 0,
        neutral: 0,
        negative: 0,
        major: 0,
    };
    for t in news
        .iter()
        .filter(|n| now_ns - n.published_at_ns <= DAY_NS)
        .filter_map(|n| n.triage.as_ref())
    {
        match t.sentiment.as_str() {
            "positive" => m.positive += 1,
            "negative" => m.negative += 1,
            _ => m.neutral += 1,
        }
        if t.impact == "major" {
            m.major += 1;
        }
    }
    let total = m.positive + m.neutral + m.negative;
    if total > 0 {
        m.value = Some(
            (Decimal::from(m.positive - m.negative) * dec!(100) / Decimal::from(total)).round_dp(0),
        );
    }
    m
}

/// The design's decision table (DECISIONS 32), long-only, never SOXS: risk
/// elevated or worse blocks new entries; a strong bullish direction with
/// acceptable risk is a "consider"; a strong bearish one is "stay flat";
/// anything else, or no direction, is "wait".
pub fn stance(
    direction: Option<&DirectionScore>,
    risk: &RiskScore,
    strong: Decimal,
) -> &'static str {
    if risk_level::rank(&risk.level).unwrap_or(3) >= 2 {
        return action::NO_NEW_ENTRIES;
    }
    match direction.map(|d| d.value) {
        Some(v) if v >= strong => action::CONSIDER_ENTRY,
        Some(v) if v <= -strong => action::STAY_FLAT,
        _ => action::WAIT,
    }
}

pub fn stance_label(a: &str) -> &'static str {
    match a {
        action::CONSIDER_ENTRY => "Consider an entry",
        action::NO_NEW_ENTRIES => "No new entries",
        action::STAY_FLAT => "Stay flat",
        _ => "Wait",
    }
}

/// The "why" line, from templates over the scores.
pub fn why(stance: &str, direction: Option<&DirectionScore>, risk: &RiskScore) -> String {
    let mut s = format!("{}: ", stance_label(stance));
    match direction {
        Some(d) => {
            s.push_str(&format!("direction {} ({})", signed(d.value), d.horizon));
            if let Some(lead) = d.contributions.iter().max_by_key(|c| {
                c.value
                    .trim_start_matches('+')
                    .parse::<Decimal>()
                    .map(|v| v.abs())
                    .unwrap_or_default()
            }) {
                s.push_str(&format!(
                    ", led by {}: {}",
                    lead.name.to_lowercase(),
                    lead.observed
                ));
            }
        }
        None => s.push_str("no direction score (too few inputs)"),
    }
    s.push_str(&format!("; risk {}", risk.level.to_uppercase()));
    let rank = risk_level::rank(&risk.level).unwrap_or(0);
    if let Some(driver) = risk
        .contributions
        .iter()
        .filter(|c| risk_level::rank(&c.value) == Some(rank) && rank >= 1)
        .map(|c| format!("{}: {}", c.name.to_lowercase(), c.observed))
        .next()
    {
        s.push_str(&format!(" from {driver}"));
    }
    s.push('.');
    s
}

/// Evidence for and against a stance, from the direction's inputs: the
/// inputs that point its way, and those that point the other.
pub fn evidence(
    stance: &str,
    direction: Option<&DirectionScore>,
    risk: &RiskScore,
) -> (Vec<String>, Vec<String>) {
    let (mut pro, mut con) = (Vec::new(), Vec::new());
    let bullish = action::bullish(stance);
    if let Some(d) = direction {
        for c in &d.contributions {
            let v: Decimal = c.value.trim_start_matches('+').parse().unwrap_or_default();
            let line = format!("{} {}: {}", c.name, c.value, c.observed);
            match bullish {
                Some(true) if v > Decimal::ZERO => pro.push(line),
                Some(true) if v < Decimal::ZERO => con.push(line),
                Some(false) if v < Decimal::ZERO => pro.push(line),
                Some(false) if v > Decimal::ZERO => con.push(line),
                _ => {}
            }
        }
    }
    for c in &risk.contributions {
        if risk_level::rank(&c.value).unwrap_or(0) >= 2 {
            let line = format!("{} {}: {}", c.name, c.value.to_uppercase(), c.observed);
            if bullish == Some(true) {
                con.push(line)
            } else {
                pro.push(line)
            }
        }
    }
    (pro, con)
}

/// What would make the stance wrong, in the rules' own terms.
pub fn invalidation(stance: &str, strong: Decimal) -> Vec<String> {
    let half = (strong / dec!(2)).round_dp(0);
    match stance {
        action::CONSIDER_ENTRY => vec![
            format!("Direction falls under +{half}"),
            "Risk reaches ELEVATED".into(),
        ],
        action::STAY_FLAT => vec![format!("Direction rises over -{half}")],
        action::NO_NEW_ENTRIES => vec!["Risk back to NORMAL or LOW".into()],
        _ => vec![format!("Direction past ±{strong} with risk NORMAL or LOW")],
    }
}

/// Holds a new stance for `persist` ticks before it is announced, and never
/// announces the stance already announced.
#[derive(Debug, Default)]
pub struct StanceTracker {
    announced: Option<String>,
    pending: Option<(String, u32)>,
}

impl StanceTracker {
    pub fn seeded(announced: Option<String>) -> Self {
        Self {
            announced,
            pending: None,
        }
    }

    /// `Some(stance)` when this tick's stance should be announced.
    pub fn observe(&mut self, stance: &str, persist: u32) -> Option<String> {
        if self.announced.as_deref() == Some(stance) {
            self.pending = None;
            return None;
        }
        let n = match &self.pending {
            Some((s, n)) if s == stance => n + 1,
            _ => 1,
        };
        if n >= persist.max(1) {
            self.pending = None;
            self.announced = Some(stance.to_string());
            Some(stance.to_string())
        } else {
            self.pending = Some((stance.to_string(), n));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn bar(day: u32, close: Decimal) -> DailyBar {
        DailyBar {
            symbol: "X".into(),
            session: NaiveDate::from_ymd_opt(2026, 9, 1).unwrap() + chrono::Days::new(day as u64),
            open: close,
            high: close + dec!(1),
            low: close - dec!(1),
            close,
            volume: dec!(1000),
            vwap: None,
            trades: None,
        }
    }

    fn row(last: Decimal, chg: Decimal, five: Decimal) -> BoardRow {
        BoardRow {
            symbol: "X".into(),
            role: "constituent".into(),
            last: Some(last),
            last_trade_ns: None,
            prev_close: None,
            change_pct: Some(chg),
            change_5d_pct: Some(five),
            change_20d_pct: None,
            atr14: None,
            atr_pct: Some(dec!(2)),
            move_window_atr: None,
            rel_volume: None,
            closes: vec![],
        }
    }

    /// Sixty rising closes 100..159.
    fn rising() -> Vec<DailyBar> {
        (0..60).map(|d| bar(d, Decimal::from(100 + d))).collect()
    }

    #[test]
    fn a_rising_group_scores_bullish_from_every_input() {
        let bars = rising();
        let refs: Vec<&DailyBar> = bars.iter().collect();
        let rows: Vec<BoardRow> = (0..12).map(|_| row(dec!(165), dec!(1), dec!(4))).collect();
        let names: Vec<NameFacts> = rows
            .iter()
            .map(|r| NameFacts {
                row: r,
                done: &refs,
            })
            .collect();
        let soxl_row = row(dec!(165), dec!(3), dec!(12));
        let soxl = NameFacts {
            row: &soxl_row,
            done: &refs,
        };
        let d = direction(&names, Some(&soxl)).unwrap();
        let by: Vec<(&str, &str)> = d
            .contributions
            .iter()
            .map(|c| (c.name.as_str(), c.value.as_str()))
            .collect();
        assert_eq!(
            by,
            vec![
                ("Above 20-day average", "+100"),
                ("Above 50-day average", "+100"),
                ("Advancers vs decliners", "+100"),
                ("Equal-weight 5-day change", "+40"),
                ("SOXL trend", "+100"),
                ("20-day highs vs lows", "+100"),
            ]
        );
        assert_eq!(d.value, dec!(90));
        assert_eq!(d.horizon, "1-5d");
    }

    #[test]
    fn too_few_names_is_no_direction() {
        let bars = rising();
        let refs: Vec<&DailyBar> = bars.iter().collect();
        let rows: Vec<BoardRow> = (0..3).map(|_| row(dec!(165), dec!(1), dec!(4))).collect();
        let names: Vec<NameFacts> = rows
            .iter()
            .map(|r| NameFacts {
                row: r,
                done: &refs,
            })
            .collect();
        assert!(direction(&names, None).is_none());
    }

    fn ev(sev: &str, age_h: i64, now: i64) -> WatchEvent {
        WatchEvent {
            id: 1,
            kind: "move".into(),
            symbol: "NVDA".into(),
            severity: sev.into(),
            title: String::new(),
            detail: String::new(),
            url: None,
            observed_at_ns: now - age_h * 3_600_000_000_000,
            created_at_ns: 0,
            notify: true,
            news_id: None,
        }
    }

    #[test]
    fn risk_is_the_highest_input_and_old_events_do_not_count() {
        let bars = rising();
        let refs: Vec<&DailyBar> = bars.iter().collect();
        let soxl_row = row(dec!(150), dec!(-1), dec!(0));
        let soxl = NameFacts {
            row: &soxl_row,
            done: &refs,
        };
        let now = 100 * DAY_NS;
        let today = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let quiet = risk(
            Some(&soxl),
            &[],
            &[ev("page", 30, now)],
            Phase::Closed,
            today,
            now,
        );
        // Constant ATR: not above any past ATR, so LOW; the move is half an
        // ATR, LOW; the page is 30 hours old.
        assert_eq!(quiet.level, "low");
        let loud = risk(
            Some(&soxl),
            &[],
            &[ev("page", 2, now), ev("page", 3, now)],
            Phase::Closed,
            today,
            now,
        );
        assert_eq!(loud.level, "extreme");
        let big_row = row(dec!(150), dec!(-6), dec!(0));
        let big = NameFacts {
            row: &big_row,
            done: &refs,
        };
        assert_eq!(
            risk(Some(&big), &[], &[], Phase::Closed, today, now).level,
            "extreme"
        );
    }

    #[test]
    fn the_table_blocks_on_risk_first_and_needs_a_strong_direction() {
        let d = |v: i64| DirectionScore {
            value: Decimal::from(v),
            horizon: "1-5d".into(),
            contributions: vec![],
        };
        let r = |l: &str| RiskScore {
            level: l.into(),
            contributions: vec![],
        };
        assert_eq!(
            stance(Some(&d(60)), &r("normal"), dec!(40)),
            "consider_entry"
        );
        assert_eq!(
            stance(Some(&d(60)), &r("elevated"), dec!(40)),
            "no_new_entries"
        );
        assert_eq!(stance(Some(&d(-45)), &r("low"), dec!(40)), "stay_flat");
        assert_eq!(stance(Some(&d(39)), &r("low"), dec!(40)), "wait");
        assert_eq!(stance(None, &r("low"), dec!(40)), "wait");
    }

    #[test]
    fn the_why_line_names_the_lead_input_and_the_risk_driver() {
        let d = DirectionScore {
            value: dec!(-35),
            horizon: "1-5d".into(),
            contributions: vec![
                Contribution {
                    name: "Above 20-day average".into(),
                    value: "-60".into(),
                    observed: "6 of 29 names above their 20-day average".into(),
                },
                Contribution {
                    name: "SOXL trend".into(),
                    value: "-10".into(),
                    observed: "x".into(),
                },
            ],
        };
        let r = RiskScore {
            level: "elevated".into(),
            contributions: vec![
                Contribution {
                    name: "Volatility regime".into(),
                    value: "normal".into(),
                    observed: "a".into(),
                },
                Contribution {
                    name: "SOXL's move today".into(),
                    value: "elevated".into(),
                    observed: "-6.1% on the day, 2.3 ATR".into(),
                },
            ],
        };
        assert_eq!(
            why("no_new_entries", Some(&d), &r),
            "No new entries: direction -35 (1-5d), led by above 20-day average: 6 of 29 names above their 20-day average; risk ELEVATED from soxl's move today: -6.1% on the day, 2.3 ATR."
        );
        let (pro, con) = evidence("stay_flat", Some(&d), &r);
        assert_eq!(pro.len(), 3);
        assert!(con.is_empty());
    }

    #[test]
    fn mood_counts_labelled_items_of_the_last_day() {
        let n = |sent: &str, imp: &str, age_h: i64| WatchNews {
            id: 1,
            published_at_ns: 10 * DAY_NS - age_h * 3_600_000_000_000,
            publisher: None,
            headline: String::new(),
            summary: None,
            url: None,
            symbols: vec![],
            triage_state: "done".into(),
            triage: Some(contracts::watch::NewsTriage {
                sentiment: sent.into(),
                impact: imp.into(),
                note: String::new(),
            }),
            triage_error: None,
        };
        let m = mood(
            &[
                n("negative", "major", 1),
                n("negative", "minor", 2),
                n("positive", "none", 3),
                n("neutral", "none", 4),
                n("positive", "major", 30),
            ],
            10 * DAY_NS,
        );
        assert_eq!((m.positive, m.neutral, m.negative, m.major), (1, 1, 2, 1));
        assert_eq!(m.value, Some(dec!(-25)));
        assert_eq!(mood(&[], 0).value, None);
    }

    #[test]
    fn a_stance_is_announced_once_after_it_holds() {
        let mut t = StanceTracker::seeded(Some("wait".into()));
        assert_eq!(t.observe("wait", 2), None);
        assert_eq!(t.observe("consider_entry", 2), None);
        assert_eq!(t.observe("wait", 2), None, "flicker resets");
        assert_eq!(t.observe("consider_entry", 2), None);
        assert_eq!(
            t.observe("consider_entry", 2),
            Some("consider_entry".into())
        );
        assert_eq!(t.observe("consider_entry", 2), None);
        let mut fresh = StanceTracker::seeded(None);
        assert_eq!(fresh.observe("wait", 1), Some("wait".into()));
    }
}
