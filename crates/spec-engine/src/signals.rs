//! The 5 spec-level signals. Each owns its own indicator state and is
//! evaluated fresh per symbol per bar via `Signal::update`. `SignalConfig`
//! is the validated, `Decimal`-converted config built once in
//! `Interpreter::new()`; `SignalConfig::build()` instantiates a fresh
//! `Box<dyn Signal>` for each symbol the interpreter first sees.

use contracts::spec::{EntryRule, FundingDirection, Signal as SpecSignal};
use rust_decimal::Decimal;

use crate::indicators::{RollingStats, Rsi, Sma};
use crate::{f64_to_decimal, Bar, EngineError, EvalCtx};

/// What a signal contributes to the bar's combined entry/exit decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalState {
    pub entry: bool,
    pub exit: bool,
}

/// What a signal computed on the last bar it saw, for the runner's per-bar
/// decision log line (bot-runtime `driver::decision_log`). Never read by a
/// decision: [`Signal::update`]'s [`SignalState`] is the decision, and this
/// only says why, so "decided not to trade" and "saw nothing" no longer look
/// the same from outside.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// Not enough bars for the indicator yet, or no data to read (no news,
    /// no funding, a flat window for a z-score).
    NotReady,
    Sma {
        fast: Decimal,
        slow: Decimal,
    },
    Rsi {
        period: u32,
        value: Decimal,
        enter_below: Decimal,
        exit_above: Option<Decimal>,
    },
    Zscore {
        z: Decimal,
        entry_z: Decimal,
        exit_z: Option<Decimal>,
    },
    News {
        score: Decimal,
        min_score: Decimal,
    },
    Funding {
        rate_bps: Decimal,
        threshold_bps: Decimal,
    },
}

impl std::fmt::Display for Reading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let dp = |d: &Decimal| d.round_dp(2).normalize();
        match self {
            Reading::NotReady => write!(f, "warming up"),
            Reading::Sma { fast, slow } => {
                write!(f, "fast SMA {} / slow SMA {}", dp(fast), dp(slow))
            }
            Reading::Rsi {
                period,
                value,
                enter_below,
                exit_above,
            } => {
                write!(
                    f,
                    "RSI({period}) {} (enter below {}",
                    dp(value),
                    dp(enter_below)
                )?;
                if let Some(x) = exit_above {
                    write!(f, ", exit above {}", dp(x))?;
                }
                write!(f, ")")
            }
            Reading::Zscore { z, entry_z, exit_z } => {
                write!(f, "z {} (enter at or below {}", dp(z), dp(entry_z))?;
                if let Some(x) = exit_z {
                    write!(f, ", exit at or above {}", dp(x))?;
                }
                write!(f, ")")
            }
            Reading::News { score, min_score } => {
                write!(f, "news score {} (enter at {})", dp(score), dp(min_score))
            }
            Reading::Funding {
                rate_bps,
                threshold_bps,
            } => write!(
                f,
                "funding {} bps (threshold {} bps)",
                dp(rate_bps),
                dp(threshold_bps)
            ),
        }
    }
}

/// Evaluated once per bar per symbol; owns whatever indicator state it
/// needs. `Send`-bound so `Box<dyn Signal>` (held inside `Interpreter`,
/// held inside `StrategyEngine`) can cross an `.await` point inside a
/// `tokio::spawn`ed task (bot-runtime's driver loop) — every concrete
/// signal only ever owns `Decimal`/`Option`/primitive indicator state, so
/// this is a free, always-satisfiable bound, not a real constraint.
pub trait Signal: Send {
    fn update(&mut self, bar: &Bar, ctx: &EvalCtx) -> SignalState;
    /// What the last `update` computed ([`Reading`]); `NotReady` before any.
    fn reading(&self) -> Reading;
}

/// Entry when the fast SMA crosses above the slow SMA; exit on cross below.
/// A crossing is edge-triggered (compares this bar's fast>slow to last
/// bar's), not level-triggered, so it fires exactly once per cross.
pub struct SmaCross {
    fast: Sma,
    slow: Sma,
    prev_above: Option<bool>,
    last: Reading,
}

impl SmaCross {
    fn new(fast: u32, slow: u32) -> Self {
        Self {
            fast: Sma::new(fast as usize),
            slow: Sma::new(slow as usize),
            prev_above: None,
            last: Reading::NotReady,
        }
    }
}

impl Signal for SmaCross {
    fn update(&mut self, bar: &Bar, _ctx: &EvalCtx) -> SignalState {
        let (Some(fast), Some(slow)) = (self.fast.update(bar.close), self.slow.update(bar.close))
        else {
            self.last = Reading::NotReady;
            return SignalState {
                entry: false,
                exit: false,
            };
        };
        self.last = Reading::Sma { fast, slow };
        let above_now = fast > slow;
        let prev_above = self.prev_above.replace(above_now);
        match prev_above {
            Some(false) if above_now => SignalState {
                entry: true,
                exit: false,
            },
            Some(true) if !above_now => SignalState {
                entry: false,
                exit: true,
            },
            _ => SignalState {
                entry: false,
                exit: false,
            },
        }
    }

    fn reading(&self) -> Reading {
        self.last.clone()
    }
}

/// Entry when RSI < `enter_below`; exit when RSI > `exit_above` (if set).
pub struct RsiThreshold {
    rsi: Rsi,
    period: u32,
    enter_below: Decimal,
    exit_above: Option<Decimal>,
    last: Reading,
}

impl RsiThreshold {
    fn new(period: u32, enter_below: Decimal, exit_above: Option<Decimal>) -> Self {
        Self {
            rsi: Rsi::new(period),
            period,
            enter_below,
            exit_above,
            last: Reading::NotReady,
        }
    }
}

impl Signal for RsiThreshold {
    fn update(&mut self, bar: &Bar, _ctx: &EvalCtx) -> SignalState {
        let Some(value) = self.rsi.update(bar.close) else {
            self.last = Reading::NotReady;
            return SignalState {
                entry: false,
                exit: false,
            };
        };
        self.last = Reading::Rsi {
            period: self.period,
            value,
            enter_below: self.enter_below,
            exit_above: self.exit_above,
        };
        SignalState {
            entry: value < self.enter_below,
            exit: self.exit_above.is_some_and(|threshold| value > threshold),
        }
    }

    fn reading(&self) -> Reading {
        self.last.clone()
    }
}

/// z = (close - mean) / stddev over a rolling window. Entry when z <=
/// `entry_z`; exit when z >= `exit_z` (if set). `stddev == 0` means no
/// signal either way (division would be meaningless, not just unsafe).
pub struct ZscoreReversion {
    stats: RollingStats,
    entry_z: Decimal,
    exit_z: Option<Decimal>,
    last: Reading,
}

impl ZscoreReversion {
    fn new(lookback_bars: u32, entry_z: Decimal, exit_z: Option<Decimal>) -> Self {
        Self {
            stats: RollingStats::new(lookback_bars as usize),
            entry_z,
            exit_z,
            last: Reading::NotReady,
        }
    }
}

impl Signal for ZscoreReversion {
    fn update(&mut self, bar: &Bar, _ctx: &EvalCtx) -> SignalState {
        // Every early return below is "no z this bar".
        self.last = Reading::NotReady;
        let Some((mean, stddev)) = self.stats.update(bar.close) else {
            return SignalState {
                entry: false,
                exit: false,
            };
        };
        if stddev == Decimal::ZERO {
            return SignalState {
                entry: false,
                exit: false,
            };
        }
        let Some(z) = bar
            .close
            .checked_sub(mean)
            .and_then(|d| d.checked_div(stddev))
        else {
            return SignalState {
                entry: false,
                exit: false,
            };
        };
        self.last = Reading::Zscore {
            z,
            entry_z: self.entry_z,
            exit_z: self.exit_z,
        };
        SignalState {
            entry: z <= self.entry_z,
            exit: self.exit_z.is_some_and(|threshold| z >= threshold),
        }
    }

    fn reading(&self) -> Reading {
        self.last.clone()
    }
}

/// Entry when `ctx.news.score >= min_score` and (if `lookback_hours` is
/// set) the reading is within that window of the current bar. No `exit`
/// condition is defined for this signal — always `false`. No data (`ctx.news
/// == None`) means no entry, never an error.
pub struct NewsSentiment {
    min_score: Decimal,
    lookback_hours: Option<u32>,
    last: Reading,
}

impl NewsSentiment {
    fn new(min_score: Decimal, lookback_hours: Option<u32>) -> Self {
        Self {
            min_score,
            lookback_hours,
            last: Reading::NotReady,
        }
    }
}

impl Signal for NewsSentiment {
    fn update(&mut self, bar: &Bar, ctx: &EvalCtx) -> SignalState {
        // Every early return below is "no reading in the window this bar".
        self.last = Reading::NotReady;
        let Some(news) = ctx.news else {
            return SignalState {
                entry: false,
                exit: false,
            };
        };
        if let Some(hours) = self.lookback_hours {
            // Both ops are `checked_*`: a huge `lookback_hours` or extreme
            // `ts_ns` values must never panic (overflow-checks are on in
            // debug/test). Overflow on either computation is treated as
            // "can't establish the reading is in-window" -> no signal,
            // never a crash.
            let Some(max_age_ns) = i64::from(hours).checked_mul(3_600_000_000_000) else {
                return SignalState {
                    entry: false,
                    exit: false,
                };
            };
            let Some(age_ns) = bar.ts_ns.checked_sub(news.ts_ns) else {
                return SignalState {
                    entry: false,
                    exit: false,
                };
            };
            // A negative age means the news is timestamped after the bar
            // (out of order / future-dated) -> out-of-window, no entry.
            if age_ns < 0 || age_ns > max_age_ns {
                return SignalState {
                    entry: false,
                    exit: false,
                };
            }
        }
        self.last = Reading::News {
            score: news.score,
            min_score: self.min_score,
        };
        SignalState {
            entry: news.score >= self.min_score,
            exit: false,
        }
    }

    fn reading(&self) -> Reading {
        self.last.clone()
    }
}

/// Entry when funding is beyond `threshold_bps` in the configured
/// direction. No `exit` condition defined — always `false`. No data
/// (`ctx.funding == None`) means no entry.
pub struct FundingRateExtreme {
    threshold_bps: Decimal,
    direction: FundingDirection,
    last: Reading,
}

impl FundingRateExtreme {
    fn new(threshold_bps: Decimal, direction: FundingDirection) -> Self {
        Self {
            threshold_bps,
            direction,
            last: Reading::NotReady,
        }
    }
}

impl Signal for FundingRateExtreme {
    fn update(&mut self, _bar: &Bar, ctx: &EvalCtx) -> SignalState {
        let Some(funding) = ctx.funding else {
            self.last = Reading::NotReady;
            return SignalState {
                entry: false,
                exit: false,
            };
        };
        self.last = Reading::Funding {
            rate_bps: funding.rate_bps,
            threshold_bps: self.threshold_bps,
        };
        let entry = match self.direction {
            FundingDirection::LongCrowded => funding.rate_bps >= self.threshold_bps,
            FundingDirection::ShortCrowded => funding.rate_bps <= -self.threshold_bps,
        };
        SignalState { entry, exit: false }
    }

    fn reading(&self) -> Reading {
        self.last.clone()
    }
}

/// Validated, `Decimal`-converted signal config, built once by
/// `Interpreter::new()` from `contracts::spec::Signal`. `build()`
/// instantiates a fresh, stateful `Signal` impl per symbol.
#[derive(Debug, Clone)]
pub enum SignalConfig {
    SmaCross {
        fast: u32,
        slow: u32,
    },
    RsiThreshold {
        period: u32,
        enter_below: Decimal,
        exit_above: Option<Decimal>,
    },
    ZscoreReversion {
        lookback_bars: u32,
        entry_z: Decimal,
        exit_z: Option<Decimal>,
    },
    NewsSentiment {
        min_score: Decimal,
        lookback_hours: Option<u32>,
    },
    FundingRateExtreme {
        threshold_bps: Decimal,
        direction: FundingDirection,
    },
}

impl SignalConfig {
    pub fn from_spec(signal: &SpecSignal) -> Result<Self, EngineError> {
        match signal {
            SpecSignal::SmaCross { fast, slow, .. } => {
                if *fast == 0 {
                    return Err(EngineError::InvalidSpec(
                        "sma_cross: fast must be > 0".into(),
                    ));
                }
                if fast >= slow {
                    return Err(EngineError::InvalidSpec(format!(
                        "sma_cross: fast ({fast}) must be < slow ({slow})"
                    )));
                }
                Ok(Self::SmaCross {
                    fast: *fast,
                    slow: *slow,
                })
            }
            SpecSignal::RsiThreshold {
                period,
                enter_below,
                exit_above,
                ..
            } => {
                if *period == 0 {
                    return Err(EngineError::InvalidSpec(
                        "rsi_threshold: period must be > 0".into(),
                    ));
                }
                let enter_below = f64_to_decimal("rsi_threshold.enter_below", *enter_below)?;
                let exit_above = exit_above
                    .map(|v| f64_to_decimal("rsi_threshold.exit_above", v))
                    .transpose()?;
                Ok(Self::RsiThreshold {
                    period: *period,
                    enter_below,
                    exit_above,
                })
            }
            SpecSignal::ZscoreReversion {
                lookback_bars,
                entry_z,
                exit_z,
                ..
            } => {
                if *lookback_bars == 0 {
                    return Err(EngineError::InvalidSpec(
                        "zscore_reversion: lookback_bars must be > 0".into(),
                    ));
                }
                let entry_z = f64_to_decimal("zscore_reversion.entry_z", *entry_z)?;
                let exit_z = exit_z
                    .map(|v| f64_to_decimal("zscore_reversion.exit_z", v))
                    .transpose()?;
                Ok(Self::ZscoreReversion {
                    lookback_bars: *lookback_bars,
                    entry_z,
                    exit_z,
                })
            }
            SpecSignal::NewsSentiment {
                min_score,
                lookback_hours,
                ..
            } => {
                let min_score = f64_to_decimal("news_sentiment.min_score", *min_score)?;
                Ok(Self::NewsSentiment {
                    min_score,
                    lookback_hours: *lookback_hours,
                })
            }
            SpecSignal::FundingRateExtreme {
                threshold_bps,
                direction,
                ..
            } => {
                let threshold_bps =
                    f64_to_decimal("funding_rate_extreme.threshold_bps", *threshold_bps)?;
                Ok(Self::FundingRateExtreme {
                    threshold_bps,
                    direction: *direction,
                })
            }
        }
    }

    pub fn build(&self) -> Box<dyn Signal> {
        match self {
            Self::SmaCross { fast, slow } => Box::new(SmaCross::new(*fast, *slow)),
            Self::RsiThreshold {
                period,
                enter_below,
                exit_above,
            } => Box::new(RsiThreshold::new(*period, *enter_below, *exit_above)),
            Self::ZscoreReversion {
                lookback_bars,
                entry_z,
                exit_z,
            } => Box::new(ZscoreReversion::new(*lookback_bars, *entry_z, *exit_z)),
            Self::NewsSentiment {
                min_score,
                lookback_hours,
            } => Box::new(NewsSentiment::new(*min_score, *lookback_hours)),
            Self::FundingRateExtreme {
                threshold_bps,
                direction,
            } => Box::new(FundingRateExtreme::new(*threshold_bps, *direction)),
        }
    }
}

/// Combine each signal's entry (or exit) bool per the spec's `Entry.rule`:
/// `AllSignals` = AND, `AnySignal` = OR. An empty signal list is `false`
/// either way (defensive — `Interpreter::new()` already rejects specs with
/// zero signals, so this never actually happens in practice).
pub fn combine(rule: EntryRule, flags: &[bool]) -> bool {
    match rule {
        EntryRule::AllSignals => !flags.is_empty() && flags.iter().all(|f| *f),
        EntryRule::AnySignal => flags.iter().any(|f| *f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(close: i64) -> Bar {
        Bar {
            open: Decimal::from(close),
            high: Decimal::from(close),
            low: Decimal::from(close),
            close: Decimal::from(close),
            // Non-zero: a zero-volume bar is now "nothing traded" and
            // fills nothing (backtester's volume gate).
            volume: Decimal::ONE,
            ts_ns: 0,
        }
    }

    fn ctx(positions: &[crate::Position]) -> EvalCtx<'_> {
        EvalCtx {
            positions,
            working_orders: Some(&[]),
            equity: Decimal::from(100_000),
            day_start_equity: Decimal::from(100_000),
            peak_equity: Decimal::from(100_000),
            news: None,
            funding: None,
        }
    }

    /// The reading is what `update` computed, and says so before there is
    /// anything to compute: RSI(2) of 20, 19, 18 is 0 (every move down).
    #[test]
    fn an_rsi_reading_is_the_value_update_decided_on() {
        let mut signal = RsiThreshold::new(2, Decimal::from(10), Some(Decimal::from(60)));
        let none: Vec<crate::Position> = Vec::new();
        assert_eq!(signal.reading(), Reading::NotReady);
        signal.update(&bar(20), &ctx(&none));
        signal.update(&bar(19), &ctx(&none));
        let state = signal.update(&bar(18), &ctx(&none));
        assert!(state.entry);
        assert_eq!(
            signal.reading(),
            Reading::Rsi {
                period: 2,
                value: Decimal::ZERO,
                enter_below: Decimal::from(10),
                exit_above: Some(Decimal::from(60)),
            }
        );
        assert_eq!(
            signal.reading().to_string(),
            "RSI(2) 0 (enter below 10, exit above 60)"
        );
    }

    /// A z-score whose window went flat reads NotReady again, rather than
    /// keeping an old z that no longer decides anything.
    #[test]
    fn a_reading_that_stops_existing_is_not_kept() {
        let mut signal = ZscoreReversion::new(2, Decimal::from(-1), None);
        let none: Vec<crate::Position> = Vec::new();
        signal.update(&bar(10), &ctx(&none));
        signal.update(&bar(12), &ctx(&none));
        assert!(matches!(signal.reading(), Reading::Zscore { .. }));
        signal.update(&bar(12), &ctx(&none));
        assert_eq!(
            signal.reading(),
            Reading::NotReady,
            "a flat window has no z"
        );
        assert_eq!(Reading::NotReady.to_string(), "warming up");
    }

    #[test]
    fn readings_print_rounded_to_two_places() {
        let r = Reading::Sma {
            fast: "101.23456".parse().unwrap(),
            slow: "99.5".parse().unwrap(),
        };
        assert_eq!(r.to_string(), "fast SMA 101.23 / slow SMA 99.5");
    }

    // fast=1 (== close), slow=2. Closes 10,10,12,12,8:
    // bar2: fast=10,slow=10 -> not above (equal). bar3: fast=12,slow=11 -> cross
    // above -> entry. bar4: fast=12,slow=12 -> not above -> cross below -> exit.
    // bar5: fast=8,slow=10 -> stays not-above -> nothing.
    #[test]
    fn sma_cross_fires_entry_then_exit_at_the_crossing_bars() {
        let mut signal = SmaCross::new(1, 2);
        let no_positions: Vec<crate::Position> = Vec::new();
        let states: Vec<SignalState> = [10, 10, 12, 12, 8]
            .into_iter()
            .map(|close| signal.update(&bar(close), &ctx(&no_positions)))
            .collect();
        assert_eq!(
            states[0],
            SignalState {
                entry: false,
                exit: false
            }
        ); // warmup (slow)
        assert_eq!(
            states[1],
            SignalState {
                entry: false,
                exit: false
            }
        ); // equal, no event
        assert_eq!(
            states[2],
            SignalState {
                entry: true,
                exit: false
            }
        ); // cross above
        assert_eq!(
            states[3],
            SignalState {
                entry: false,
                exit: true
            }
        ); // cross below
        assert_eq!(
            states[4],
            SignalState {
                entry: false,
                exit: false
            }
        ); // no re-cross
    }

    // Same closes as the Rsi known-value test: RSI sequence None,None,50,75.
    // enter_below=60 -> RSI=50 is below -> entry. exit_above=70 -> RSI=75 is
    // above -> exit.
    #[test]
    fn rsi_threshold_entry_and_exit_boundaries() {
        let mut signal = RsiThreshold::new(2, Decimal::from(60), Some(Decimal::from(70)));
        let no_positions: Vec<crate::Position> = Vec::new();
        let states: Vec<SignalState> = [10, 12, 10, 12]
            .into_iter()
            .map(|close| signal.update(&bar(close), &ctx(&no_positions)))
            .collect();
        assert_eq!(
            states[0],
            SignalState {
                entry: false,
                exit: false
            }
        );
        assert_eq!(
            states[1],
            SignalState {
                entry: false,
                exit: false
            }
        );
        assert_eq!(
            states[2],
            SignalState {
                entry: true,
                exit: false
            }
        ); // RSI 50 < 60
        assert_eq!(
            states[3],
            SignalState {
                entry: false,
                exit: true
            }
        ); // RSI 75 > 70
    }

    // lookback=2, closes 10,10,20,5:
    // bar2: window [10,10] mean=10 stddev=0 -> guarded: no signal regardless
    //   of thresholds.
    // bar3: window [10,20] mean=15 stddev=5 -> z=(20-15)/5=1 -> exit (>=0.5),
    //   not entry (1 <= -0.5 is false).
    // bar4: window [20,5] mean=12.5 stddev=7.5 -> z=(5-12.5)/7.5=-1 -> entry
    //   (-1 <= -0.5), not exit (-1 >= 0.5 is false).
    #[test]
    fn zscore_reversion_guards_zero_stddev_then_fires_on_boundaries() {
        let mut signal = ZscoreReversion::new(2, Decimal::new(-5, 1), Some(Decimal::new(5, 1)));
        let no_positions: Vec<crate::Position> = Vec::new();
        let states: Vec<SignalState> = [10, 10, 20, 5]
            .into_iter()
            .map(|close| signal.update(&bar(close), &ctx(&no_positions)))
            .collect();
        assert_eq!(
            states[0],
            SignalState {
                entry: false,
                exit: false
            }
        ); // warmup
        assert_eq!(
            states[1],
            SignalState {
                entry: false,
                exit: false
            }
        ); // stddev==0 guard
        assert_eq!(
            states[2],
            SignalState {
                entry: false,
                exit: true
            }
        ); // z=1
        assert_eq!(
            states[3],
            SignalState {
                entry: true,
                exit: false
            }
        ); // z=-1
    }

    #[test]
    fn news_sentiment_no_data_means_no_entry() {
        let mut signal = NewsSentiment::new(Decimal::from(50), None);
        let no_positions: Vec<crate::Position> = Vec::new();
        assert_eq!(
            signal.update(&bar(100), &ctx(&no_positions)),
            SignalState {
                entry: false,
                exit: false
            }
        );
    }

    #[test]
    fn news_sentiment_entry_when_score_meets_threshold() {
        let mut signal = NewsSentiment::new(Decimal::from(50), None);
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.news = Some(crate::NewsInput {
            score: Decimal::from(60),
            ts_ns: 0,
        });
        assert_eq!(
            signal.update(&bar(100), &c),
            SignalState {
                entry: true,
                exit: false
            }
        );
    }

    #[test]
    fn news_sentiment_respects_lookback_hours() {
        let mut signal = NewsSentiment::new(Decimal::from(50), Some(1)); // 1 hour
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.news = Some(crate::NewsInput {
            score: Decimal::from(60),
            ts_ns: 0,
        });
        let mut stale_bar = bar(100);
        stale_bar.ts_ns = 2 * 3_600_000_000_000; // 2 hours after the news
        assert_eq!(
            signal.update(&stale_bar, &c),
            SignalState {
                entry: false,
                exit: false
            }
        );
    }

    // Regression for the totality hole where `max_age_ns = i64::from(hours)
    // * 3_600_000_000_000` and `age_ns = bar.ts_ns - news.ts_ns` used raw i64
    // ops that panicked under overflow-checks. `lookback_hours = u32::MAX`
    // guarantees `max_age_ns`'s multiplication overflows i64; `news.ts_ns =
    // i64::MIN` with `bar.ts_ns = i64::MAX` guarantees the subtraction
    // overflows too. Either overflow must degrade to no-signal, never panic.
    #[test]
    fn news_sentiment_extreme_lookback_and_timestamps_never_panics() {
        let mut signal = NewsSentiment::new(Decimal::from(50), Some(u32::MAX));
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.news = Some(crate::NewsInput {
            score: Decimal::from(60),
            ts_ns: i64::MIN,
        });
        let mut extreme_bar = bar(100);
        extreme_bar.ts_ns = i64::MAX;
        assert_eq!(
            signal.update(&extreme_bar, &c),
            SignalState {
                entry: false,
                exit: false
            }
        );
    }

    // Same overflow guard, but only the multiplication overflows (age_ns
    // itself is small and in-window) -- must still degrade to no-signal
    // rather than panicking on the `max_age_ns` computation.
    #[test]
    fn news_sentiment_lookback_multiplication_overflow_never_panics() {
        let mut signal = NewsSentiment::new(Decimal::from(50), Some(u32::MAX));
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.news = Some(crate::NewsInput {
            score: Decimal::from(60),
            ts_ns: 0,
        });
        assert_eq!(
            signal.update(&bar(100), &c),
            SignalState {
                entry: false,
                exit: false
            }
        );
    }

    // A negative age_ns (news timestamped after the bar) must be treated as
    // out-of-window, not as a valid "in the past" reading -- no entry even
    // though the score clears the threshold.
    #[test]
    fn news_sentiment_negative_age_is_out_of_window() {
        let mut signal = NewsSentiment::new(Decimal::from(50), Some(1));
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.news = Some(crate::NewsInput {
            score: Decimal::from(60),
            ts_ns: 3_600_000_000_000, // news timestamped 1 hour after epoch
        });
        assert_eq!(
            signal.update(&bar(0), &c), // bar at epoch: age_ns < 0
            SignalState {
                entry: false,
                exit: false
            }
        );
    }

    #[test]
    fn funding_rate_extreme_no_data_means_no_entry() {
        let mut signal = FundingRateExtreme::new(Decimal::from(15), FundingDirection::ShortCrowded);
        let no_positions: Vec<crate::Position> = Vec::new();
        assert_eq!(
            signal.update(&bar(100), &ctx(&no_positions)),
            SignalState {
                entry: false,
                exit: false
            }
        );
    }

    #[test]
    fn funding_rate_extreme_short_crowded_direction() {
        let mut signal = FundingRateExtreme::new(Decimal::from(15), FundingDirection::ShortCrowded);
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.funding = Some(crate::FundingInput {
            rate_bps: Decimal::from(-20),
        });
        assert_eq!(
            signal.update(&bar(100), &c),
            SignalState {
                entry: true,
                exit: false
            }
        );

        c.funding = Some(crate::FundingInput {
            rate_bps: Decimal::from(-10),
        });
        assert_eq!(
            signal.update(&bar(100), &c),
            SignalState {
                entry: false,
                exit: false
            }
        );
    }

    #[test]
    fn funding_rate_extreme_long_crowded_direction() {
        let mut signal = FundingRateExtreme::new(Decimal::from(15), FundingDirection::LongCrowded);
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.funding = Some(crate::FundingInput {
            rate_bps: Decimal::from(20),
        });
        assert_eq!(
            signal.update(&bar(100), &c),
            SignalState {
                entry: true,
                exit: false
            }
        );
    }

    #[test]
    fn signal_config_from_spec_rejects_fast_greater_or_equal_slow() {
        let bad = SpecSignal::SmaCross {
            id: "x".into(),
            fast: 10,
            slow: 10,
        };
        assert!(SignalConfig::from_spec(&bad).is_err());
    }

    #[test]
    fn signal_config_from_spec_rejects_zero_period() {
        let bad = SpecSignal::SmaCross {
            id: "x".into(),
            fast: 0,
            slow: 5,
        };
        assert!(SignalConfig::from_spec(&bad).is_err());
    }

    #[test]
    fn signal_config_builds_a_working_sma_cross() {
        let ok = SpecSignal::SmaCross {
            id: "x".into(),
            fast: 1,
            slow: 2,
        };
        let config = SignalConfig::from_spec(&ok).unwrap();
        let mut signal = config.build();
        let no_positions: Vec<crate::Position> = Vec::new();
        signal.update(&bar(10), &ctx(&no_positions));
        let state = signal.update(&bar(10), &ctx(&no_positions));
        assert_eq!(
            state,
            SignalState {
                entry: false,
                exit: false
            }
        );
    }

    #[test]
    fn combine_all_signals_is_and_any_signal_is_or() {
        assert!(combine(EntryRule::AllSignals, &[true, true]));
        assert!(!combine(EntryRule::AllSignals, &[true, false]));
        assert!(!combine(EntryRule::AllSignals, &[]));
        assert!(combine(EntryRule::AnySignal, &[false, true]));
        assert!(!combine(EntryRule::AnySignal, &[false, false]));
        assert!(!combine(EntryRule::AnySignal, &[]));
    }
}
