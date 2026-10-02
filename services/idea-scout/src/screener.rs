//! Decimal port of v1's mechanical screener
//! (`capybara-dashboard/app/services/mechanical_screener.py`).
//!
//! **A funnel, not a predictor.** v1's own 42.5k-row backtest found these
//! signals have no forward-return power (test R² < 0, AUC ≈ 0.50). The score
//! only surfaces "interesting" setups — breakouts, oversold reversals, volume
//! spikes — so the committee sees a varied candidate pool. The weights are
//! v1's, deliberately untuned.
//!
//! Every formula, window and threshold matches the Python one for one; the
//! only change is `Decimal` arithmetic instead of `float`. `tests/parity.rs`
//! checks the port against values the Python code produced on the captured
//! NVDA bars.

use rust_decimal::{Decimal, MathematicalOps};
use rust_decimal_macros::dec;
use serde::Serialize;

use context_sources::DailyBar;

/// v1 `MIN_BARS_FOR_SIGNALS`: SMA(50) cross plus a 5-bar lookback. Below this
/// every signal is withheld rather than half-computed.
pub const MIN_BARS_FOR_SIGNALS: usize = 55;

/// Signals for one symbol. `None` = not enough history for that signal.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SignalSet {
    pub rsi_14: Option<Decimal>,
    pub macd_signal: Option<Decimal>,
    pub volume_ratio_20: Option<Decimal>,
    pub gap_pct: Option<Decimal>,
    pub range_position_20: Option<Decimal>,
    pub atr_14_pct: Option<Decimal>,
    pub bollinger_position: Option<Decimal>,
    pub sma_cross: Option<i8>,
    pub stochastic_k: Option<Decimal>,
    pub volume_breakout: bool,
    pub insufficient_history: bool,
}

/// v1 `compute_signals`. `bars` oldest first.
pub fn compute_signals(bars: &[DailyBar]) -> SignalSet {
    if bars.len() < MIN_BARS_FOR_SIGNALS {
        return SignalSet {
            insufficient_history: true,
            ..Default::default()
        };
    }
    SignalSet {
        rsi_14: rsi_14(bars),
        macd_signal: macd_signal(bars),
        volume_ratio_20: volume_ratio_20(bars),
        gap_pct: gap_pct(bars),
        range_position_20: range_position_20(bars),
        atr_14_pct: atr_14_pct(bars),
        bollinger_position: bollinger_position(bars, 20),
        sma_cross: sma_cross(bars, 20, 50, 5),
        stochastic_k: stochastic_k(bars, 14),
        volume_breakout: volume_breakout(bars),
        insufficient_history: false,
    }
}

fn closes(bars: &[DailyBar]) -> Vec<Decimal> {
    bars.iter().map(|b| b.close).collect()
}

fn mean(xs: &[Decimal]) -> Decimal {
    xs.iter().copied().sum::<Decimal>() / Decimal::from(xs.len())
}

/// EMA seeded with the simple average of the first `period` values. Entries
/// before the seed are `None` (v1 used NaN).
fn ema(values: &[Decimal], period: usize) -> Vec<Option<Decimal>> {
    if values.len() < period {
        return vec![None; values.len()];
    }
    let alpha = dec!(2) / Decimal::from(period + 1);
    let mut out = vec![None; period - 1];
    let mut prev = mean(&values[..period]);
    out.push(Some(prev));
    for v in &values[period..] {
        prev = (*v - prev) * alpha + prev;
        out.push(Some(prev));
    }
    out
}

/// RSI(14), Wilder smoothing on closes. Needs 15 bars.
pub fn rsi_14(bars: &[DailyBar]) -> Option<Decimal> {
    const P: usize = 14;
    if bars.len() < P + 1 {
        return None;
    }
    let c = closes(bars);
    let (mut gains, mut losses) = (Vec::new(), Vec::new());
    for w in c.windows(2) {
        let diff = w[1] - w[0];
        gains.push(diff.max(Decimal::ZERO));
        losses.push((-diff).max(Decimal::ZERO));
    }
    let p = Decimal::from(P);
    let mut avg_gain = mean(&gains[..P]);
    let mut avg_loss = mean(&losses[..P]);
    for i in P..gains.len() {
        avg_gain = (avg_gain * (p - Decimal::ONE) + gains[i]) / p;
        avg_loss = (avg_loss * (p - Decimal::ONE) + losses[i]) / p;
    }
    if avg_loss.is_zero() {
        return Some(dec!(100));
    }
    let rs = avg_gain / avg_loss;
    Some(dec!(100) - dec!(100) / (Decimal::ONE + rs))
}

/// MACD(12, 26) line minus its 9-period signal line, for the latest bar.
pub fn macd_signal(bars: &[DailyBar]) -> Option<Decimal> {
    if bars.len() < 26 + 9 {
        return None;
    }
    let c = closes(bars);
    let (e12, e26) = (ema(&c, 12), ema(&c, 26));
    let line: Vec<Option<Decimal>> = e12
        .iter()
        .zip(&e26)
        .map(|(a, b)| Some((*a)? - (*b)?))
        .collect();
    let finite: Vec<Decimal> = line.iter().flatten().copied().collect();
    if finite.len() < 9 {
        return None;
    }
    let signal = (*ema(&finite, 9).last()?)?;
    Some((*line.last()?)? - signal)
}

/// Today's volume over the trailing 20-day average (excluding today).
pub fn volume_ratio_20(bars: &[DailyBar]) -> Option<Decimal> {
    if bars.len() < 21 {
        return None;
    }
    let n = bars.len();
    let prior: Vec<Decimal> = bars[n - 21..n - 1].iter().map(|b| b.volume).collect();
    let avg = mean(&prior);
    if avg <= Decimal::ZERO {
        return None;
    }
    Some(bars[n - 1].volume / avg)
}

/// Percent gap from the prior close to today's open.
pub fn gap_pct(bars: &[DailyBar]) -> Option<Decimal> {
    let n = bars.len();
    if n < 2 {
        return None;
    }
    let prev = bars[n - 2].close;
    if prev <= Decimal::ZERO {
        return None;
    }
    Some((bars[n - 1].open - prev) / prev * dec!(100))
}

fn window_high_low(window: &[DailyBar]) -> (Decimal, Decimal) {
    let high = window.iter().map(|b| b.high).max().unwrap_or_default();
    let low = window.iter().map(|b| b.low).min().unwrap_or_default();
    (high, low)
}

/// Close within the 20-day high/low band including today: 0 = low, 1 = high.
pub fn range_position_20(bars: &[DailyBar]) -> Option<Decimal> {
    if bars.len() < 20 {
        return None;
    }
    let (high, low) = window_high_low(&bars[bars.len() - 20..]);
    let rng = high - low;
    if rng <= Decimal::ZERO {
        return None;
    }
    Some((bars[bars.len() - 1].close - low) / rng)
}

/// ATR(14), Wilder smoothing, in price units. Not in v1 as a separate
/// function (v1 divided inline); the context facts need the absolute value.
pub fn atr_14(bars: &[DailyBar]) -> Option<Decimal> {
    const P: usize = 14;
    if bars.len() < P + 1 {
        return None;
    }
    let tr: Vec<Decimal> = bars
        .windows(2)
        .map(|w| {
            let (h, l, pc) = (w[1].high, w[1].low, w[0].close);
            (h - l).max((h - pc).abs()).max((l - pc).abs())
        })
        .collect();
    let p = Decimal::from(P);
    let mut atr = mean(&tr[..P]);
    for t in &tr[P..] {
        atr = (atr * (p - Decimal::ONE) + *t) / p;
    }
    Some(atr)
}

/// ATR(14) as a percent of the latest close.
pub fn atr_14_pct(bars: &[DailyBar]) -> Option<Decimal> {
    let atr = atr_14(bars)?;
    let close = bars.last()?.close;
    if close <= Decimal::ZERO {
        return None;
    }
    Some(atr / close * dec!(100))
}

/// Distance from SMA(20) in units of 2σ (population σ, as v1): 0 = middle,
/// ±1 = on a band.
pub fn bollinger_position(bars: &[DailyBar], period: usize) -> Option<Decimal> {
    if bars.len() < period {
        return None;
    }
    let c = closes(bars);
    let w = &c[c.len() - period..];
    let m = mean(w);
    let var = w.iter().map(|x| (*x - m) * (*x - m)).sum::<Decimal>() / Decimal::from(period);
    let std = var.sqrt()?;
    if std.is_zero() {
        return None;
    }
    Some((c[c.len() - 1] - m) / (dec!(2) * std))
}

/// +1 golden cross / −1 death cross of SMA(fast) over SMA(slow) within the
/// last `lookback` bars, 0 for none; on a whipsaw, the latest pair decides.
pub fn sma_cross(bars: &[DailyBar], fast: usize, slow: usize, lookback: usize) -> Option<i8> {
    let c = closes(bars);
    if c.len() < slow + lookback {
        return None;
    }
    let diffs: Vec<Decimal> = (0..=lookback)
        .rev()
        .map(|offset| {
            let s = &c[..c.len() - offset];
            mean(&s[s.len() - fast..]) - mean(&s[s.len() - slow..])
        })
        .collect();
    let (mut golden, mut death) = (false, false);
    for w in diffs.windows(2) {
        let (prev, cur) = (w[0], w[1]);
        if prev <= Decimal::ZERO && cur > Decimal::ZERO {
            golden = true;
        } else if prev >= Decimal::ZERO && cur < Decimal::ZERO {
            death = true;
        }
    }
    Some(match (golden, death) {
        (true, false) => 1,
        (false, true) => -1,
        (true, true) => {
            let (p, c) = (diffs[diffs.len() - 2], diffs[diffs.len() - 1]);
            if p <= Decimal::ZERO && c > Decimal::ZERO {
                1
            } else if p >= Decimal::ZERO && c < Decimal::ZERO {
                -1
            } else {
                0
            }
        }
        (false, false) => 0,
    })
}

/// Stochastic %K over `period` bars, 0–100.
pub fn stochastic_k(bars: &[DailyBar], period: usize) -> Option<Decimal> {
    if bars.len() < period {
        return None;
    }
    let (high, low) = window_high_low(&bars[bars.len() - period..]);
    let rng = high - low;
    if rng <= Decimal::ZERO {
        return None;
    }
    Some((bars[bars.len() - 1].close - low) / rng * dec!(100))
}

/// Heavy volume (ratio > 3) AND close within 0.5% of the 20-day high.
pub fn volume_breakout(bars: &[DailyBar]) -> bool {
    if bars.len() < 21 {
        return false;
    }
    match volume_ratio_20(bars) {
        Some(vr) if vr > dec!(3) => {}
        _ => return false,
    }
    let (high, _) = window_high_low(&bars[bars.len() - 20..]);
    high > Decimal::ZERO && bars[bars.len() - 1].close >= dec!(0.995) * high
}

/// v1 `composite_score`: |change %| plus fixed weights for "interesting"
/// signal states. A sort key only (see the module doc).
pub fn composite_score(s: &SignalSet, change_pct: Decimal) -> Decimal {
    let mut score = change_pct.abs();
    if let Some(vr) = s.volume_ratio_20 {
        score += vr * dec!(10);
    }
    if s.rsi_14.is_some_and(|r| r < dec!(30) || r > dec!(70)) {
        score += dec!(5);
    }
    if s.macd_signal.is_some_and(|m| m > Decimal::ZERO) {
        score += dec!(3);
    }
    if s.range_position_20
        .is_some_and(|r| r < dec!(0.1) || r > dec!(0.9))
    {
        score += dec!(2);
    }
    if s.atr_14_pct.is_some_and(|a| a > dec!(8)) {
        score -= dec!(3);
    }
    match s.sma_cross {
        Some(1) => score += dec!(3),
        Some(-1) => score -= dec!(3),
        _ => {}
    }
    let bb = s.bollinger_position.unwrap_or_default();
    if bb > Decimal::ONE || bb < -Decimal::ONE {
        score += dec!(2);
    }
    if s.stochastic_k.unwrap_or(dec!(50)) > dec!(80) {
        score += dec!(2);
    }
    if s.volume_breakout {
        score += Decimal::ONE;
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn bar(i: usize, o: Decimal, h: Decimal, l: Decimal, c: Decimal, v: Decimal) -> DailyBar {
        DailyBar {
            symbol: "T".into(),
            session: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap() + chrono::Days::new(i as u64),
            open: o,
            high: h,
            low: l,
            close: c,
            volume: v,
            vwap: None,
            trades: None,
        }
    }

    fn flat(n: usize, px: Decimal) -> Vec<DailyBar> {
        (0..n).map(|i| bar(i, px, px, px, px, dec!(1000))).collect()
    }

    #[test]
    fn short_history_withholds_everything() {
        let s = compute_signals(&flat(54, dec!(10)));
        assert!(s.insufficient_history);
        assert_eq!(s.rsi_14, None);
        assert!(!s.volume_breakout);
    }

    #[test]
    fn flat_series_degenerate_cases_match_v1() {
        let bars = flat(60, dec!(10));
        // No losses → RSI 100 (v1's avg_loss == 0 branch).
        assert_eq!(rsi_14(&bars), Some(dec!(100)));
        // Zero range / zero σ → None, exactly as v1.
        assert_eq!(range_position_20(&bars), None);
        assert_eq!(bollinger_position(&bars, 20), None);
        assert_eq!(stochastic_k(&bars, 14), None);
        assert_eq!(sma_cross(&bars, 20, 50, 5), Some(0));
        assert_eq!(volume_ratio_20(&bars), Some(Decimal::ONE));
        assert_eq!(atr_14(&bars), Some(Decimal::ZERO));
    }

    #[test]
    fn composite_weights() {
        let s = SignalSet {
            volume_ratio_20: Some(dec!(2)),
            rsi_14: Some(dec!(75)),
            macd_signal: Some(dec!(0.1)),
            range_position_20: Some(dec!(0.95)),
            atr_14_pct: Some(dec!(9)),
            sma_cross: Some(1),
            bollinger_position: Some(dec!(1.2)),
            stochastic_k: Some(dec!(85)),
            volume_breakout: true,
            ..Default::default()
        };
        // 4 + 20 + 5 + 3 + 2 - 3 + 3 + 2 + 2 + 1
        assert_eq!(composite_score(&s, dec!(-4)), dec!(39));
        // Nothing interesting: just |change|.
        assert_eq!(
            composite_score(&SignalSet::default(), dec!(-1.5)),
            dec!(1.5)
        );
    }

    #[test]
    fn golden_and_death_crosses() {
        // 50 bars at 10, then 10 rising: SMA20 crosses above SMA50.
        let mut bars = flat(50, dec!(10));
        for i in 0..10 {
            let px = dec!(10) + Decimal::from(i + 1);
            bars.push(bar(50 + i, px, px, px, px, dec!(1000)));
        }
        // Within the last 5 bars of these 55, SMA20 crosses above SMA50.
        assert_eq!(sma_cross(&bars[..55], 20, 50, 5), Some(1));
        let mut down = flat(50, dec!(10));
        for i in 0..5 {
            let px = dec!(10) - Decimal::from(i + 1) / dec!(10);
            down.push(bar(50 + i, px, px, px, px, dec!(1000)));
        }
        assert_eq!(sma_cross(&down, 20, 50, 5), Some(-1));
    }
}
