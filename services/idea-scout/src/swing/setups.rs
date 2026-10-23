//! The swing funnel's named setups (`swing_v1`), as pure functions over
//! oldest-first daily bars.
//!
//! Three families, each a long setup and its mirrored short (`names.rs`):
//! a pullback to the 20-day average in a trend, a break out of a 20-bar
//! base, and a reversal after a climactic flush. The rules are the spec's
//! table with the shorts made explicit by the slice-2 plan (item 9).
//!
//! The work is split in three, so each step can be judged on its own:
//! - [`structure`] reads the bars once into the numbers every rule compares;
//! - [`detect`] decides whether one setup's PATTERN is present and, if so,
//!   names its level, invalidation and target;
//! - [`admit`] holds a detected setup to the manager's and the gate's own
//!   limits, measured from the session close, and [`choose`] picks one
//!   setup per symbol (or names why none survived).
//!
//! Every number that defines a pattern is a named constant here, versioned
//! with the funnel as `swing_v1`: a change to one is `swing_v2`, judged by a
//! dry run like the first. The operating thresholds (the three limits in
//! [`Limits`]) are the caller's, from env.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use context_sources::DailyBar;
use contracts::idea::Direction;
use contracts::idea_ops::drop_reason;

use super::indicators::{highest_high, lowest_low, ret_pct, sma, sma_back};
use super::names::SetupName;
use crate::screener;

// --- The structure's windows (swing_v1) ---------------------------------

/// The fast simple moving average, in sessions.
pub const SMA_FAST: usize = 20;
/// The slow simple moving average, in sessions.
pub const SMA_SLOW: usize = 50;
/// How far back the slow average's slope is measured, in sessions.
pub const SLOPE_BARS: usize = 10;
/// The window of the recent high and low (`h20`, `l20`), today included.
pub const RANGE_BARS: usize = 20;
/// The short return window (`ret20`), in sessions.
pub const RET_SHORT_BARS: usize = 20;
/// The long return window (`ret60`), in sessions.
pub const RET_LONG_BARS: usize = 60;
/// The Bollinger window, in sessions.
pub const BOLLINGER_BARS: usize = 20;

// --- trend_pullback / rally_to_resistance (swing_v1) --------------------

/// How far the close may sit on the trend's far side of SMA20, in ATRs:
/// down to −1.5 ATR for a long, up to +1.5 ATR for a short.
pub const PULLBACK_DEEP_ATR: Decimal = dec!(1.5);
/// How far the close may still sit on the near side of SMA20, in ATRs: up
/// to +0.5 ATR for a long, down to −0.5 ATR for a short.
pub const PULLBACK_SHALLOW_ATR: Decimal = dec!(0.5);
/// The 20-bar extreme the pullback came from must be set within this many
/// of the last bars (bars-ago below it).
pub const PULLBACK_EXTREME_WITHIN_BARS: usize = 15;
/// The room left to that extreme, at least, in ATRs.
pub const PULLBACK_ROOM_ATR: Decimal = dec!(1);
/// A long pullback's RSI(14) floor: momentum has not broken.
pub const PULLBACK_RSI_FLOOR: Decimal = dec!(35);
/// A short rally's RSI(14) ceiling, the floor's mirror.
pub const PULLBACK_RSI_CEILING: Decimal = dec!(65);
/// A pullback is quiet: today's volume ratio at most this.
pub const PULLBACK_MAX_VOLUME_RATIO: Decimal = dec!(1.5);
/// The recent swing the stop sits beyond (`L5` / `H5`), in bars.
pub const PULLBACK_SWING_BARS: usize = 5;
/// The buffer beyond a stop's reference, in ATRs (pullbacks and climaxes).
pub const STOP_BUFFER_ATR: Decimal = dec!(0.25);

// --- base_break / base_breakdown (swing_v1) -----------------------------

/// The base: this many bars before today.
pub const BASE_BARS: usize = 20;
/// The base's height (its high minus its low), at most, in ATRs.
pub const BASE_MAX_HEIGHT_ATR: Decimal = dec!(6);
/// The close beyond the base, at most, in ATRs (not chasing).
pub const BREAK_MAX_ATR: Decimal = dec!(1);
/// The close beyond the base, at most, in percent of the base edge.
pub const BREAK_MAX_PCT: Decimal = dec!(5);
/// A break comes on volume: today's volume ratio at least this.
pub const BREAK_MIN_VOLUME_RATIO: Decimal = dec!(1.5);
/// The invalidation back inside the base, in ATRs from its edge.
pub const BREAK_STOP_ATR: Decimal = dec!(1);
/// The target's minimum distance past the edge, in ATRs (else the height).
pub const BREAK_MIN_TARGET_ATR: Decimal = dec!(2);

// --- climax_reversal / climax_top (swing_v1) ----------------------------

/// A long climax keeps the close at or above this fraction of SMA50.
pub const CLIMAX_LONG_MIN_TO_SMA50: Decimal = dec!(0.95);
/// A short climax keeps the close at or below this multiple of SMA50.
pub const CLIMAX_SHORT_MAX_TO_SMA50: Decimal = dec!(1.05);
/// The flush (or spike) from the 20-bar extreme, at least, in ATRs.
pub const CLIMAX_FLUSH_ATR: Decimal = dec!(3);
/// RSI(14) at or below this is oversold.
pub const CLIMAX_RSI_OVERSOLD: Decimal = dec!(30);
/// RSI(14) at or above this is overbought.
pub const CLIMAX_RSI_OVERBOUGHT: Decimal = dec!(70);
/// The Bollinger position at or beyond this band (±1 = on the 2σ band).
pub const CLIMAX_BOLLINGER_BAND: Decimal = dec!(1);
/// The climactic bar is one of this many last bars, today included.
pub const CLIMAX_RECENT_BARS: usize = 3;
/// The climactic bar's volume ratio, at least.
pub const CLIMAX_MIN_VOLUME_RATIO: Decimal = dec!(1.5);
/// The invalidation is at least this far from the close, in ATRs.
pub const CLIMAX_MIN_STOP_ATR: Decimal = dec!(0.5);
/// The evidence key of the climactic bar's own volume ratio (the bar the
/// setup found among the last [`CLIMAX_RECENT_BARS`]), which the score's
/// volume term reads for a climax.
pub const CLIMAX_VOLUME_RATIO: &str = "climax_volume_ratio";

/// The numbers every setup rule compares, read once from a symbol's bars.
/// `None` where the bars are too few for that number (or it is undefined,
/// e.g. a Bollinger position on flat closes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Structure {
    /// The last bar's prices.
    pub close: Decimal,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    /// Mean close of the last 20 and 50 bars.
    pub sma20: Option<Decimal>,
    pub sma50: Option<Decimal>,
    /// SMA50 as it stood 10 bars before the last.
    pub sma50_10_ago: Option<Decimal>,
    /// `sma50 - sma50_10_ago`: positive = rising.
    pub sma50_slope_10: Option<Decimal>,
    /// The gate's ATR(14) (`screener::atr_14`, Wilder over every bar given).
    pub atr14: Option<Decimal>,
    /// ATR(14) as a percent of the close (`screener::atr_14_pct`).
    pub atr_pct: Option<Decimal>,
    /// Highest high / lowest low of the last 20 bars, today included, with
    /// its bars-ago (0 = today; a tie dates the most recent touch).
    pub h20: Option<(Decimal, usize)>,
    pub l20: Option<(Decimal, usize)>,
    /// Percent return over 20 and 60 sessions.
    pub ret20: Option<Decimal>,
    pub ret60: Option<Decimal>,
    /// RSI(14), Wilder (`screener::rsi_14`).
    pub rsi14: Option<Decimal>,
    /// Bollinger(20) position, ±1 = on the 2σ band
    /// (`screener::bollinger_position`).
    pub bollinger_20: Option<Decimal>,
    /// Today's volume over the mean of the 20 bars before it
    /// (`screener::volume_ratio_20`).
    pub volume_ratio_20: Option<Decimal>,
}

/// Reads `bars` (oldest first) into a [`Structure`].
///
/// Panic-free on any input. Callers pass a symbol's non-empty history
/// (stage 2 drops anything under 55 bars first); an empty slice gives zero
/// prices and every indicator `None`, so no setup can fire on it.
pub fn structure(bars: &[DailyBar]) -> Structure {
    let Some(last) = bars.last() else {
        return Structure::default();
    };
    let sma50 = sma(bars, SMA_SLOW);
    let sma50_10_ago = sma_back(bars, SMA_SLOW, SLOPE_BARS);
    Structure {
        close: last.close,
        open: last.open,
        high: last.high,
        low: last.low,
        sma20: sma(bars, SMA_FAST),
        sma50,
        sma50_10_ago,
        sma50_slope_10: sma50.zip(sma50_10_ago).map(|(now, then)| now - then),
        atr14: screener::atr_14(bars),
        atr_pct: screener::atr_14_pct(bars),
        h20: highest_high(bars, RANGE_BARS),
        l20: lowest_low(bars, RANGE_BARS),
        ret20: ret_pct(bars, RET_SHORT_BARS),
        ret60: ret_pct(bars, RET_LONG_BARS),
        rsi14: screener::rsi_14(bars),
        bollinger_20: screener::bollinger_position(bars, BOLLINGER_BARS),
        volume_ratio_20: screener::volume_ratio_20(bars),
    }
}

/// A detected setup: its pattern is present. Every level is a reference
/// the gate recomputes, never an order price.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub name: SetupName,
    /// The level the setup trades from (SMA20, the base edge, the 3-bar
    /// extreme).
    pub level: Decimal,
    /// What `level` is: `"sma20"`, `"base_high"`, `"base_low"`, `"low_3"`
    /// or `"high_3"`.
    pub level_kind: &'static str,
    /// `(min(level, close), max(level, close))`.
    pub entry_zone: (Decimal, Decimal),
    /// Where the setup is wrong: the stop's reference.
    pub invalidation: Decimal,
    /// The setup's own objective.
    pub target_ref: Decimal,
    /// The numbers each condition compared, by name (prices, ATR multiples,
    /// bars-ago as integers). No text.
    pub evidence: BTreeMap<&'static str, Decimal>,
}

impl Setup {
    /// The side, fixed by the name.
    pub fn direction(&self) -> Direction {
        self.name.direction()
    }
}

/// Whether setup `name`'s pattern is present in `bars` (oldest first), and
/// if so its levels. Patterns only: [`admit`] applies the limits.
///
/// `s` must be [`structure`]`(bars)`; the rules read most numbers from it
/// and only the base, the recent swing and the climactic bar from `bars`.
/// `None` when the pattern is absent, or when a number a rule needs is
/// missing (too few bars, no positive ATR).
pub fn detect(name: SetupName, bars: &[DailyBar], s: &Structure) -> Option<Setup> {
    let e = evaluate(name, bars, s)?;
    e.checks.iter().all(|(_, held)| *held).then_some(e.setup)
}

/// One rule of a setup: its name and whether it held.
type Check = (&'static str, bool);

/// Every rule of one setup, judged, and the setup it would be. Kept apart
/// from [`detect`] so a test can name the one rule a mutation breaks.
struct Evaluation {
    checks: Vec<Check>,
    setup: Setup,
}

fn evaluate(name: SetupName, bars: &[DailyBar], s: &Structure) -> Option<Evaluation> {
    let atr = s.atr14.filter(|a| *a > Decimal::ZERO)?;
    match name {
        SetupName::TrendPullback => trend_pullback(bars, s, atr),
        SetupName::RallyToResistance => rally_to_resistance(bars, s, atr),
        SetupName::BaseBreak => base_break(bars, s, atr),
        SetupName::BaseBreakdown => base_breakdown(bars, s, atr),
        SetupName::ClimaxReversal => climax_reversal(bars, s, atr),
        SetupName::ClimaxTop => climax_top(bars, s, atr),
    }
}

fn setup(
    name: SetupName,
    close: Decimal,
    level: Decimal,
    level_kind: &'static str,
    invalidation: Decimal,
    target_ref: Decimal,
    evidence: BTreeMap<&'static str, Decimal>,
) -> Setup {
    Setup {
        name,
        level,
        level_kind,
        entry_zone: (level.min(close), level.max(close)),
        invalidation,
        target_ref,
        evidence,
    }
}

/// `x` in ATRs (`atr` is positive here).
fn in_atr(x: Decimal, atr: Decimal) -> Option<Decimal> {
    x.checked_div(atr)
}

/// A long pullback in an uptrend: SMA20 over a rising SMA50, the close at
/// or above SMA50 and between −1.5 and +0.5 ATR of SMA20, coming off a
/// 20-bar high set within 15 bars that is still at least 1 ATR above, with
/// RSI(14) ≥ 35 and a quiet volume ratio ≤ 1.5. Level SMA20; invalidation
/// `min(L5, SMA50) − 0.25 ATR`; target the 20-bar high.
fn trend_pullback(bars: &[DailyBar], s: &Structure, atr: Decimal) -> Option<Evaluation> {
    let (sma20, sma50, then) = (s.sma20?, s.sma50?, s.sma50_10_ago?);
    let (h20, h20_ago) = s.h20?;
    let (rsi, vr) = (s.rsi14?, s.volume_ratio_20?);
    let (low5, _) = lowest_low(bars, PULLBACK_SWING_BARS)?;
    let c = s.close;
    let off = c - sma20;
    let checks = vec![
        ("sma20_above_sma50", sma20 > sma50),
        ("sma50_rising", sma50 > then),
        ("close_at_or_above_sma50", c >= sma50),
        ("close_not_far_below_sma20", off >= -PULLBACK_DEEP_ATR * atr),
        (
            "close_not_far_above_sma20",
            off <= PULLBACK_SHALLOW_ATR * atr,
        ),
        ("h20_recent", h20_ago < PULLBACK_EXTREME_WITHIN_BARS),
        ("room_to_h20", h20 - c >= PULLBACK_ROOM_ATR * atr),
        ("rsi_not_weak", rsi >= PULLBACK_RSI_FLOOR),
        ("volume_quiet", vr <= PULLBACK_MAX_VOLUME_RATIO),
    ];
    let evidence = BTreeMap::from([
        ("close", c),
        ("sma20", sma20),
        ("sma50", sma50),
        ("sma50_10_ago", then),
        ("atr14", atr),
        ("close_vs_sma20_atr", in_atr(off, atr)?),
        ("h20", h20),
        ("h20_bars_ago", Decimal::from(h20_ago)),
        ("h20_room_atr", in_atr(h20 - c, atr)?),
        ("rsi14", rsi),
        ("volume_ratio_20", vr),
        ("low_5", low5),
    ]);
    let invalidation = low5.min(sma50) - STOP_BUFFER_ATR * atr;
    let setup = setup(
        SetupName::TrendPullback,
        c,
        sma20,
        "sma20",
        invalidation,
        h20,
        evidence,
    );
    Some(Evaluation { checks, setup })
}

/// The mirror of [`trend_pullback`]: a rally to SMA20 in a downtrend. SMA20
/// under a falling SMA50, the close at or below SMA50 and between −0.5 and
/// +1.5 ATR of SMA20, coming off a 20-bar low set within 15 bars that is
/// still at least 1 ATR below, with RSI(14) ≤ 65 and volume ratio ≤ 1.5.
/// Level SMA20; invalidation `max(H5, SMA50) + 0.25 ATR`; target the 20-bar
/// low.
fn rally_to_resistance(bars: &[DailyBar], s: &Structure, atr: Decimal) -> Option<Evaluation> {
    let (sma20, sma50, then) = (s.sma20?, s.sma50?, s.sma50_10_ago?);
    let (l20, l20_ago) = s.l20?;
    let (rsi, vr) = (s.rsi14?, s.volume_ratio_20?);
    let (high5, _) = highest_high(bars, PULLBACK_SWING_BARS)?;
    let c = s.close;
    let off = c - sma20;
    let checks = vec![
        ("sma20_below_sma50", sma20 < sma50),
        ("sma50_falling", sma50 < then),
        ("close_at_or_below_sma50", c <= sma50),
        (
            "close_not_far_below_sma20",
            off >= -PULLBACK_SHALLOW_ATR * atr,
        ),
        ("close_not_far_above_sma20", off <= PULLBACK_DEEP_ATR * atr),
        ("l20_recent", l20_ago < PULLBACK_EXTREME_WITHIN_BARS),
        ("room_to_l20", c - l20 >= PULLBACK_ROOM_ATR * atr),
        ("rsi_not_strong", rsi <= PULLBACK_RSI_CEILING),
        ("volume_quiet", vr <= PULLBACK_MAX_VOLUME_RATIO),
    ];
    let evidence = BTreeMap::from([
        ("close", c),
        ("sma20", sma20),
        ("sma50", sma50),
        ("sma50_10_ago", then),
        ("atr14", atr),
        ("close_vs_sma20_atr", in_atr(off, atr)?),
        ("l20", l20),
        ("l20_bars_ago", Decimal::from(l20_ago)),
        ("l20_room_atr", in_atr(c - l20, atr)?),
        ("rsi14", rsi),
        ("volume_ratio_20", vr),
        ("high_5", high5),
    ]);
    let invalidation = high5.max(sma50) + STOP_BUFFER_ATR * atr;
    let setup = setup(
        SetupName::RallyToResistance,
        c,
        sma20,
        "sma20",
        invalidation,
        l20,
        evidence,
    );
    Some(Evaluation { checks, setup })
}

/// The base: the highest high and lowest low of the 20 bars before today.
fn base_range(bars: &[DailyBar]) -> Option<(Decimal, Decimal)> {
    let before_today = &bars[..bars.len().checked_sub(1)?];
    if before_today.len() < BASE_BARS {
        return None;
    }
    let (high, _) = highest_high(before_today, BASE_BARS)?;
    let (low, _) = lowest_low(before_today, BASE_BARS)?;
    Some((high, low))
}

/// A long break out of a 20-bar base no taller than 6 ATR: the close above
/// the base high by at most min(1 ATR, 5% of it), at or above SMA50, on a
/// volume ratio ≥ 1.5. Level the base high; invalidation 1 ATR back inside
/// it; target the base high plus max(the base's height, 2 ATR).
fn base_break(bars: &[DailyBar], s: &Structure, atr: Decimal) -> Option<Evaluation> {
    let (base_high, base_low) = base_range(bars)?;
    let (sma50, vr) = (s.sma50?, s.volume_ratio_20?);
    let c = s.close;
    let height = base_high - base_low;
    let beyond = c - base_high;
    let checks = vec![
        ("base_tight", height <= BASE_MAX_HEIGHT_ATR * atr),
        ("close_above_base", beyond > Decimal::ZERO),
        ("break_within_atr", beyond <= BREAK_MAX_ATR * atr),
        (
            "break_within_pct",
            beyond * Decimal::ONE_HUNDRED <= BREAK_MAX_PCT * base_high,
        ),
        ("close_at_or_above_sma50", c >= sma50),
        ("volume_expanding", vr >= BREAK_MIN_VOLUME_RATIO),
    ];
    let evidence = BTreeMap::from([
        ("close", c),
        ("atr14", atr),
        ("base_high", base_high),
        ("base_low", base_low),
        ("base_height_atr", in_atr(height, atr)?),
        ("break_atr", in_atr(beyond, atr)?),
        ("break_pct", pct_of(beyond, base_high)?),
        ("sma50", sma50),
        ("volume_ratio_20", vr),
    ]);
    let target = base_high + height.max(BREAK_MIN_TARGET_ATR * atr);
    let setup = setup(
        SetupName::BaseBreak,
        c,
        base_high,
        "base_high",
        base_high - BREAK_STOP_ATR * atr,
        target,
        evidence,
    );
    Some(Evaluation { checks, setup })
}

/// The mirror of [`base_break`]: the close below the base low by at most
/// min(1 ATR, 5% of it), at or below SMA50, on a volume ratio ≥ 1.5. Level
/// the base low; invalidation 1 ATR back inside it; target the base low
/// minus max(the base's height, 2 ATR).
fn base_breakdown(bars: &[DailyBar], s: &Structure, atr: Decimal) -> Option<Evaluation> {
    let (base_high, base_low) = base_range(bars)?;
    let (sma50, vr) = (s.sma50?, s.volume_ratio_20?);
    let c = s.close;
    let height = base_high - base_low;
    let beyond = base_low - c;
    let checks = vec![
        ("base_tight", height <= BASE_MAX_HEIGHT_ATR * atr),
        ("close_below_base", beyond > Decimal::ZERO),
        ("break_within_atr", beyond <= BREAK_MAX_ATR * atr),
        (
            "break_within_pct",
            beyond * Decimal::ONE_HUNDRED <= BREAK_MAX_PCT * base_low,
        ),
        ("close_at_or_below_sma50", c <= sma50),
        ("volume_expanding", vr >= BREAK_MIN_VOLUME_RATIO),
    ];
    let evidence = BTreeMap::from([
        ("close", c),
        ("atr14", atr),
        ("base_high", base_high),
        ("base_low", base_low),
        ("base_height_atr", in_atr(height, atr)?),
        ("break_atr", in_atr(beyond, atr)?),
        ("break_pct", pct_of(beyond, base_low)?),
        ("sma50", sma50),
        ("volume_ratio_20", vr),
    ]);
    let target = base_low - height.max(BREAK_MIN_TARGET_ATR * atr);
    let setup = setup(
        SetupName::BaseBreakdown,
        c,
        base_low,
        "base_low",
        base_low + BREAK_STOP_ATR * atr,
        target,
        evidence,
    );
    Some(Evaluation { checks, setup })
}

/// `x` as a percent of a positive `of`.
fn pct_of(x: Decimal, of: Decimal) -> Option<Decimal> {
    if of <= Decimal::ZERO {
        return None;
    }
    x.checked_div(of)?.checked_mul(Decimal::ONE_HUNDRED)
}

/// The most recent of the last 3 bars (today included) that moved against
/// the trend, down for a long climax, up for a short one, close to close,
/// on a volume ratio ≥ 1.5 at that bar: its bars-ago and ratio.
fn climactic_bar(bars: &[DailyBar], down: bool) -> Option<(usize, Decimal)> {
    (0..CLIMAX_RECENT_BARS).find_map(|ago| {
        let i = bars.len().checked_sub(1 + ago)?;
        let prev = bars.get(i.checked_sub(1)?)?;
        let moved = if down {
            bars[i].close < prev.close
        } else {
            bars[i].close > prev.close
        };
        let ratio = screener::volume_ratio_20(&bars[..=i])?;
        (moved && ratio >= CLIMAX_MIN_VOLUME_RATIO).then_some((ago, ratio))
    })
}

/// A long reversal after a climactic flush in an uptrend: SMA50 rising and
/// a positive 60-session return, the close at or above 0.95 x SMA50 yet at
/// least 3 ATR under the 20-bar high, RSI(14) ≤ 30 or at or below the lower
/// Bollinger band, a down bar on a volume ratio ≥ 1.5 among the last 3, and
/// today a reversal bar (closing above its open, in the upper half of its
/// range). Level the 3-bar low; invalidation
/// `min(L3 − 0.25 ATR, close − 0.5 ATR)`; target SMA20.
fn climax_reversal(bars: &[DailyBar], s: &Structure, atr: Decimal) -> Option<Evaluation> {
    let (sma20, sma50, then, ret60) = (s.sma20?, s.sma50?, s.sma50_10_ago?, s.ret60?);
    let (h20, _) = s.h20?;
    let (low3, _) = lowest_low(bars, CLIMAX_RECENT_BARS)?;
    let c = s.close;
    let climax = climactic_bar(bars, true);
    let oversold = s.rsi14.is_some_and(|r| r <= CLIMAX_RSI_OVERSOLD)
        || s.bollinger_20.is_some_and(|b| b <= -CLIMAX_BOLLINGER_BAND);
    let checks = vec![
        ("sma50_rising", sma50 > then),
        ("ret60_positive", ret60 > Decimal::ZERO),
        ("close_near_sma50", c >= CLIMAX_LONG_MIN_TO_SMA50 * sma50),
        ("flushed", h20 - c >= CLIMAX_FLUSH_ATR * atr),
        ("oversold", oversold),
        ("climax_volume", climax.is_some()),
        ("closes_up", c > s.open),
        ("closes_upper_half", c + c >= s.high + s.low),
    ];
    let mut evidence = BTreeMap::from([
        ("close", c),
        ("open", s.open),
        ("high", s.high),
        ("low", s.low),
        ("sma20", sma20),
        ("sma50", sma50),
        ("sma50_10_ago", then),
        ("ret60", ret60),
        ("atr14", atr),
        ("close_to_sma50", c.checked_div(sma50)?),
        ("h20", h20),
        ("flush_atr", in_atr(h20 - c, atr)?),
        ("low_3", low3),
    ]);
    climax_evidence(&mut evidence, s, climax);
    let invalidation = (low3 - STOP_BUFFER_ATR * atr).min(c - CLIMAX_MIN_STOP_ATR * atr);
    let setup = setup(
        SetupName::ClimaxReversal,
        c,
        low3,
        "low_3",
        invalidation,
        sma20,
        evidence,
    );
    Some(Evaluation { checks, setup })
}

/// The mirror of [`climax_reversal`]: a top after a climactic spike in a
/// downtrend. SMA50 falling and a negative 60-session return, the close at
/// or below 1.05 x SMA50 yet at least 3 ATR over the 20-bar low, RSI(14) ≥
/// 70 or at or above the upper Bollinger band, an up bar on a volume ratio
/// ≥ 1.5 among the last 3, and today closing below its open, in the lower
/// half of its range. Level the 3-bar high; invalidation
/// `max(H3 + 0.25 ATR, close + 0.5 ATR)`; target SMA20.
fn climax_top(bars: &[DailyBar], s: &Structure, atr: Decimal) -> Option<Evaluation> {
    let (sma20, sma50, then, ret60) = (s.sma20?, s.sma50?, s.sma50_10_ago?, s.ret60?);
    let (l20, _) = s.l20?;
    let (high3, _) = highest_high(bars, CLIMAX_RECENT_BARS)?;
    let c = s.close;
    let climax = climactic_bar(bars, false);
    let overbought = s.rsi14.is_some_and(|r| r >= CLIMAX_RSI_OVERBOUGHT)
        || s.bollinger_20.is_some_and(|b| b >= CLIMAX_BOLLINGER_BAND);
    let checks = vec![
        ("sma50_falling", sma50 < then),
        ("ret60_negative", ret60 < Decimal::ZERO),
        ("close_near_sma50", c <= CLIMAX_SHORT_MAX_TO_SMA50 * sma50),
        ("spiked", c - l20 >= CLIMAX_FLUSH_ATR * atr),
        ("overbought", overbought),
        ("climax_volume", climax.is_some()),
        ("closes_down", c < s.open),
        ("closes_lower_half", c + c <= s.high + s.low),
    ];
    let mut evidence = BTreeMap::from([
        ("close", c),
        ("open", s.open),
        ("high", s.high),
        ("low", s.low),
        ("sma20", sma20),
        ("sma50", sma50),
        ("sma50_10_ago", then),
        ("ret60", ret60),
        ("atr14", atr),
        ("close_to_sma50", c.checked_div(sma50)?),
        ("l20", l20),
        ("flush_atr", in_atr(c - l20, atr)?),
        ("high_3", high3),
    ]);
    climax_evidence(&mut evidence, s, climax);
    let invalidation = (high3 + STOP_BUFFER_ATR * atr).max(c + CLIMAX_MIN_STOP_ATR * atr);
    let setup = setup(
        SetupName::ClimaxTop,
        c,
        high3,
        "high_3",
        invalidation,
        sma20,
        evidence,
    );
    Some(Evaluation { checks, setup })
}

fn climax_evidence(
    evidence: &mut BTreeMap<&'static str, Decimal>,
    s: &Structure,
    climax: Option<(usize, Decimal)>,
) {
    if let Some(r) = s.rsi14 {
        evidence.insert("rsi14", r);
    }
    if let Some(b) = s.bollinger_20 {
        evidence.insert("bollinger_20", b);
    }
    if let Some((ago, ratio)) = climax {
        evidence.insert("climax_bar_ago", Decimal::from(ago));
        evidence.insert(CLIMAX_VOLUME_RATIO, ratio);
    }
}

/// The manager's and the gate's own limits, which a detected setup must
/// meet before it may become a candidate. Operating thresholds, from env
/// (`IDEA_SWING_LEVEL_MAX_DIST_PCT`, `IDEA_SWING_MIN_GEOMETRY_RR`,
/// `IDEA_SWING_MIN_STOP_ATR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The level's distance from the close, at most, in percent (5).
    pub level_max_dist_pct: Decimal,
    /// Reward to risk from the setup's own geometry, at least (1.5).
    pub min_geometry_rr: Decimal,
    /// The invalidation's distance from the close, at least, in ATRs (0.5).
    pub min_stop_atr: Decimal,
}

/// A setup that met every limit, with the numbers it was judged on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    pub setup: Setup,
    /// `reward / risk` from `trade_idea::geometry(side, close, invalidation,
    /// target_ref)`.
    pub geometry_rr: Decimal,
    /// `|level − close| / close x 100`.
    pub level_dist_pct: Decimal,
    /// `|close − invalidation| / ATR`.
    pub stop_atr: Decimal,
}

/// Holds `setup` to `limits`, measured from the session `close` with the
/// gate's ATR, in the spec's order; the first failure is the reason:
/// 1. `level_too_far` when `|level − close| / close x 100` is above
///    `level_max_dist_pct` (exactly the maximum passes, as the gate's entry
///    band); a non-positive close fails here too, having no distance;
/// 2. `geometry_rr_below_floor` when `trade_idea::geometry` finds the stop
///    or target on the wrong side of the close (`None`), or `reward / risk`
///    is below `min_geometry_rr` (exactly the floor passes, as the gate);
/// 3. `stop_too_tight` when the risk is under `min_stop_atr x atr` (exactly
///    the floor passes, as the gate's noise stop), or the ATR is not
///    positive (a stop cannot be weighed against it).
pub fn admit(
    setup: Setup,
    close: Decimal,
    atr: Decimal,
    limits: &Limits,
) -> Result<Admitted, &'static str> {
    if close <= Decimal::ZERO {
        return Err(drop_reason::LEVEL_TOO_FAR);
    }
    let level_dist_pct = (setup.level - close)
        .abs()
        .checked_div(close)
        .and_then(|r| r.checked_mul(Decimal::ONE_HUNDRED))
        .ok_or(drop_reason::LEVEL_TOO_FAR)?;
    if level_dist_pct > limits.level_max_dist_pct {
        return Err(drop_reason::LEVEL_TOO_FAR);
    }
    let (risk, reward) = trade_idea::geometry(
        setup.direction(),
        close,
        setup.invalidation,
        setup.target_ref,
    )
    .ok_or(drop_reason::GEOMETRY_RR_BELOW_FLOOR)?;
    let geometry_rr = reward
        .checked_div(risk)
        .ok_or(drop_reason::GEOMETRY_RR_BELOW_FLOOR)?;
    if geometry_rr < limits.min_geometry_rr {
        return Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR);
    }
    if atr <= Decimal::ZERO || risk < limits.min_stop_atr * atr {
        return Err(drop_reason::STOP_TOO_TIGHT);
    }
    let stop_atr = risk.checked_div(atr).ok_or(drop_reason::STOP_TOO_TIGHT)?;
    Ok(Admitted {
        setup,
        geometry_rr,
        level_dist_pct,
        stop_atr,
    })
}

/// One symbol's outcome: its best admitted setup, or why it has none.
/// `matched` is every armed setup whose pattern fired, in arming order,
/// before shortability and the limits (`rank_facts.setups_matched`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Admitted {
        best: Admitted,
        score: Decimal,
        matched: Vec<SetupName>,
    },
    Dropped {
        reason: &'static str,
        matched: Vec<SetupName>,
    },
}

/// Picks one setup for a symbol (plan item 10):
/// 1. detect every armed setup (patterns only), in `armed` order, which is
///    `IDEA_SWING_SETUPS` order: these are `matched`;
/// 2. keep a short only when `shortable == Some(true)` (unknown or false
///    discards it);
/// 3. nothing matched: `no_setup`; every match a discarded short:
///    `short_not_shortable`;
/// 4. [`admit`] the rest at the session close with the structure's ATR; if
///    none passes, the reason is the first failing limit of the first
///    remaining setup in `armed` order;
/// 5. otherwise the admitted setup with the highest `score`, a tie going to
///    the earlier in `armed`.
///
/// `s` must be [`structure`]`(bars)`. A repeated name in `armed` counts
/// once (config validation refuses repeats anyway).
pub fn choose(
    bars: &[DailyBar],
    s: &Structure,
    armed: &[SetupName],
    shortable: Option<bool>,
    limits: &Limits,
    score: impl Fn(&Admitted) -> Decimal,
) -> Choice {
    let mut seen: Vec<SetupName> = Vec::with_capacity(armed.len());
    let mut detected = Vec::new();
    for name in armed {
        if seen.contains(name) {
            continue;
        }
        seen.push(*name);
        if let Some(setup) = detect(*name, bars, s) {
            detected.push(setup);
        }
    }
    let atr = s.atr14.unwrap_or(Decimal::ZERO);
    select(detected, shortable, s.close, atr, limits, score)
}

/// Steps 2 to 5 of [`choose`], on setups already detected in arming order.
fn select(
    detected: Vec<Setup>,
    shortable: Option<bool>,
    close: Decimal,
    atr: Decimal,
    limits: &Limits,
    score: impl Fn(&Admitted) -> Decimal,
) -> Choice {
    let matched: Vec<SetupName> = detected.iter().map(|s| s.name).collect();
    if detected.is_empty() {
        return Choice::Dropped {
            reason: drop_reason::NO_SETUP,
            matched,
        };
    }
    let remaining: Vec<Setup> = detected
        .into_iter()
        .filter(|s| s.direction() == Direction::Long || shortable == Some(true))
        .collect();
    if remaining.is_empty() {
        return Choice::Dropped {
            reason: drop_reason::SHORT_NOT_SHORTABLE,
            matched,
        };
    }
    let mut first_failure: Option<&'static str> = None;
    let mut best: Option<(Admitted, Decimal)> = None;
    for setup in remaining {
        match admit(setup, close, atr, limits) {
            Err(reason) => {
                first_failure.get_or_insert(reason);
            }
            Ok(admitted) => {
                let sc = score(&admitted);
                let better = match &best {
                    Some((_, top)) => sc > *top,
                    None => true,
                };
                if better {
                    best = Some((admitted, sc));
                }
            }
        }
    }
    match best {
        Some((best, score)) => Choice::Admitted {
            best,
            score,
            matched,
        },
        None => Choice::Dropped {
            // Every remaining setup failed a limit, so a reason is recorded.
            reason: first_failure.unwrap_or(drop_reason::NO_SETUP),
            matched,
        },
    }
}

/// Synthetic daily-bar series for the swing tests, built in code. They are
/// not captured frames and stand in for no vendor payload: each is shaped
/// so one setup's pattern holds with margin on every rule. 80 bars each,
/// `IDEA_BARS_LOOKBACK`'s default, so the ATR is the one the gate would see
/// on the same count. The numbers quoted were computed independently from
/// the same definitions and are pinned by the tests.
#[cfg(test)]
pub(crate) mod fixtures {
    use chrono::NaiveDate;
    use context_sources::DailyBar;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    /// Every fixture's length.
    pub(crate) const BARS: usize = 80;
    /// The price mirror that turns a long fixture into its short:
    /// `p -> MIRROR - p`, high and low swapped.
    pub(crate) const MIRROR: Decimal = dec!(200);
    /// Every bar's volume unless a fixture says otherwise.
    pub(crate) const VOLUME: Decimal = dec!(1000000);

    /// Bar `i`, its session `i` days after 2026-01-01.
    pub(crate) fn bar(
        i: usize,
        open: Decimal,
        high: Decimal,
        low: Decimal,
        close: Decimal,
        volume: Decimal,
    ) -> DailyBar {
        DailyBar {
            symbol: "T".into(),
            session: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap() + chrono::Days::new(i as u64),
            open,
            high,
            low,
            close,
            volume,
            vwap: None,
            trades: None,
        }
    }

    /// Bars from closes: each opens at the previous close (the first at its
    /// own), with `high = max(open, close) + up_wick` and
    /// `low = min(open, close) - down_wick`, at [`VOLUME`].
    pub(crate) fn series(
        closes: &[Decimal],
        up_wick: Decimal,
        down_wick: Decimal,
    ) -> Vec<DailyBar> {
        let mut prev: Option<Decimal> = None;
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let o = prev.unwrap_or(c);
                prev = Some(c);
                bar(i, o, o.max(c) + up_wick, o.min(c) - down_wick, c, VOLUME)
            })
            .collect()
    }

    /// The price mirror of `bars` about [`MIRROR`]: every long pattern
    /// becomes its short mirror, with the same true ranges (so the same
    /// ATR), the same volumes, gains and losses swapped (RSI -> 100 - RSI)
    /// and the Bollinger position negated.
    pub(crate) fn reflect(bars: &[DailyBar]) -> Vec<DailyBar> {
        bars.iter()
            .map(|b| DailyBar {
                open: MIRROR - b.open,
                high: MIRROR - b.low,
                low: MIRROR - b.high,
                close: MIRROR - b.close,
                ..b.clone()
            })
            .collect()
    }

    fn ramp(start: Decimal, step: Decimal, n: usize) -> Vec<Decimal> {
        (0..n).map(|i| start + step * Decimal::from(i)).collect()
    }

    /// `trend_pullback`. Bars 0-74 climb 0.1 a session from 90.0 to 97.4,
    /// bars 75-79 ease 0.2 a session to 96.4; a 1.0 wick both ways, and
    /// bar 70 (9 bars before the last) carries an extra 8-point upper wick
    /// to 106, the 20-bar high the pullback came from. Constant volume.
    ///
    /// SMA20 96.725 over SMA50 95.36 (94.45 ten bars back); ATR ≈ 2.424;
    /// the close 0.13 ATR under SMA20 and 3.96 ATR under the high; RSI ≈
    /// 52.7; volume ratio 1. Admitted at the defaults: level 0.34% away,
    /// reward to risk ≈ 5.8, stop ≈ 0.68 ATR.
    pub(crate) fn pullback() -> Vec<DailyBar> {
        let mut closes = ramp(dec!(90), dec!(0.1), 75);
        closes.extend(ramp(dec!(97.2), dec!(-0.2), 5));
        let mut bars = series(&closes, dec!(1), dec!(1));
        bars[70].high += dec!(8);
        bars
    }

    /// `base_break`. Bars 0-58 climb 0.12 a session from 90 to 96.96; bars
    /// 59-78, the base, swing in 1.5 steps between 97 and 103 (97, 98.5,
    /// 100, 101.5, 103, 101.5, ... ending 101.5); bar 79 closes at 103.6 on
    /// twice the volume. A 0.25 wick both ways.
    ///
    /// Base high 103.25, low 96.71 (3.8 ATR tall, ATR ≈ 1.728); the close
    /// 0.35 above the high (0.2 ATR, 0.34%); SMA50 ≈ 97.27; volume ratio 2.
    /// Admitted at the defaults: reward to risk ≈ 2.98, stop ≈ 1.2 ATR.
    pub(crate) fn base() -> Vec<DailyBar> {
        let mut closes = ramp(dec!(90), dec!(0.12), 59);
        let steps = [0, 1, 2, 3, 4, 3, 2, 1, 0, 1, 2, 3, 4, 3, 2, 1, 0, 1, 2, 3];
        closes.extend(
            steps
                .iter()
                .map(|k| dec!(97) + dec!(1.5) * Decimal::from(*k)),
        );
        closes.push(dec!(103.6));
        let mut bars = series(&closes, dec!(0.25), dec!(0.25));
        bars[79].volume = dec!(2) * VOLUME;
        bars
    }

    /// `climax_reversal`. Bars 0-73 climb 0.3 a session from 80 to 101.9;
    /// bars 74-78 fall 2 a session to 91.9, the last two (77, 78) on 2.5x
    /// volume; bar 79 opens at 91.7 and closes at 92.3, a reversal bar. A
    /// 0.3 wick both ways.
    ///
    /// SMA50 95.432 rising (93.35 ten bars back), 60-session return ≈ +7.7%;
    /// the close 0.967 x SMA50 and 7.0 ATR under the 20-bar high 102.2 (ATR
    /// ≈ 1.410); RSI ≈ 27.8, Bollinger ≈ -1.10; climactic down bars one and
    /// two bars back (volume ratios ≈ 2.33 and 2.5). Admitted at the
    /// defaults: level (the 3-bar low 91.4) 0.98% away, reward to risk
    /// ≈ 5.0 to SMA20 98.555, stop ≈ 0.89 ATR.
    pub(crate) fn climax() -> Vec<DailyBar> {
        let mut closes = ramp(dec!(80), dec!(0.3), 74);
        closes.extend(ramp(dec!(99.9), dec!(-2), 5));
        closes.push(dec!(92.3));
        let mut bars = series(&closes, dec!(0.3), dec!(0.3));
        bars[77].volume = dec!(2.5) * VOLUME;
        bars[78].volume = dec!(2.5) * VOLUME;
        bars[79] = bar(79, dec!(91.7), dec!(92.6), dec!(91.4), dec!(92.3), VOLUME);
        bars
    }

    /// Two setups at once, `trend_pullback` and `base_break`. Bars 0-58
    /// climb 0.1 a session from 90 to 95.8; bars 59-78 alternate 96.0 and
    /// 96.2; bar 79 closes at 96.4, just over the base high 96.3, with a
    /// long upper wick to 101.4 and exactly 1.5x volume (the one ratio both
    /// setups accept). Every bar has a 0.1 upper and a 2.0 lower wick, so
    /// the ATR (≈ 2.63) is wide against the tight closes.
    ///
    /// Both are admitted at the defaults: the pullback at reward to risk
    /// ≈ 1.64 (level 0.29% away), the break at ≈ 1.89 (level 0.10% away).
    pub(crate) fn cofire() -> Vec<DailyBar> {
        let mut closes = ramp(dec!(90), dec!(0.1), 59);
        closes.extend((0..20).map(|j| if j % 2 == 0 { dec!(96) } else { dec!(96.2) }));
        closes.push(dec!(96.4));
        let mut bars = series(&closes, dec!(0.1), dec!(2));
        bars[79].high = dec!(101.4);
        bars[79].volume = dec!(1.5) * VOLUME;
        bars
    }

    /// Nothing: 80 bars at 100 with a 1.0 wick both ways.
    pub(crate) fn flat() -> Vec<DailyBar> {
        series(&[dec!(100); BARS], dec!(1), dec!(1))
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    const ALL: [SetupName; 6] = SetupName::ALL;

    fn limits() -> Limits {
        Limits {
            level_max_dist_pct: dec!(5),
            min_geometry_rr: dec!(1.5),
            min_stop_atr: dec!(0.5),
        }
    }

    /// The rules of `name` that failed, by name, in rule order.
    fn failing(name: SetupName, bars: &[DailyBar], s: &Structure) -> Vec<&'static str> {
        let e = evaluate(name, bars, s).expect("every input present");
        e.checks
            .iter()
            .filter(|(_, held)| !held)
            .map(|(rule, _)| *rule)
            .collect()
    }

    /// Asserts that exactly `rule` of `name` fails, so it does not fire.
    fn only_fails(name: SetupName, bars: &[DailyBar], s: &Structure, rule: &str) {
        assert_eq!(failing(name, bars, s), [rule], "{name:?}");
        assert_eq!(detect(name, bars, s), None, "{name:?} fired without {rule}");
    }

    /// The setups whose pattern is present.
    fn fired(bars: &[DailyBar]) -> Vec<SetupName> {
        let s = structure(bars);
        ALL.into_iter()
            .filter(|n| detect(*n, bars, &s).is_some())
            .collect()
    }

    fn atr(s: &Structure) -> Decimal {
        s.atr14.unwrap()
    }

    /// `(close_last / close_{last-n} - 1) x 100`, written out.
    fn ret_written_out(bars: &[DailyBar], n: usize) -> Option<Decimal> {
        let base = bars[bars.len() - 1 - n].close;
        Some((bars[bars.len() - 1].close / base - Decimal::ONE) * Decimal::ONE_HUNDRED)
    }

    // --- structure ---------------------------------------------------------

    #[test]
    fn structure_reads_the_last_bar_and_every_window() {
        let bars = pullback();
        let s = structure(&bars);
        assert_eq!(
            (s.close, s.open, s.high, s.low),
            (dec!(96.4), dec!(96.6), dec!(97.6), dec!(95.4))
        );
        // SMA20: bars 60-74 close 96.0..97.4 (sum 1450.5), bars 75-79 close
        // 97.2, 97.0, 96.8, 96.6, 96.4 (sum 484.0): 1934.5 / 20 = 96.725.
        assert_eq!(s.sma20, Some(dec!(96.725)));
        // SMA50: bars 30-74 close 93.0..97.4 (sum 4284) + 484 = 4768 / 50.
        assert_eq!(s.sma50, Some(dec!(95.36)));
        // Ten back, bars 20-69 close 92.0..96.9: mean 94.45.
        assert_eq!(s.sma50_10_ago, Some(dec!(94.45)));
        assert_eq!(s.sma50_slope_10, Some(dec!(0.91)));
        // Bar 70's wick: 97.0 + 1 + 8 = 106, nine bars before the last.
        assert_eq!(s.h20, Some((dec!(106), 9)));
        // Bar 60 opens at 95.9, the window's lowest open or close: 95.9 - 1.
        assert_eq!(s.l20, Some((dec!(94.9), 19)));
        // ret20 against bar 59's 95.9, ret60 against bar 19's 91.9.
        assert_eq!(s.ret20, ret_written_out(&bars, 20));
        assert_eq!(s.ret60, ret_written_out(&bars, 60));
        assert_eq!(s.volume_ratio_20, Some(dec!(1)));
        // The screener's own numbers, unchanged.
        assert_eq!(s.atr14, screener::atr_14(&bars));
        assert_eq!(s.atr_pct, screener::atr_14_pct(&bars));
        assert_eq!(s.rsi14, screener::rsi_14(&bars));
        assert_eq!(s.bollinger_20, screener::bollinger_position(&bars, 20));
        assert_eq!(atr(&s).round_dp(4), dec!(2.4243));
        assert_eq!(s.rsi14.unwrap().round_dp(4), dec!(52.7139));
    }

    #[test]
    fn short_history_leaves_the_long_windows_empty() {
        let bars = &pullback()[..55];
        let s = structure(bars);
        assert!(s.sma50.is_some());
        assert_eq!(s.sma50_10_ago, None);
        assert_eq!(s.sma50_slope_10, None);
        assert_eq!(s.ret60, None);
        // Patterns needing the slope or ret60 cannot be judged.
        for name in [
            SetupName::TrendPullback,
            SetupName::RallyToResistance,
            SetupName::ClimaxReversal,
            SetupName::ClimaxTop,
        ] {
            assert!(evaluate(name, bars, &s).is_none(), "{name:?}");
        }
    }

    #[test]
    fn no_bars_is_an_empty_structure_and_fires_nothing() {
        let s = structure(&[]);
        assert_eq!(s, Structure::default());
        for name in ALL {
            assert_eq!(detect(name, &[], &s), None);
        }
        assert_eq!(
            choose(&[], &s, &ALL, Some(true), &limits(), |_| Decimal::ZERO),
            Choice::Dropped {
                reason: drop_reason::NO_SETUP,
                matched: vec![]
            }
        );
    }

    #[test]
    fn no_positive_atr_fires_nothing() {
        let bars = pullback();
        let mut s = structure(&bars);
        s.atr14 = Some(Decimal::ZERO);
        assert_eq!(detect(SetupName::TrendPullback, &bars, &s), None);
        s.atr14 = None;
        assert_eq!(detect(SetupName::TrendPullback, &bars, &s), None);
    }

    // --- each fixture fires its setup, and its mirror the mirrored short ---

    #[test]
    fn each_fixture_fires_exactly_its_setup() {
        assert_eq!(fired(&pullback()), [SetupName::TrendPullback]);
        assert_eq!(fired(&reflect(&pullback())), [SetupName::RallyToResistance]);
        assert_eq!(fired(&base()), [SetupName::BaseBreak]);
        assert_eq!(fired(&reflect(&base())), [SetupName::BaseBreakdown]);
        assert_eq!(fired(&climax()), [SetupName::ClimaxReversal]);
        assert_eq!(fired(&reflect(&climax())), [SetupName::ClimaxTop]);
        assert_eq!(
            fired(&cofire()),
            [SetupName::TrendPullback, SetupName::BaseBreak]
        );
        assert_eq!(fired(&flat()), []);
    }

    #[test]
    fn a_short_is_its_long_mirrored() {
        for (long, short, bars) in [
            (
                SetupName::TrendPullback,
                SetupName::RallyToResistance,
                pullback(),
            ),
            (SetupName::BaseBreak, SetupName::BaseBreakdown, base()),
            (SetupName::ClimaxReversal, SetupName::ClimaxTop, climax()),
        ] {
            let l = detect(long, &bars, &structure(&bars)).unwrap();
            let mirrored = reflect(&bars);
            let s = detect(short, &mirrored, &structure(&mirrored)).unwrap();
            let m = |x: Decimal| (MIRROR - x).round_dp(12);
            assert_eq!(s.level.round_dp(12), m(l.level), "{short:?} level");
            assert_eq!(s.invalidation.round_dp(12), m(l.invalidation), "{short:?}");
            assert_eq!(s.target_ref.round_dp(12), m(l.target_ref), "{short:?}");
            assert_eq!(
                s.level_kind == l.level_kind,
                long == SetupName::TrendPullback
            );
            assert_eq!(s.direction(), Direction::Short);
            assert_eq!(l.direction(), Direction::Long);
        }
    }

    #[test]
    fn every_setup_names_its_levels_and_evidence() {
        let bars = pullback();
        let s = structure(&bars);
        let p = detect(SetupName::TrendPullback, &bars, &s).unwrap();
        assert_eq!((p.level, p.level_kind), (dec!(96.725), "sma20"));
        assert_eq!(p.entry_zone, (dec!(96.4), dec!(96.725)));
        assert_eq!(p.target_ref, dec!(106));
        // min(L5 95.4, SMA50 95.36) - 0.25 ATR
        assert_eq!(p.invalidation, dec!(95.36) - dec!(0.25) * atr(&s));
        assert_eq!(p.evidence["h20_bars_ago"], dec!(9));
        assert_eq!(p.evidence["low_5"], dec!(95.4));
        assert_eq!(p.evidence["close"], dec!(96.4));
        assert_eq!(p.evidence["volume_ratio_20"], dec!(1));

        let bars = base();
        let s = structure(&bars);
        let b = detect(SetupName::BaseBreak, &bars, &s).unwrap();
        assert_eq!((b.level, b.level_kind), (dec!(103.25), "base_high"));
        assert_eq!(b.entry_zone, (dec!(103.25), dec!(103.6)));
        assert_eq!(b.invalidation, dec!(103.25) - atr(&s));
        // height 103.25 - 96.71 = 6.54 > 2 ATR, so the target is a height up
        assert_eq!(b.target_ref, dec!(109.79));
        assert_eq!(b.evidence["base_low"], dec!(96.71));
        // 0.35 / 103.25 x 100
        assert_eq!(b.evidence["break_pct"].round_dp(6), dec!(0.338983));

        let bars = climax();
        let s = structure(&bars);
        let c = detect(SetupName::ClimaxReversal, &bars, &s).unwrap();
        assert_eq!((c.level, c.level_kind), (dec!(91.4), "low_3"));
        assert_eq!(c.entry_zone, (dec!(91.4), dec!(92.3)));
        assert_eq!(c.target_ref, dec!(98.555));
        // min(91.4 - 0.25 ATR, 92.3 - 0.5 ATR): the 3-bar low's is lower.
        assert_eq!(c.invalidation, dec!(91.4) - dec!(0.25) * atr(&s));
        // The most recent climactic bar: one bar back, 2.5M over a mean
        // that holds one other 2.5M day, 21.5M / 20: 2.5 / 1.075.
        assert_eq!(c.evidence["climax_bar_ago"], dec!(1));
        assert_eq!(
            c.evidence["climax_volume_ratio"].round_dp(6),
            dec!(2.325581)
        );

        let mirrored = reflect(&climax());
        let s = structure(&mirrored);
        let t = detect(SetupName::ClimaxTop, &mirrored, &s).unwrap();
        assert_eq!((t.level, t.level_kind), (dec!(108.6), "high_3"));
        let mirrored = reflect(&base());
        let s = structure(&mirrored);
        let d = detect(SetupName::BaseBreakdown, &mirrored, &s).unwrap();
        assert_eq!((d.level, d.level_kind), (dec!(96.75), "base_low"));
        assert_eq!(d.entry_zone, (dec!(96.4), dec!(96.75)));
    }

    // --- trend_pullback: one mutation per rule --------------------------

    #[test]
    fn trend_pullback_fails_on_each_rule_alone() {
        use SetupName::TrendPullback as P;
        let bars = pullback();
        let s0 = structure(&bars);
        let a = atr(&s0);
        assert_eq!(failing(P, &bars, &s0), Vec::<&str>::new());

        let mut s = s0.clone();
        s.sma20 = s.sma50; // trend: SMA20 no longer over SMA50
        only_fails(P, &bars, &s, "sma20_above_sma50");

        let mut s = s0.clone();
        s.sma50_10_ago = s.sma50; // trend: SMA50 flat over 10 bars
        only_fails(P, &bars, &s, "sma50_rising");

        let mut s = s0.clone();
        s.close = dec!(95.35); // a cent under SMA50 95.36
        only_fails(P, &bars, &s, "close_at_or_above_sma50");

        let mut s = s0.clone();
        s.sma20 = Some(s.close + dec!(1.6) * a); // the close 1.6 ATR under SMA20
        only_fails(P, &bars, &s, "close_not_far_below_sma20");

        let mut s = s0.clone();
        s.close = dec!(96.725) + dec!(0.6) * a; // 0.6 ATR over SMA20
        only_fails(P, &bars, &s, "close_not_far_above_sma20");

        let mut s = s0.clone();
        s.h20 = Some((dec!(106), 15)); // the high is 15 bars old
        only_fails(P, &bars, &s, "h20_recent");

        let mut s = s0.clone();
        s.h20 = Some((s.close + dec!(0.9) * a, 9)); // 0.9 ATR of room
        only_fails(P, &bars, &s, "room_to_h20");

        let mut s = s0.clone();
        s.rsi14 = Some(dec!(34.99));
        only_fails(P, &bars, &s, "rsi_not_weak");

        let mut s = s0.clone();
        s.volume_ratio_20 = Some(dec!(1.51));
        only_fails(P, &bars, &s, "volume_quiet");
    }

    #[test]
    fn trend_pullback_fails_on_one_changed_bar() {
        use SetupName::TrendPullback as P;
        // The spike 15 bars back (bar 64) instead of 9: still the 20-bar
        // high, but too old.
        let mut bars = pullback();
        bars[70].high -= dec!(8);
        bars[64].high += dec!(8);
        only_fails(P, &bars, &structure(&bars), "h20_recent");
        // 14 bars back is still recent.
        let mut bars = pullback();
        bars[70].high -= dec!(8);
        bars[65].high += dec!(8);
        assert!(detect(P, &bars, &structure(&bars)).is_some());

        // No spike: the 20-bar high is 98.4, 2.0 over the close, under the
        // ATR the spike no longer widens.
        let mut bars = pullback();
        bars[70].high -= dec!(8);
        only_fails(P, &bars, &structure(&bars), "room_to_h20");

        // Heavy volume today: 1.6x.
        let mut bars = pullback();
        bars[79].volume = dec!(1.6) * VOLUME;
        only_fails(P, &bars, &structure(&bars), "volume_quiet");
        // 1.5x is still quiet.
        bars[79].volume = dec!(1.5) * VOLUME;
        assert!(detect(P, &bars, &structure(&bars)).is_some());
    }

    #[test]
    fn trend_pullback_band_edges_are_inclusive() {
        use SetupName::TrendPullback as P;
        let bars = pullback();
        let mut s = structure(&bars);
        s.atr14 = Some(dec!(2)); // round numbers: 0.5 ATR = 1, 1.5 ATR = 3
        s.sma20 = Some(s.close - dec!(1)); // exactly +0.5 ATR over SMA20
        assert!(detect(P, &bars, &s).is_some());
        s.sma20 = Some(s.close - dec!(1.0001));
        only_fails(P, &bars, &s, "close_not_far_above_sma20");
        s.sma20 = Some(s.close + dec!(3)); // exactly -1.5 ATR under SMA20
        assert!(detect(P, &bars, &s).is_some());
        s.sma20 = Some(s.close + dec!(3.0001));
        only_fails(P, &bars, &s, "close_not_far_below_sma20");
        let mut s = structure(&bars);
        s.rsi14 = Some(dec!(35));
        assert!(detect(P, &bars, &s).is_some());
        s.h20 = Some((dec!(106), 14));
        assert!(detect(P, &bars, &s).is_some());
    }

    // --- rally_to_resistance -------------------------------------------

    #[test]
    fn rally_to_resistance_fails_on_each_rule_alone() {
        use SetupName::RallyToResistance as R;
        let bars = reflect(&pullback());
        let s0 = structure(&bars);
        let a = atr(&s0);
        // The mirror: close 103.6, SMA20 103.275, SMA50 104.64 (105.55 ten
        // back), the 20-bar low 94 nine bars back.
        assert_eq!(s0.sma50, Some(dec!(104.64)));
        assert_eq!(s0.l20, Some((dec!(94), 9)));
        assert_eq!(failing(R, &bars, &s0), Vec::<&str>::new());

        let mut s = s0.clone();
        s.sma20 = s.sma50;
        only_fails(R, &bars, &s, "sma20_below_sma50");

        let mut s = s0.clone();
        s.sma50_10_ago = s.sma50;
        only_fails(R, &bars, &s, "sma50_falling");

        let mut s = s0.clone();
        s.close = dec!(104.65);
        only_fails(R, &bars, &s, "close_at_or_below_sma50");

        let mut s = s0.clone();
        s.close = dec!(103.275) - dec!(0.6) * a;
        only_fails(R, &bars, &s, "close_not_far_below_sma20");

        let mut s = s0.clone();
        s.sma20 = Some(s.close - dec!(1.6) * a);
        only_fails(R, &bars, &s, "close_not_far_above_sma20");

        let mut s = s0.clone();
        s.l20 = Some((dec!(94), 15));
        only_fails(R, &bars, &s, "l20_recent");

        let mut s = s0.clone();
        s.l20 = Some((s.close - dec!(0.9) * a, 9));
        only_fails(R, &bars, &s, "room_to_l20");

        let mut s = s0.clone();
        s.rsi14 = Some(dec!(65.01));
        only_fails(R, &bars, &s, "rsi_not_strong");
        s.rsi14 = Some(dec!(65));
        assert!(detect(R, &bars, &s).is_some());

        // A bar: heavy volume today.
        let mut heavy = pullback();
        heavy[79].volume = dec!(1.6) * VOLUME;
        let heavy = reflect(&heavy);
        only_fails(R, &heavy, &structure(&heavy), "volume_quiet");
    }

    // --- base_break / base_breakdown --------------------------------------

    #[test]
    fn base_break_fails_on_each_rule_alone() {
        use SetupName::BaseBreak as B;
        let bars = base();
        let s0 = structure(&bars);
        let a = atr(&s0);
        assert_eq!(failing(B, &bars, &s0), Vec::<&str>::new());

        // A bar: one base bar's low at 85 makes the base 18.25 tall, over
        // 6 ATR even with that bar's own true range in the ATR.
        let mut tall = base();
        tall[60].low = dec!(85);
        only_fails(B, &tall, &structure(&tall), "base_tight");

        let mut s = s0.clone();
        s.close = dec!(103.25); // at the base high, not above it
        only_fails(B, &bars, &s, "close_above_base");

        let mut s = s0.clone();
        s.close = dec!(103.25) + dec!(1.1) * a; // chasing: 1.1 ATR over
        only_fails(B, &bars, &s, "break_within_atr");

        // With a wide ATR the 5% cap binds: 5.1% over (and under 1 ATR).
        let mut s = s0.clone();
        s.atr14 = Some(dec!(10));
        s.close = dec!(103.25) * dec!(1.051);
        only_fails(B, &bars, &s, "break_within_pct");
        s.close = dec!(103.25) * dec!(1.05); // exactly 5% passes
        assert!(detect(B, &bars, &s).is_some());

        let mut s = s0.clone();
        s.sma50 = Some(s.close + dec!(0.01));
        only_fails(B, &bars, &s, "close_at_or_above_sma50");

        // A bar: today on 1.4x volume.
        let mut quiet = base();
        quiet[79].volume = dec!(1.4) * VOLUME;
        only_fails(B, &quiet, &structure(&quiet), "volume_expanding");
        quiet[79].volume = dec!(1.5) * VOLUME; // 1.5x is enough
        assert!(detect(B, &quiet, &structure(&quiet)).is_some());
    }

    #[test]
    fn base_breakdown_fails_on_each_rule_alone() {
        use SetupName::BaseBreakdown as D;
        let bars = reflect(&base());
        let s0 = structure(&bars);
        let a = atr(&s0);
        // The mirror: base low 96.75, base high 103.29, close 96.4.
        assert_eq!(failing(D, &bars, &s0), Vec::<&str>::new());

        let mut tall = base();
        tall[60].low = dec!(85);
        let tall = reflect(&tall);
        only_fails(D, &tall, &structure(&tall), "base_tight");

        let mut s = s0.clone();
        s.close = dec!(96.75);
        only_fails(D, &bars, &s, "close_below_base");

        let mut s = s0.clone();
        s.close = dec!(96.75) - dec!(1.1) * a;
        only_fails(D, &bars, &s, "break_within_atr");

        let mut s = s0.clone();
        s.atr14 = Some(dec!(10));
        s.close = dec!(96.75) * dec!(0.949);
        only_fails(D, &bars, &s, "break_within_pct");
        s.close = dec!(96.75) * dec!(0.95);
        assert!(detect(D, &bars, &s).is_some());

        let mut s = s0.clone();
        s.sma50 = Some(s.close - dec!(0.01));
        only_fails(D, &bars, &s, "close_at_or_below_sma50");

        let mut quiet = base();
        quiet[79].volume = dec!(1.4) * VOLUME;
        let quiet = reflect(&quiet);
        only_fails(D, &quiet, &structure(&quiet), "volume_expanding");
    }

    #[test]
    fn a_base_needs_twenty_bars_before_today() {
        let bars = base();
        let tail = &bars[59..80]; // the base and today: exactly enough
        assert_eq!(base_range(tail), Some((dec!(103.25), dec!(96.71))));
        assert_eq!(base_range(&tail[1..]), None);
        assert_eq!(base_range(&[]), None);
    }

    // --- climax_reversal / climax_top --------------------------------------

    #[test]
    fn climax_reversal_fails_on_each_rule_alone() {
        use SetupName::ClimaxReversal as C;
        let bars = climax();
        let s0 = structure(&bars);
        let a = atr(&s0);
        assert_eq!(failing(C, &bars, &s0), Vec::<&str>::new());

        let mut s = s0.clone();
        s.sma50_10_ago = s.sma50;
        only_fails(C, &bars, &s, "sma50_rising");

        let mut s = s0.clone();
        s.ret60 = Some(Decimal::ZERO); // flat over 60 sessions is not up
        only_fails(C, &bars, &s, "ret60_positive");

        let mut s = s0.clone();
        s.sma50 = Some(s.close / dec!(0.94)); // the close 0.94 x SMA50
        only_fails(C, &bars, &s, "close_near_sma50");

        let mut s = s0.clone();
        s.h20 = Some((s.close + dec!(2.9) * a, 5));
        only_fails(C, &bars, &s, "flushed");

        // Neither oversold arm: RSI 31 and a Bollinger position of -0.9.
        let mut s = s0.clone();
        s.rsi14 = Some(dec!(31));
        s.bollinger_20 = Some(dec!(-0.9));
        only_fails(C, &bars, &s, "oversold");

        let mut s = s0.clone();
        s.open = s.close + dec!(0.01); // today closed under its open
        only_fails(C, &bars, &s, "closes_up");

        let mut s = s0.clone();
        s.high = s.close + dec!(2); // midpoint 92.85, over the close
        only_fails(C, &bars, &s, "closes_upper_half");

        // Bars: the two heavy days at normal volume.
        let mut calm = climax();
        calm[77].volume = VOLUME;
        calm[78].volume = VOLUME;
        only_fails(C, &calm, &structure(&calm), "climax_volume");
    }

    #[test]
    fn climax_reversal_oversold_is_either_arm() {
        use SetupName::ClimaxReversal as C;
        let bars = climax();
        let s0 = structure(&bars);
        let mut s = s0.clone();
        s.rsi14 = Some(dec!(31)); // the Bollinger arm alone (-1.10)
        assert!(detect(C, &bars, &s).is_some());
        let mut s = s0.clone();
        s.bollinger_20 = Some(dec!(-0.9)); // the RSI arm alone (27.8)
        assert!(detect(C, &bars, &s).is_some());
        s.bollinger_20 = None; // flat closes have no band; RSI suffices
        assert!(detect(C, &bars, &s).is_some());
        let mut s = s0.clone();
        s.rsi14 = Some(dec!(30));
        s.bollinger_20 = Some(dec!(-1)); // both edges inclusive
        assert!(detect(C, &bars, &s).is_some());
        s.rsi14 = Some(dec!(30.01));
        assert!(detect(C, &bars, &s).is_some());
        s.bollinger_20 = Some(dec!(-0.99));
        only_fails(C, &bars, &s, "oversold");
    }

    #[test]
    fn the_climactic_bar_is_a_heavy_move_against_the_trend_in_the_last_three() {
        use SetupName::ClimaxReversal as C;
        // Heavy volume three bars back (bar 76, a down bar) is too old.
        let mut old = climax();
        old[77].volume = VOLUME;
        old[78].volume = VOLUME;
        old[76].volume = dec!(2.5) * VOLUME;
        only_fails(C, &old, &structure(&old), "climax_volume");
        // Two bars back alone is in the window.
        let mut two = climax();
        two[78].volume = VOLUME;
        assert!(detect(C, &two, &structure(&two)).is_some());
        // Heavy volume today, an up day, is not a climactic down bar.
        let mut today = climax();
        today[77].volume = VOLUME;
        today[78].volume = VOLUME;
        today[79].volume = dec!(2.5) * VOLUME;
        only_fails(C, &today, &structure(&today), "climax_volume");
        // A ratio of exactly 1.5 counts: bar 78 at 1.5M over 1.0M days.
        let mut edge = climax();
        edge[77].volume = VOLUME;
        edge[78].volume = dec!(1.5) * VOLUME;
        assert!(detect(C, &edge, &structure(&edge)).is_some());
    }

    #[test]
    fn climax_top_fails_on_each_rule_alone() {
        use SetupName::ClimaxTop as T;
        let bars = reflect(&climax());
        let s0 = structure(&bars);
        let a = atr(&s0);
        assert_eq!(failing(T, &bars, &s0), Vec::<&str>::new());

        let mut s = s0.clone();
        s.sma50_10_ago = s.sma50;
        only_fails(T, &bars, &s, "sma50_falling");

        let mut s = s0.clone();
        s.ret60 = Some(Decimal::ZERO);
        only_fails(T, &bars, &s, "ret60_negative");

        let mut s = s0.clone();
        s.sma50 = Some(s.close / dec!(1.06));
        only_fails(T, &bars, &s, "close_near_sma50");

        let mut s = s0.clone();
        s.l20 = Some((s.close - dec!(2.9) * a, 5));
        only_fails(T, &bars, &s, "spiked");

        let mut s = s0.clone();
        s.rsi14 = Some(dec!(69));
        s.bollinger_20 = Some(dec!(0.9));
        only_fails(T, &bars, &s, "overbought");

        let mut s = s0.clone();
        s.open = s.close - dec!(0.01);
        only_fails(T, &bars, &s, "closes_down");

        let mut s = s0.clone();
        s.low = s.close - dec!(2);
        only_fails(T, &bars, &s, "closes_lower_half");

        let mut calm = climax();
        calm[77].volume = VOLUME;
        calm[78].volume = VOLUME;
        let calm = reflect(&calm);
        only_fails(T, &calm, &structure(&calm), "climax_volume");
    }

    // --- every inclusive pattern edge, exactly at it ----------------------

    /// Each inclusive rule fires exactly at its edge and not a step past it,
    /// long and short. ATRs are set to round numbers where an edge is a
    /// multiple of one, so the edge is exact.
    #[test]
    fn every_inclusive_pattern_edge_fires_exactly_at_it() {
        use SetupName::{
            BaseBreak as B, BaseBreakdown as D, ClimaxReversal as C, ClimaxTop as T,
            RallyToResistance as R, TrendPullback as P,
        };
        let step = dec!(0.0001);

        // trend_pullback: the close at SMA50 (95.36); 1 ATR of room to H20.
        let bars = pullback();
        let s0 = structure(&bars);
        let mut s = s0.clone();
        s.close = s.sma50.unwrap();
        assert!(detect(P, &bars, &s).is_some());
        s.close -= step;
        only_fails(P, &bars, &s, "close_at_or_above_sma50");
        let mut s = s0.clone();
        s.atr14 = Some(dec!(2));
        s.h20 = Some((s.close + dec!(2), 9));
        assert!(detect(P, &bars, &s).is_some());
        s.h20 = Some((s.close + dec!(2) - step, 9));
        only_fails(P, &bars, &s, "room_to_h20");

        // rally_to_resistance: the close at SMA50 (104.64); 1 ATR of room
        // to L20.
        let bars = reflect(&pullback());
        let s0 = structure(&bars);
        let mut s = s0.clone();
        s.close = s.sma50.unwrap();
        assert!(detect(R, &bars, &s).is_some());
        s.close += step;
        only_fails(R, &bars, &s, "close_at_or_below_sma50");
        let mut s = s0.clone();
        s.atr14 = Some(dec!(2));
        s.l20 = Some((s.close - dec!(2), 9));
        assert!(detect(R, &bars, &s).is_some());
        s.l20 = Some((s.close - dec!(2) + step, 9));
        only_fails(R, &bars, &s, "room_to_l20");

        // base_break: exactly 1 ATR over the base high 103.25; the close at
        // SMA50.
        let bars = base();
        let s0 = structure(&bars);
        let mut s = s0.clone();
        s.atr14 = Some(dec!(2));
        s.close = dec!(103.25) + dec!(2);
        assert!(detect(B, &bars, &s).is_some());
        s.close += step;
        only_fails(B, &bars, &s, "break_within_atr");
        let mut s = s0.clone();
        s.sma50 = Some(s.close);
        assert!(detect(B, &bars, &s).is_some());
        s.sma50 = Some(s.close + step);
        only_fails(B, &bars, &s, "close_at_or_above_sma50");

        // base_breakdown: exactly 1 ATR under the base low 96.75; the close
        // at SMA50.
        let bars = reflect(&base());
        let s0 = structure(&bars);
        let mut s = s0.clone();
        s.atr14 = Some(dec!(2));
        s.close = dec!(96.75) - dec!(2);
        assert!(detect(D, &bars, &s).is_some());
        s.close -= step;
        only_fails(D, &bars, &s, "break_within_atr");
        let mut s = s0.clone();
        s.sma50 = Some(s.close);
        assert!(detect(D, &bars, &s).is_some());
        s.sma50 = Some(s.close - step);
        only_fails(D, &bars, &s, "close_at_or_below_sma50");

        // climax_reversal: flushed exactly 3 ATR under H20; the close at
        // 0.95 x SMA50 (SMA50 96, close 91.2, still a reversal bar: open
        // 91.0, range 90.9 to 91.3); the close at its bar's midpoint.
        let bars = climax();
        let s0 = structure(&bars);
        let mut s = s0.clone();
        s.atr14 = Some(dec!(1));
        s.h20 = Some((s.close + dec!(3), 5));
        assert!(detect(C, &bars, &s).is_some());
        s.h20 = Some((s.close + dec!(3) - step, 5));
        only_fails(C, &bars, &s, "flushed");
        let mut s = s0.clone();
        s.sma50 = Some(dec!(96));
        (s.close, s.open, s.high, s.low) = (dec!(91.2), dec!(91), dec!(91.3), dec!(90.9));
        assert_eq!(CLIMAX_LONG_MIN_TO_SMA50 * dec!(96), s.close);
        assert!(detect(C, &bars, &s).is_some());
        s.close -= step;
        only_fails(C, &bars, &s, "close_near_sma50");
        let mut s = s0.clone();
        (s.high, s.low) = (s.close + dec!(1), s.close - dec!(1));
        assert!(detect(C, &bars, &s).is_some());
        s.high += step;
        only_fails(C, &bars, &s, "closes_upper_half");

        // climax_top: spiked exactly 3 ATR over L20; the close at 1.05 x
        // SMA50 (SMA50 104, close 109.2: open 109.4, range 109.1 to
        // 109.5); the close at its bar's midpoint.
        let bars = reflect(&climax());
        let s0 = structure(&bars);
        let mut s = s0.clone();
        s.atr14 = Some(dec!(1));
        s.l20 = Some((s.close - dec!(3), 5));
        assert!(detect(T, &bars, &s).is_some());
        s.l20 = Some((s.close - dec!(3) + step, 5));
        only_fails(T, &bars, &s, "spiked");
        let mut s = s0.clone();
        s.sma50 = Some(dec!(104));
        (s.close, s.open, s.high, s.low) = (dec!(109.2), dec!(109.4), dec!(109.5), dec!(109.1));
        assert_eq!(CLIMAX_SHORT_MAX_TO_SMA50 * dec!(104), s.close);
        assert!(detect(T, &bars, &s).is_some());
        s.close += step;
        only_fails(T, &bars, &s, "close_near_sma50");
        let mut s = s0.clone();
        (s.high, s.low) = (s.close + dec!(1), s.close - dec!(1));
        assert!(detect(T, &bars, &s).is_some());
        s.low -= step;
        only_fails(T, &bars, &s, "closes_lower_half");
    }

    // --- admit -------------------------------------------------------------

    const CLOSE: Decimal = dec!(100);
    const ATR: Decimal = dec!(2);

    /// A long setup judged at [`CLOSE`] with [`ATR`] in the tests below.
    fn long_setup(level: Decimal, invalidation: Decimal, target: Decimal) -> Setup {
        Setup {
            name: SetupName::TrendPullback,
            level,
            level_kind: "sma20",
            entry_zone: (level.min(CLOSE), level.max(CLOSE)),
            invalidation,
            target_ref: target,
            evidence: BTreeMap::new(),
        }
    }

    fn short_setup(level: Decimal, invalidation: Decimal, target: Decimal) -> Setup {
        Setup {
            name: SetupName::RallyToResistance,
            ..long_setup(level, invalidation, target)
        }
    }

    #[test]
    fn admit_records_what_it_measured() {
        // Level 101, invalidation 98, target 104: risk 2, reward 4.
        let a = admit(
            long_setup(dec!(101), dec!(98), dec!(104)),
            CLOSE,
            ATR,
            &limits(),
        )
        .unwrap();
        assert_eq!(a.geometry_rr, dec!(2));
        assert_eq!(a.level_dist_pct, dec!(1));
        assert_eq!(a.stop_atr, dec!(1));
        assert_eq!(a.setup.level, dec!(101));
    }

    #[test]
    fn admit_passes_every_limit_exactly_at_its_edge() {
        // Level 105: 5.00% away. Invalidation 99: risk 1 = 0.5 ATR. Target
        // 101.5: reward 1.5 = 1.5 x risk.
        let a = admit(
            long_setup(dec!(105), dec!(99), dec!(101.5)),
            CLOSE,
            ATR,
            &limits(),
        )
        .unwrap();
        assert_eq!(
            (a.level_dist_pct, a.geometry_rr, a.stop_atr),
            (dec!(5), dec!(1.5), dec!(0.5))
        );
        // The same for a short: level 95, invalidation 101, target 98.5.
        let a = admit(
            short_setup(dec!(95), dec!(101), dec!(98.5)),
            CLOSE,
            ATR,
            &limits(),
        )
        .unwrap();
        assert_eq!(
            (a.level_dist_pct, a.geometry_rr, a.stop_atr),
            (dec!(5), dec!(1.5), dec!(0.5))
        );
    }

    #[test]
    fn admit_level_too_far_just_past_the_edge() {
        let r = |level| {
            admit(
                long_setup(level, dec!(98), dec!(104)),
                CLOSE,
                ATR,
                &limits(),
            )
        };
        assert_eq!(r(dec!(105.01)), Err(drop_reason::LEVEL_TOO_FAR));
        assert_eq!(r(dec!(94.99)), Err(drop_reason::LEVEL_TOO_FAR));
        assert!(r(dec!(95)).is_ok());
        // A non-positive close has no distance.
        assert_eq!(
            admit(
                long_setup(dec!(1), dec!(1), dec!(1)),
                Decimal::ZERO,
                ATR,
                &limits()
            ),
            Err(drop_reason::LEVEL_TOO_FAR)
        );
    }

    #[test]
    fn admit_geometry_below_the_floor_or_on_the_wrong_side() {
        let r = |setup| admit(setup, CLOSE, ATR, &limits());
        // Reward 2.99 on risk 2: 1.495.
        assert_eq!(
            r(long_setup(dec!(101), dec!(98), dec!(102.99))),
            Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR)
        );
        // A long's target under the close, or its stop over it.
        assert_eq!(
            r(long_setup(dec!(101), dec!(98), dec!(99))),
            Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR)
        );
        assert_eq!(
            r(long_setup(dec!(101), dec!(102), dec!(110))),
            Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR)
        );
        // The target at the close: no reward.
        assert_eq!(
            r(long_setup(dec!(101), dec!(98), dec!(100))),
            Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR)
        );
        // A short with a long's geometry.
        assert_eq!(
            r(short_setup(dec!(101), dec!(98), dec!(104))),
            Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR)
        );
        // A non-positive target.
        assert_eq!(
            r(short_setup(dec!(99), dec!(102), Decimal::ZERO)),
            Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR)
        );
    }

    #[test]
    fn admit_stop_too_tight_just_under_the_floor() {
        // Risk 0.99 (< 0.5 x 2), reward 1.485: reward to risk exactly 1.5.
        assert_eq!(
            admit(
                long_setup(dec!(101), dec!(99.01), dec!(101.485)),
                CLOSE,
                ATR,
                &limits()
            ),
            Err(drop_reason::STOP_TOO_TIGHT)
        );
        assert_eq!(
            admit(
                short_setup(dec!(99), dec!(100.99), dec!(98.515)),
                CLOSE,
                ATR,
                &limits()
            ),
            Err(drop_reason::STOP_TOO_TIGHT)
        );
        // No ATR to weigh the stop against.
        let fine = long_setup(dec!(101), dec!(98), dec!(104));
        assert_eq!(
            admit(fine.clone(), CLOSE, Decimal::ZERO, &limits()),
            Err(drop_reason::STOP_TOO_TIGHT)
        );
        assert_eq!(
            admit(fine, CLOSE, dec!(-1), &limits()),
            Err(drop_reason::STOP_TOO_TIGHT)
        );
    }

    #[test]
    fn admit_names_the_first_failing_limit_in_order() {
        let r = |setup| admit(setup, CLOSE, ATR, &limits());
        // All three fail (level 10% away, reward to risk 0.5, stop 0.25
        // ATR): the level.
        assert_eq!(
            r(long_setup(dec!(110), dec!(99.5), dec!(100.25))),
            Err(drop_reason::LEVEL_TOO_FAR)
        );
        // Geometry and stop fail: the geometry.
        assert_eq!(
            r(long_setup(dec!(101), dec!(99.5), dec!(100.25))),
            Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR)
        );
        // Only the stop.
        assert_eq!(
            r(long_setup(dec!(101), dec!(99.5), dec!(101))),
            Err(drop_reason::STOP_TOO_TIGHT)
        );
    }

    #[test]
    fn admit_uses_the_limits_given() {
        // Level 3% away, reward to risk 2, stop 1 ATR.
        let setup = long_setup(dec!(103), dec!(98), dec!(104));
        let strict = Limits {
            level_max_dist_pct: dec!(2.99),
            ..limits()
        };
        assert_eq!(
            admit(setup.clone(), CLOSE, ATR, &strict),
            Err(drop_reason::LEVEL_TOO_FAR)
        );
        let strict = Limits {
            min_geometry_rr: dec!(2.01),
            ..limits()
        };
        assert_eq!(
            admit(setup.clone(), CLOSE, ATR, &strict),
            Err(drop_reason::GEOMETRY_RR_BELOW_FLOOR)
        );
        let strict = Limits {
            min_stop_atr: dec!(1.01),
            ..limits()
        };
        assert_eq!(
            admit(setup, CLOSE, ATR, &strict),
            Err(drop_reason::STOP_TOO_TIGHT)
        );
    }

    // --- choose ------------------------------------------------------------

    fn flat_score(_: &Admitted) -> Decimal {
        Decimal::ONE
    }

    #[test]
    fn every_fixture_admits_with_the_stop_and_target_on_their_sides() {
        for bars in [
            pullback(),
            reflect(&pullback()),
            base(),
            reflect(&base()),
            climax(),
            reflect(&climax()),
            cofire(),
            reflect(&cofire()),
        ] {
            let s = structure(&bars);
            let Choice::Admitted { best, .. } =
                choose(&bars, &s, &ALL, Some(true), &limits(), flat_score)
            else {
                panic!("not admitted: {:?}", fired(&bars));
            };
            let (c, inv, tgt) = (s.close, best.setup.invalidation, best.setup.target_ref);
            match best.setup.direction() {
                Direction::Long => assert!(inv < c && c < tgt, "{:?}", best.setup.name),
                Direction::Short => assert!(tgt < c && c < inv, "{:?}", best.setup.name),
            }
            assert!(trade_idea::geometry(best.setup.direction(), c, inv, tgt).is_some());
            assert!(best.geometry_rr >= dec!(1.5));
            assert!(best.level_dist_pct <= dec!(5));
            assert!(best.stop_atr >= dec!(0.5));
        }
    }

    #[test]
    fn choose_no_setup() {
        let none = Choice::Dropped {
            reason: drop_reason::NO_SETUP,
            matched: vec![],
        };
        let bars = flat();
        let s = structure(&bars);
        assert_eq!(
            choose(&bars, &s, &ALL, Some(true), &limits(), flat_score),
            none
        );
        // A pattern that is present but not armed is not seen.
        let bars = pullback();
        let s = structure(&bars);
        let unarmed = [SetupName::BaseBreak, SetupName::ClimaxReversal];
        assert_eq!(
            choose(&bars, &s, &unarmed, Some(true), &limits(), flat_score),
            none
        );
        assert_eq!(
            choose(&bars, &s, &[], Some(true), &limits(), flat_score),
            none
        );
    }

    #[test]
    fn choose_short_not_shortable_unless_the_list_says_shortable() {
        let bars = reflect(&pullback());
        let s = structure(&bars);
        for shortable in [None, Some(false)] {
            assert_eq!(
                choose(&bars, &s, &ALL, shortable, &limits(), flat_score),
                Choice::Dropped {
                    reason: drop_reason::SHORT_NOT_SHORTABLE,
                    matched: vec![SetupName::RallyToResistance]
                },
                "{shortable:?}"
            );
        }
        let Choice::Admitted { best, matched, .. } =
            choose(&bars, &s, &ALL, Some(true), &limits(), flat_score)
        else {
            panic!("a shortable short is admitted");
        };
        assert_eq!(best.setup.name, SetupName::RallyToResistance);
        assert_eq!(matched, [SetupName::RallyToResistance]);
        // A long is never held to shortability.
        let bars = pullback();
        let s = structure(&bars);
        for shortable in [None, Some(false)] {
            assert!(matches!(
                choose(&bars, &s, &ALL, shortable, &limits(), flat_score),
                Choice::Admitted { .. }
            ));
        }
    }

    #[test]
    fn choose_a_limit_reason_when_the_pattern_fails_admission() {
        let bars = pullback();
        let s = structure(&bars);
        let tight = Limits {
            level_max_dist_pct: dec!(0.1), // the level is 0.34% away
            ..limits()
        };
        assert_eq!(
            choose(&bars, &s, &ALL, Some(true), &tight, flat_score),
            Choice::Dropped {
                reason: drop_reason::LEVEL_TOO_FAR,
                matched: vec![SetupName::TrendPullback]
            }
        );
        let tight = Limits {
            min_stop_atr: dec!(0.7), // the stop is 0.68 ATR away
            ..limits()
        };
        assert_eq!(
            choose(&bars, &s, &ALL, Some(true), &tight, flat_score),
            Choice::Dropped {
                reason: drop_reason::STOP_TOO_TIGHT,
                matched: vec![SetupName::TrendPullback]
            }
        );
    }

    #[test]
    fn choose_the_best_score_then_the_arming_order() {
        let bars = cofire();
        let s = structure(&bars);
        let both = vec![SetupName::TrendPullback, SetupName::BaseBreak];
        let reversed = [SetupName::BaseBreak, SetupName::TrendPullback];
        let pick = |armed: &[SetupName], score: &dyn Fn(&Admitted) -> Decimal| match choose(
            &bars,
            &s,
            armed,
            Some(true),
            &limits(),
            score,
        ) {
            Choice::Admitted {
                best,
                score,
                matched,
            } => (best.setup.name, score, matched),
            other => panic!("{other:?}"),
        };
        // A tie goes to the earlier armed setup, either way round.
        let (name, score, matched) = pick(&ALL, &flat_score);
        assert_eq!((name, score), (SetupName::TrendPullback, Decimal::ONE));
        assert_eq!(matched, both);
        let (name, _, matched) = pick(&reversed, &flat_score);
        assert_eq!(name, SetupName::BaseBreak);
        assert_eq!(matched, reversed);
        // A higher score wins whatever the order: the break's 1.89 reward
        // to risk over the pullback's 1.64.
        let by_rr = |a: &Admitted| a.geometry_rr;
        let (name, score, _) = pick(&ALL, &by_rr);
        assert_eq!(name, SetupName::BaseBreak);
        assert_eq!(score.round_dp(2), dec!(1.89));
        let (name, _, _) = pick(&reversed, &by_rr);
        assert_eq!(name, SetupName::BaseBreak);
        // The pullback, scored higher, wins from second place.
        let by_dist = |a: &Admitted| a.level_dist_pct; // 0.29% vs 0.10%
        let (name, _, _) = pick(&reversed, &by_dist);
        assert_eq!(name, SetupName::TrendPullback);
        // A setup that fails a limit leaves the other to win.
        let strict = Limits {
            min_geometry_rr: dec!(1.7),
            ..limits()
        };
        let Choice::Admitted { best, matched, .. } =
            choose(&bars, &s, &ALL, Some(true), &strict, flat_score)
        else {
            panic!("the break passes 1.7");
        };
        assert_eq!(best.setup.name, SetupName::BaseBreak);
        assert_eq!(matched, both);
    }

    #[test]
    fn choose_names_the_first_armed_setups_failing_limit() {
        let bars = cofire();
        let s = structure(&bars);
        // The pullback's level (0.29%) is too far, the break's geometry
        // (1.89) under the floor.
        let strict = Limits {
            level_max_dist_pct: dec!(0.2),
            min_geometry_rr: dec!(2),
            ..limits()
        };
        let reason =
            |armed: &[SetupName]| match choose(&bars, &s, armed, Some(true), &strict, flat_score) {
                Choice::Dropped { reason, .. } => reason,
                other => panic!("{other:?}"),
            };
        assert_eq!(reason(&ALL), drop_reason::LEVEL_TOO_FAR);
        assert_eq!(
            reason(&[SetupName::BaseBreak, SetupName::TrendPullback]),
            drop_reason::GEOMETRY_RR_BELOW_FLOOR
        );
    }

    #[test]
    fn choose_counts_a_repeated_name_once() {
        let bars = pullback();
        let s = structure(&bars);
        let armed = [SetupName::TrendPullback, SetupName::TrendPullback];
        let Choice::Admitted { matched, .. } =
            choose(&bars, &s, &armed, Some(true), &limits(), flat_score)
        else {
            panic!("admitted");
        };
        assert_eq!(matched, [SetupName::TrendPullback]);
    }

    #[test]
    fn select_skips_unshortable_shorts_but_keeps_the_longs_reason() {
        // A short and a long matched on a name that is not shortable; the
        // long's target is at the close: its geometry is the reason, not
        // shortability.
        let detected = || {
            vec![
                short_setup(dec!(99), dec!(102), dec!(96)),
                long_setup(dec!(101), dec!(98), dec!(100)),
            ]
        };
        assert_eq!(
            select(detected(), None, CLOSE, ATR, &limits(), flat_score),
            Choice::Dropped {
                reason: drop_reason::GEOMETRY_RR_BELOW_FLOOR,
                matched: vec![SetupName::RallyToResistance, SetupName::TrendPullback]
            }
        );
        // Shortable: the short (risk 2, reward 4) is admitted.
        let Choice::Admitted { best, .. } =
            select(detected(), Some(true), CLOSE, ATR, &limits(), flat_score)
        else {
            panic!("the short passes");
        };
        assert_eq!(best.setup.name, SetupName::RallyToResistance);
        assert_eq!(best.geometry_rr, dec!(2));
    }

    #[test]
    fn select_keeps_the_first_of_equal_scores_and_the_first_reason() {
        let a = long_setup(dec!(101), dec!(98), dec!(104));
        let b = Setup {
            name: SetupName::ClimaxReversal,
            ..long_setup(dec!(99), dec!(98), dec!(106))
        };
        let first = |detected: Vec<Setup>| match select(
            detected,
            None,
            CLOSE,
            ATR,
            &limits(),
            flat_score,
        ) {
            Choice::Admitted { best, .. } => best.setup.name,
            other => panic!("{other:?}"),
        };
        assert_eq!(first(vec![a.clone(), b.clone()]), SetupName::TrendPullback);
        assert_eq!(first(vec![b, a]), SetupName::ClimaxReversal);
        // Both fail, differently: the first one's reason.
        let far = long_setup(dec!(110), dec!(98), dec!(104));
        let tight = long_setup(dec!(101), dec!(99.5), dec!(104));
        let twice = vec![SetupName::TrendPullback, SetupName::TrendPullback];
        assert_eq!(
            select(
                vec![far.clone(), tight.clone()],
                None,
                CLOSE,
                ATR,
                &limits(),
                flat_score
            ),
            Choice::Dropped {
                reason: drop_reason::LEVEL_TOO_FAR,
                matched: twice.clone()
            }
        );
        assert_eq!(
            select(vec![tight, far], None, CLOSE, ATR, &limits(), flat_score),
            Choice::Dropped {
                reason: drop_reason::STOP_TOO_TIGHT,
                matched: twice
            }
        );
    }
}
