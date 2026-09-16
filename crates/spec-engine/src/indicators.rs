//! Incremental, decimal, fixed-size rolling-window indicators. One instance
//! per symbol per indicator (owned by `signals::SignalConfig::build`'s
//! output or, for `RealizedVol`, by `interpreter::SymbolState`).

use std::collections::VecDeque;

use rust_decimal::{Decimal, MathematicalOps};

/// Rolling simple moving average over the last `period` values.
pub struct Sma {
    period: usize,
    window: VecDeque<Decimal>,
}

impl Sma {
    pub fn new(period: usize) -> Self {
        Self {
            period,
            window: VecDeque::with_capacity(period),
        }
    }

    /// Feed one value. Returns the mean once `period` values have
    /// accumulated; `None` during warmup or on arithmetic overflow (treated
    /// as "not yet available", never a panic).
    pub fn update(&mut self, value: Decimal) -> Option<Decimal> {
        if self.window.len() == self.period {
            self.window.pop_front();
        }
        self.window.push_back(value);
        if self.window.len() < self.period {
            return None;
        }
        let mut sum = Decimal::ZERO;
        for v in &self.window {
            sum = sum.checked_add(*v)?;
        }
        sum.checked_div(Decimal::from(self.period as u64))
    }
}

/// Wilder's RSI over close-to-close changes.
pub struct Rsi {
    period: u32,
    prev_close: Option<Decimal>,
    avg_gain: Decimal,
    avg_loss: Decimal,
    seen_changes: u32,
    warmed_up: bool,
}

impl Rsi {
    pub fn new(period: u32) -> Self {
        Self {
            period,
            prev_close: None,
            avg_gain: Decimal::ZERO,
            avg_loss: Decimal::ZERO,
            seen_changes: 0,
            warmed_up: false,
        }
    }

    /// Returns `None` on the first bar (no prior close to diff against),
    /// during warmup (fewer than `period` changes seen), or on overflow.
    pub fn update(&mut self, close: Decimal) -> Option<Decimal> {
        let prior_close = self.prev_close;
        self.prev_close = Some(close);
        let prev = prior_close?;

        let change = close.checked_sub(prev)?;
        let gain = if change > Decimal::ZERO {
            change
        } else {
            Decimal::ZERO
        };
        let loss = if change < Decimal::ZERO {
            change.checked_mul(Decimal::from(-1))?
        } else {
            Decimal::ZERO
        };
        let period_dec = Decimal::from(self.period);

        if !self.warmed_up {
            self.avg_gain = self.avg_gain.checked_add(gain)?;
            self.avg_loss = self.avg_loss.checked_add(loss)?;
            self.seen_changes += 1;
            if self.seen_changes < self.period {
                return None;
            }
            self.avg_gain = self.avg_gain.checked_div(period_dec)?;
            self.avg_loss = self.avg_loss.checked_div(period_dec)?;
            self.warmed_up = true;
        } else {
            let period_minus_one = period_dec.checked_sub(Decimal::ONE)?;
            let gain_numerator = self
                .avg_gain
                .checked_mul(period_minus_one)?
                .checked_add(gain)?;
            let loss_numerator = self
                .avg_loss
                .checked_mul(period_minus_one)?
                .checked_add(loss)?;
            self.avg_gain = gain_numerator.checked_div(period_dec)?;
            self.avg_loss = loss_numerator.checked_div(period_dec)?;
        }

        self.rsi_value()
    }

    fn rsi_value(&self) -> Option<Decimal> {
        let hundred = Decimal::from(100);
        if self.avg_loss == Decimal::ZERO {
            return Some(hundred);
        }
        let rs = self.avg_gain.checked_div(self.avg_loss)?;
        let denom = Decimal::ONE.checked_add(rs)?;
        let ratio = hundred.checked_div(denom)?;
        hundred.checked_sub(ratio)
    }
}

/// Rolling mean + population standard deviation over the last `lookback`
/// values (used for z-score reversion).
pub struct RollingStats {
    lookback: usize,
    window: VecDeque<Decimal>,
}

impl RollingStats {
    pub fn new(lookback: usize) -> Self {
        Self {
            lookback,
            window: VecDeque::with_capacity(lookback),
        }
    }

    /// Returns `(mean, population_stddev)` once `lookback` values have
    /// accumulated; `None` during warmup or on overflow.
    pub fn update(&mut self, value: Decimal) -> Option<(Decimal, Decimal)> {
        if self.window.len() == self.lookback {
            self.window.pop_front();
        }
        self.window.push_back(value);
        if self.window.len() < self.lookback {
            return None;
        }

        let n = Decimal::from(self.window.len() as u64);
        let mut sum = Decimal::ZERO;
        for v in &self.window {
            sum = sum.checked_add(*v)?;
        }
        let mean = sum.checked_div(n)?;

        let mut sum_sq_dev = Decimal::ZERO;
        for v in &self.window {
            let dev = v.checked_sub(mean)?;
            let sq = dev.checked_mul(dev)?;
            sum_sq_dev = sum_sq_dev.checked_add(sq)?;
        }
        let variance = sum_sq_dev.checked_div(n)?;
        let stddev = variance.sqrt()?;
        Some((mean, stddev))
    }
}

/// Bar-span-relative annualized realized volatility of close-to-close
/// returns, expressed as a percentage (e.g. `25` means 25%). Annualization
/// uses the MEDIAN elapsed time between consecutive bars in the window
/// (`Bar::ts_ns`), not the spec's declared timeframe, so it stays
/// deterministic and IO-free.
///
/// Median, not the latest interval (#105): one stddev covers every return in
/// the window, so it must be scaled by the window's typical spacing. Scaling
/// it by the latest interval alone meant the first 5m bar after an overnight
/// gap annualized twenty 5m returns as if each spanned 17 hours, understating
/// volatility ~14x exactly when a session-open entry was being sized.
const SECONDS_PER_YEAR: i64 = 31_557_600; // 365.25 days

pub struct RealizedVol {
    lookback: usize,
    /// `(return, elapsed_ns)` for each of the last `lookback` bars.
    returns: VecDeque<(Decimal, i64)>,
    prev_close: Option<Decimal>,
    prev_ts_ns: Option<i64>,
}

impl RealizedVol {
    pub fn new(lookback: usize) -> Self {
        Self {
            lookback,
            returns: VecDeque::with_capacity(lookback),
            prev_close: None,
            prev_ts_ns: None,
        }
    }

    pub fn update(&mut self, close: Decimal, ts_ns: i64) -> Option<Decimal> {
        let prior = match (self.prev_close, self.prev_ts_ns) {
            (Some(c), Some(t)) => Some((c, t)),
            _ => None,
        };
        self.prev_close = Some(close);
        self.prev_ts_ns = Some(ts_ns);
        let (prev_close, prev_ts_ns) = prior?;

        let elapsed_ns = ts_ns.checked_sub(prev_ts_ns)?;
        if elapsed_ns <= 0 || prev_close <= Decimal::ZERO {
            return None;
        }
        let change = close.checked_sub(prev_close)?;
        let ret = change.checked_div(prev_close)?;

        if self.returns.len() == self.lookback {
            self.returns.pop_front();
        }
        self.returns.push_back((ret, elapsed_ns));
        if self.returns.len() < self.lookback {
            return None;
        }

        let n = Decimal::from(self.returns.len() as u64);
        let mut sum = Decimal::ZERO;
        for (r, _) in &self.returns {
            sum = sum.checked_add(*r)?;
        }
        let mean = sum.checked_div(n)?;

        let mut sum_sq_dev = Decimal::ZERO;
        for (r, _) in &self.returns {
            let dev = r.checked_sub(mean)?;
            let sq = dev.checked_mul(dev)?;
            sum_sq_dev = sum_sq_dev.checked_add(sq)?;
        }
        let variance = sum_sq_dev.checked_div(n)?;
        let period_stddev = variance.sqrt()?;

        let mut spacings: Vec<i64> = self.returns.iter().map(|(_, e)| *e).collect();
        spacings.sort_unstable();
        // Lower median: deterministic, and every entry is already > 0.
        let spacing_ns = spacings[(spacings.len() - 1) / 2];
        let elapsed_seconds =
            Decimal::from(spacing_ns).checked_div(Decimal::from(1_000_000_000i64))?;
        if elapsed_seconds <= Decimal::ZERO {
            return None;
        }
        let periods_per_year = Decimal::from(SECONDS_PER_YEAR).checked_div(elapsed_seconds)?;
        let annualization = periods_per_year.sqrt()?;
        let annual_stddev = period_stddev.checked_mul(annualization)?;
        annual_stddev.checked_mul(Decimal::from(100))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sma_returns_none_during_warmup_then_the_rolling_mean() {
        let mut sma = Sma::new(2);
        assert_eq!(sma.update(Decimal::from(10)), None);
        assert_eq!(sma.update(Decimal::from(12)), Some(Decimal::from(11)));
        assert_eq!(sma.update(Decimal::from(20)), Some(Decimal::from(16)));
    }

    // Wilder's RSI, period=2, closes [10, 12, 10, 12]:
    // change +2 -> gain=2,loss=0; change -2 -> gain=0,loss=2 (warmup: avg=1,1 -> RSI=50)
    // change +2: avg_gain=(1*1+2)/2=1.5, avg_loss=(1*1+0)/2=0.5 -> RSI=75
    #[test]
    fn rsi_wilder_known_values() {
        let mut rsi = Rsi::new(2);
        assert_eq!(rsi.update(Decimal::from(10)), None); // no prior close
        assert_eq!(rsi.update(Decimal::from(12)), None); // warmup: 1 of 2 changes seen
        assert_eq!(rsi.update(Decimal::from(10)), Some(Decimal::from(50)));
        assert_eq!(rsi.update(Decimal::from(12)), Some(Decimal::from(75)));
    }

    #[test]
    fn rsi_is_100_when_every_change_is_a_gain() {
        let mut rsi = Rsi::new(2);
        rsi.update(Decimal::from(10));
        rsi.update(Decimal::from(12));
        assert_eq!(rsi.update(Decimal::from(14)), Some(Decimal::from(100)));
    }

    #[test]
    fn rolling_stats_none_during_warmup_then_zero_stddev_for_identical_values() {
        let mut stats = RollingStats::new(2);
        assert_eq!(stats.update(Decimal::from(5)), None);
        assert_eq!(
            stats.update(Decimal::from(5)),
            Some((Decimal::from(5), Decimal::ZERO))
        );
    }

    #[test]
    fn rolling_stats_population_stddev_of_10_and_20() {
        let mut stats = RollingStats::new(2);
        stats.update(Decimal::from(10));
        // mean=15, sq_dev=25+25=50, variance=25, stddev=5
        let (mean, stddev) = stats.update(Decimal::from(20)).unwrap();
        assert_eq!(mean, Decimal::from(15));
        assert_eq!(stddev, Decimal::from(5));
    }

    fn approx_eq(a: Decimal, b: Decimal) -> bool {
        (a - b).abs() < Decimal::new(1, 6) // tolerance 0.000001
    }

    #[test]
    fn realized_vol_none_on_first_bar_and_during_warmup() {
        let mut vol = RealizedVol::new(2);
        assert_eq!(vol.update(Decimal::from(100), 0), None); // no prior bar
        assert_eq!(vol.update(Decimal::from(102), 1_000_000_000), None); // 1 of 2 returns
    }

    #[test]
    fn realized_vol_annualizes_known_returns() {
        // Returns +2% then -2% (population stddev of these two = 0.02 exactly),
        // each bar spaced so periods_per_year = 31_557_600 / 7_889_400 = 4 exactly
        // -> annualization factor sqrt(4) = 2 -> annual stddev 0.04 -> *100 = 4.
        let mut vol = RealizedVol::new(2);
        let step_ns: i64 = 7_889_400 * 1_000_000_000;
        vol.update(Decimal::from(100), 0);
        vol.update(Decimal::new(102, 0), step_ns); // +2%
        let annualized = vol.update(Decimal::new(9996, 2), step_ns * 2).unwrap(); // 99.96, -2%
        assert!(approx_eq(annualized, Decimal::from(4)), "got {annualized}");
    }

    #[test]
    fn realized_vol_is_none_on_non_positive_bar_span() {
        let mut vol = RealizedVol::new(2);
        vol.update(Decimal::from(100), 1_000);
        assert_eq!(vol.update(Decimal::from(101), 1_000), None); // elapsed == 0
        assert_eq!(vol.update(Decimal::from(101), 500), None); // elapsed < 0
    }

    /// #105: the first 5m bar after an overnight gap scaled the WHOLE window
    /// by the 17h gap, understating volatility ~14x (sqrt(204)). The same
    /// returns must annualize the same whether or not the latest one spans a
    /// session boundary.
    #[test]
    fn realized_vol_after_a_gap_is_annualized_at_the_bar_spacing() {
        let five_min: i64 = 300 * 1_000_000_000;
        let overnight: i64 = 17 * 3_600 * 1_000_000_000;
        let closes = [100, 101, 100, 101, 100];

        let mut steady = RealizedVol::new(3);
        let mut gapped = RealizedVol::new(3);
        let mut steady_out = None;
        let mut gapped_out = None;
        let mut ts = 0;
        for (i, close) in closes.iter().enumerate() {
            steady_out = steady.update(Decimal::from(*close), i as i64 * five_min);
            // Same closes; the last bar is the next morning's first bar.
            ts += if i == closes.len() - 1 {
                overnight
            } else {
                five_min
            };
            gapped_out = gapped.update(Decimal::from(*close), ts);
        }

        let steady_out = steady_out.unwrap();
        let gapped_out = gapped_out.unwrap();
        assert!(
            approx_eq(steady_out, gapped_out),
            "steady {steady_out} vs after the gap {gapped_out}"
        );
    }
}
