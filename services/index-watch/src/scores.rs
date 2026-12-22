//! The desk's read of the group, pure (DECISIONS 45): the direction score,
//! the risk level, news mood, the stance the design's decision table gives
//! them, and the "why" line, all from facts the watch already holds. No
//! network, no clock, no model.
//!
//! Every input and weight here is a starting hypothesis, not a tested model:
//! the page says so, and every recommendation is graded against what the index composite
//! did afterwards so the record, not this file, decides whether they mean
//! anything.

use std::collections::BTreeMap;

use context_sources::DailyBar;
use contracts::watch::{
    action, risk_level, BoardRow, Contribution, DirectionScore, NewsMood, RiskScore, WatchEvent,
    WatchNews,
};
use indicators::Ohlc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::composite;
use crate::detect::Phase;

/// The rules' record in the pre-registration's run log, stored on each
/// recommendation so the track record is judged per record: 1 from
/// 2026-11-30, 2 from W10's "Earnings by next session" risk input. A change
/// to the scores' inputs or weights, `WATCH_DIRECTION_STRONG` or
/// `WATCH_STANCE_PERSIST_TICKS` starts a new record: log it there, bump this.
pub const RULES_VERSION: i32 = 2;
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
    /// Its index weight, percent.
    pub weight: Decimal,
}

/// The index composite's facts (crate::composite): built from the
/// constituents, never from SOXL.
pub struct IndexFacts<'a> {
    /// The live composite level, and its percent change on the day.
    pub last: Option<Decimal>,
    pub change_pct: Option<Decimal>,
    /// Completed sessions, oldest first.
    pub series: &'a [composite::Session],
}

impl IndexFacts<'_> {
    fn closes(&self) -> Vec<Decimal> {
        self.series.iter().map(|s| s.bar.close).collect()
    }

    fn ohlc(&self) -> Vec<Ohlc> {
        self.series.iter().map(|s| s.bar).collect()
    }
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

/// A weight share as a whole percent.
fn share(part: Decimal, of: Decimal) -> Decimal {
    if of.is_zero() {
        Decimal::ZERO
    } else {
        (part * dec!(100) / of).round_dp(0)
    }
}

/// The index weight above its `n`-session average, and the weight counted.
fn above_average(names: &[NameFacts], n: usize) -> (Decimal, Decimal) {
    let (mut above, mut counted) = (Decimal::ZERO, Decimal::ZERO);
    for f in names {
        let closes: Vec<Decimal> = f.done.iter().map(|b| b.close).collect();
        if let (Some(last), Some(avg)) = (f.row.last, sma(&closes, n)) {
            counted += f.weight;
            if last > avg {
                above += f.weight;
            }
        }
    }
    (above, counted)
}

/// The direction score, every input index-weighted or from the composite;
/// `None` with fewer than four inputs computable. An input counts only
/// when the names it reads hold half the index weight or more.
pub fn direction(names: &[NameFacts], index: Option<&IndexFacts>) -> Option<DirectionScore> {
    let total: Decimal = names.iter().map(|f| f.weight).sum();
    let enough = |w: Decimal| total > Decimal::ZERO && w * dec!(2) >= total;
    let mut parts: Vec<(Decimal, Contribution)> = Vec::new();
    for n in [20usize, 50] {
        let (above, counted) = above_average(names, n);
        if enough(counted) {
            parts.push(input(
                &format!("Above {n}-day average"),
                (above / counted - dec!(0.5)) * dec!(200),
                format!(
                    "{}% of the index weight above its {n}-day average",
                    share(above, counted)
                ),
            ));
        }
    }
    let (mut up, mut down) = (Decimal::ZERO, Decimal::ZERO);
    for f in names {
        match f.row.change_pct {
            Some(c) if c > Decimal::ZERO => up += f.weight,
            Some(c) if c < Decimal::ZERO => down += f.weight,
            _ => {}
        }
    }
    if enough(up + down) {
        parts.push(input(
            "Advancers vs decliners",
            (up - down) * dec!(100) / (up + down),
            format!(
                "{}% of the weight up, {}% down on the day",
                share(up, up + down),
                share(down, up + down)
            ),
        ));
    }
    if let Some(ix) = index {
        let closes = ix.closes();
        if let (Some(last), Some(back)) = (ix.last, closes.len().checked_sub(5).map(|i| closes[i]))
        {
            let chg = ((last - back) / back * dec!(100)).round_dp(2);
            parts.push(input(
                "Index 5-day change",
                chg * dec!(10),
                format!("{}% over 5 sessions (±10% scores ±100)", signed(chg)),
            ));
        }
        if let (Some(last), Some(a20), Some(a50)) = (ix.last, sma(&closes, 20), sma(&closes, 50)) {
            let side = |avg: Decimal| if last > avg { dec!(50) } else { dec!(-50) };
            let word = |avg: Decimal| if last > avg { "above" } else { "below" };
            parts.push(input(
                "Index trend",
                side(a20) + side(a50),
                format!(
                    "the composite {} is {} its 20-day average {} and {} its 50-day {}",
                    last.round_dp(2),
                    word(a20),
                    a20.round_dp(2),
                    word(a50),
                    a50.round_dp(2)
                ),
            ));
        }
    }
    let (mut highs, mut lows, mut counted) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    for f in names {
        let window: Vec<Decimal> = f.done.iter().rev().take(20).map(|b| b.close).collect();
        if let (Some(last), true) = (f.row.last, window.len() == 20) {
            counted += f.weight;
            if window.iter().all(|c| last >= *c) {
                highs += f.weight;
            } else if window.iter().all(|c| last <= *c) {
                lows += f.weight;
            }
        }
    }
    if enough(counted) {
        parts.push(input(
            "20-day highs vs lows",
            (highs - lows) * dec!(200) / counted,
            format!(
                "{}% of the weight at a 20-day high, {}% at a 20-day low",
                share(highs, counted),
                share(lows, counted)
            ),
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

/// The composite's ATR(14) now, against its ATR(14) at each of the previous
/// 40 sessions: the share of those it is above.
fn atr_percentile(ohlc: &[Ohlc]) -> Option<(Decimal, Decimal)> {
    let now = indicators::atr(ohlc, 14)?;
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

/// The constituents' earnings for the risk score (W10): the rows read from
/// Finnhub's calendar, the index weights, and the next session after today.
pub struct EarningsFacts<'a> {
    pub rows: &'a [contracts::watch::WatchEarnings],
    pub weights: &'a BTreeMap<String, Decimal>,
    pub next_session: chrono::NaiveDate,
}

/// W10 (operator 2026-12-03, rules record 2, pre-registered before deploy):
/// the index weight with a report due today and not yet out (Finnhub has no
/// actuals for it), or due the next session. A report is a known risk of a
/// sharp move either way. At least 5% normal, 15% elevated, 25% extreme.
pub fn earnings_risk(e: &EarningsFacts, today: chrono::NaiveDate) -> (u8, Contribution) {
    let mut w = Decimal::ZERO;
    let mut who: Vec<(&str, Decimal)> = Vec::new();
    for r in e.rows {
        let Ok(date) = chrono::NaiveDate::parse_from_str(&r.date, "%Y-%m-%d") else {
            continue;
        };
        let out = r.eps_actual.is_some() || r.revenue_actual.is_some();
        let due = (date == today && !out) || (date > today && date <= e.next_session);
        if !due {
            continue;
        }
        if let Some(weight) = e.weights.get(&r.symbol) {
            w += weight;
            who.push((r.symbol.as_str(), *weight));
        }
    }
    who.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let rank = if w >= dec!(25) {
        3
    } else if w >= dec!(15) {
        2
    } else if w >= dec!(5) {
        1
    } else {
        0
    };
    let names = if who.is_empty() {
        String::new()
    } else {
        format!(
            " ({})",
            who.iter()
                .take(4)
                .map(|(s, w)| format!("{s} {}%", w.round_dp(1)))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    level(
        "Earnings by next session",
        rank,
        format!(
            "{}% of the index weight reports today or by {}{names}",
            w.round_dp(1),
            e.next_session
        ),
    )
}

/// The risk level: the highest any input reaches. Every input reads the
/// constituents or the composite built from them.
#[allow(clippy::too_many_arguments)]
pub fn risk(
    index: Option<&IndexFacts>,
    names: &[NameFacts],
    events: &[WatchEvent],
    earnings: Option<&EarningsFacts>,
    phase: Phase,
    today: chrono::NaiveDate,
    now_ns: i64,
) -> RiskScore {
    let mut parts: Vec<(u8, Contribution)> = Vec::new();
    if let Some(e) = earnings {
        parts.push(earnings_risk(e, today));
    }
    if let Some(ix) = index {
        let ohlc = ix.ohlc();
        let last_close = ix.series.last().map(|s| s.bar.close);
        if let (Some((atr, pct)), Some(close)) = (atr_percentile(&ohlc), last_close) {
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
            // reads LOW while the group still swings hard (2026-11-30). So the
            // level is also judged against fixed bands of ATR as a share of
            // the last close: the index's ordinary range is about 1.5-2.5%
            // (a third of SOXL's). The higher of the two counts.
            let atr_pct = (atr / close * dec!(100)).round_dp(2);
            let absolute = if atr_pct < dec!(2) {
                0
            } else if atr_pct < dec!(3.5) {
                1
            } else if atr_pct < dec!(5) {
                2
            } else {
                3
            };
            parts.push(level(
                "Volatility regime",
                relative.max(absolute),
                format!(
                    "the composite's ATR is {atr_pct}% of its level, and above {pct}% of its last 40 sessions' ATRs"
                ),
            ));
            if let Some(chg) = ix.change_pct {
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
                        "Index move today",
                        rank,
                        format!("{}% on the day, {atrs} ATR", signed(chg.round_dp(2))),
                    ));
                }
            }
        }
    }
    // Up gaps notify since 2026-12-02 but are not risk: this input has
    // always counted adverse alerts (an up move or gap never notified
    // before). The event row carries no direction, so the gap's own title
    // tells it ("NVDA GAP UP 2.3% AFTER HOURS", gaps.rs).
    let recent: Vec<&WatchEvent> = events
        .iter()
        .filter(|e| e.notify && now_ns - e.observed_at_ns <= DAY_NS)
        .filter(|e| !(e.kind == contracts::watch::kind::GAP && e.title.contains(" GAP UP ")))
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
        format!(
            "{} and {} sent in the last 24 hours",
            plural(pages, "page"),
            plural(warns, "warning")
        ),
    ));
    if phase != Phase::Closed {
        let total: Decimal = names.iter().map(|f| f.weight).sum();
        let stale: Decimal = names
            .iter()
            .filter(|f| {
                !f.row.last_trade_ns.is_some_and(|t| {
                    crate::board::ny(chrono::DateTime::from_timestamp_nanos(t)).0 == today
                })
            })
            .map(|f| f.weight)
            .sum();
        let stale_pct = share(stale, total);
        // Before the open most names have not traded yet; only regular hours
        // judge staleness.
        let rank = match phase {
            Phase::Regular if stale_pct > dec!(50) => 3,
            Phase::Regular if stale_pct > dec!(20) => 2,
            _ => 0,
        };
        parts.push(level(
            "Data freshness",
            rank,
            format!("{stale_pct}% of the index weight has no trade today"),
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

/// `1 page`, `2 pages`.
fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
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
            move_5m_atr: None,
            move_15m_atr: None,
            last_source: None,
            rel_volume: None,
            closes: vec![],
        }
    }

    /// Sixty rising closes 100..159.
    fn rising() -> Vec<DailyBar> {
        (0..60).map(|d| bar(d, Decimal::from(100 + d))).collect()
    }

    /// A composite series from closes, with a fixed range around each.
    fn series(closes: &[Decimal], range: Decimal) -> Vec<composite::Session> {
        closes
            .iter()
            .enumerate()
            .map(|(i, c)| composite::Session {
                session: NaiveDate::from_ymd_opt(2026, 9, 1).unwrap() + chrono::Days::new(i as u64),
                bar: Ohlc {
                    high: *c + range / dec!(2),
                    low: *c - range / dec!(2),
                    close: *c,
                },
            })
            .collect()
    }

    #[test]
    fn a_rising_group_scores_bullish_from_every_input_at_the_index_weights() {
        let bars = rising();
        let refs: Vec<&DailyBar> = bars.iter().collect();
        let rows: Vec<BoardRow> = (0..12).map(|_| row(dec!(165), dec!(1), dec!(4))).collect();
        let names: Vec<NameFacts> = rows
            .iter()
            .map(|r| NameFacts {
                row: r,
                done: &refs,
                weight: dec!(5),
            })
            .collect();
        let closes: Vec<Decimal> = (0..60).map(|d| Decimal::from(100 + d)).collect();
        let s = series(&closes, dec!(2));
        let ix = IndexFacts {
            last: Some(dec!(165)),
            change_pct: Some(dec!(1)),
            series: &s,
        };
        let d = direction(&names, Some(&ix)).unwrap();
        let by: Vec<(&str, &str)> = d
            .contributions
            .iter()
            .map(|c| (c.name.as_str(), c.value.as_str()))
            .collect();
        // 5-day: 165 against the close five back, 155: +6.45% scores +64.5,
        // rounded half to even.
        assert_eq!(
            by,
            vec![
                ("Above 20-day average", "+100"),
                ("Above 50-day average", "+100"),
                ("Advancers vs decliners", "+100"),
                ("Index 5-day change", "+64"),
                ("Index trend", "+100"),
                ("20-day highs vs lows", "+100"),
            ]
        );
        assert_eq!(d.value, dec!(94));
        assert!(d.contributions[0]
            .observed
            .starts_with("100% of the index weight"));
    }

    #[test]
    fn heavier_names_count_for_more() {
        let bars = rising();
        let refs: Vec<&DailyBar> = bars.iter().collect();
        let up = row(dec!(165), dec!(1), dec!(0));
        let down = row(dec!(100), dec!(-1), dec!(0));
        let names = vec![
            NameFacts {
                row: &up,
                done: &refs,
                weight: dec!(30),
            },
            NameFacts {
                row: &down,
                done: &refs,
                weight: dec!(10),
            },
        ];
        let d = direction(&names, None).unwrap();
        // Advancers vs decliners at the weights: (30 - 10) / 40 = +50, not
        // the +0 a head count gives.
        let ad = d
            .contributions
            .iter()
            .find(|c| c.name == "Advancers vs decliners")
            .unwrap();
        assert_eq!(ad.value, "+50");
        assert_eq!(ad.observed, "75% of the weight up, 25% down on the day");
        let (above, counted) = above_average(&names, 20);
        assert_eq!((above, counted), (dec!(30), dec!(40)));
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

    fn er(sym: &str, date: &str, out: bool) -> contracts::watch::WatchEarnings {
        contracts::watch::WatchEarnings {
            symbol: sym.into(),
            date: date.into(),
            time: "after_close".into(),
            eps_estimate: Some(dec!(1)),
            eps_actual: out.then_some(dec!(1.1)),
            revenue_estimate: None,
            revenue_actual: None,
            fiscal_quarter: None,
            fiscal_year: None,
        }
    }

    #[test]
    fn earnings_risk_counts_today_not_out_and_the_next_session() {
        let weights: BTreeMap<String, Decimal> = [
            ("NVDA", dec!(8.21)),
            ("AVGO", dec!(8.1)),
            ("AMD", dec!(9.22)),
            ("MRVL", dec!(4.0)),
            ("TER", dec!(2.83)),
        ]
        .into_iter()
        .map(|(s, w)| (s.to_string(), w))
        .collect();
        // Thursday 2026-12-03; next session Friday 12-04.
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let next = chrono::NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
        let rows = [
            er("AVGO", "2026-12-03", false), // today, not out: counts
            er("MRVL", "2026-12-03", true),  // today, out: does not
            er("NVDA", "2026-12-04", false), // next session: counts
            er("AMD", "2026-12-07", false),  // after the next session: not
            er("TER", "2026-12-02", false),  // past: not
            er("SOXL", "2026-12-04", false), // not a constituent
        ];
        let e = EarningsFacts {
            rows: &rows,
            weights: &weights,
            next_session: next,
        };
        let (rank, c) = earnings_risk(&e, today);
        assert_eq!(rank, 2, "16.31% is at least 15");
        assert_eq!(c.value, "elevated");
        assert_eq!(
            c.observed,
            "16.3% of the index weight reports today or by 2026-12-04 (NVDA 8.2%, AVGO 8.1%)"
        );
    }

    #[test]
    fn earnings_risk_tiers() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let next = chrono::NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
        let rank_at = |w: Decimal| {
            let weights: BTreeMap<String, Decimal> = [("NVDA".to_string(), w)].into();
            let rows = [er("NVDA", "2026-12-04", false)];
            earnings_risk(
                &EarningsFacts {
                    rows: &rows,
                    weights: &weights,
                    next_session: next,
                },
                today,
            )
            .0
        };
        assert_eq!(rank_at(dec!(4.99)), 0);
        assert_eq!(rank_at(dec!(5)), 1);
        assert_eq!(rank_at(dec!(15)), 2);
        assert_eq!(rank_at(dec!(25)), 3);
        // Nobody reporting: the input reads low, it is not left out.
        let weights: BTreeMap<String, Decimal> = [("NVDA".to_string(), dec!(9))].into();
        let none = earnings_risk(
            &EarningsFacts {
                rows: &[],
                weights: &weights,
                next_session: next,
            },
            today,
        );
        assert_eq!(none.0, 0);
        assert_eq!(
            none.1.observed,
            "0% of the index weight reports today or by 2026-12-04"
        );
    }

    #[test]
    fn an_up_gap_is_sent_but_is_not_risk() {
        let now = 100 * DAY_NS;
        let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        let gap = |title: &str| WatchEvent {
            kind: "gap".into(),
            title: title.into(),
            ..ev("warn", 1, now)
        };
        let count = |evs: &[WatchEvent]| {
            risk(None, &[], evs, None, Phase::Closed, today, now)
                .contributions
                .into_iter()
                .find(|c| c.name == "Watch events (24h)")
                .unwrap()
                .observed
        };
        assert_eq!(
            count(&[gap("MRVL GAP UP 2.2% OVERNIGHT")]),
            "0 pages and 0 warnings sent in the last 24 hours"
        );
        assert_eq!(
            count(&[gap("NVDA GAP DOWN 2.1% AFTER HOURS")]),
            "0 pages and 1 warning sent in the last 24 hours"
        );
    }

    #[test]
    fn risk_reads_the_composite_and_takes_the_highest_input() {
        let now = 100 * DAY_NS;
        let today = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        // A level near 100 with a 1-point range: ATR 1% of the level.
        let closes: Vec<Decimal> = (0..60).map(|_| dec!(100)).collect();
        let calm = series(&closes, dec!(1));
        let ix = IndexFacts {
            last: Some(dec!(100)),
            change_pct: Some(dec!(0.5)),
            series: &calm,
        };
        let quiet = risk(
            Some(&ix),
            &[],
            &[ev("page", 30, now)],
            None,
            Phase::Closed,
            today,
            now,
        );
        assert_eq!(quiet.level, "low");
        let loud = risk(
            Some(&ix),
            &[],
            &[ev("page", 2, now), ev("page", 3, now)],
            None,
            Phase::Closed,
            today,
            now,
        );
        assert_eq!(loud.level, "extreme");
        // The same calm history, but swinging 6% of its level a day.
        let wild_s = series(&closes, dec!(6));
        let wild = IndexFacts {
            last: Some(dec!(100)),
            change_pct: Some(dec!(1)),
            series: &wild_s,
        };
        let r = risk(Some(&wild), &[], &[], None, Phase::Closed, today, now);
        assert_eq!(r.level, "extreme");
        assert!(
            r.contributions[0].observed.contains("6.00% of its level"),
            "{:?}",
            r.contributions[0]
        );
        // A 3% day on a 1% ATR: EXTREME from the day's move.
        let big = IndexFacts {
            last: Some(dec!(97)),
            change_pct: Some(dec!(-3)),
            series: &calm,
        };
        let r = risk(Some(&big), &[], &[], None, Phase::Closed, today, now);
        assert_eq!(r.level, "extreme");
        assert_eq!(r.contributions[1].name, "Index move today");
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
                    name: "Index trend".into(),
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
                    name: "Index move today".into(),
                    value: "elevated".into(),
                    observed: "-2.1% on the day, 2.3 ATR".into(),
                },
            ],
        };
        assert_eq!(
            why("no_new_entries", Some(&d), &r),
            "No new entries: direction -35 (1-5d), led by above 20-day average: 6 of 29 names above their 20-day average; risk ELEVATED from index move today: -2.1% on the day, 2.3 ATR."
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
