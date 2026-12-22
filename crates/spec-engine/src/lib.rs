//! THE strategy-spec interpreter. `bot-runtime` (live/paper) and
//! `tools/backtester` share this crate — interpretation logic is never
//! forked, which is what makes "one spec, three environments" enforceable
//! by the compiler.
//!
//! Deterministic: no wall clock, no RNG, no I/O. Time comes only from
//! `Bar::ts_ns`. All money/size arithmetic is `rust_decimal::Decimal`; the
//! spec's `f64` parameters are converted to `Decimal` exactly once, at
//! `Interpreter::new()`. The interpreter emits abstract `Intent`s, never
//! broker orders.

mod dca;
mod exit;
mod indicators;
mod interpreter;
mod risk;
mod signals;
mod sizing;
mod strategy_engine;
pub mod timeframe;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use dca::DcaInterpreter;
pub use interpreter::{bars_rested, EntryBlock, Interpreter, SignalReading, MAX_ENTRY_REST_BARS};
pub use risk::EntryLimit;
pub use signals::Reading;
pub use strategy_engine::StrategyEngine;

/// One closed timeframe-bar for a symbol, at the spec's `schedule.timeframe`.
/// Aggregating raw `md.bars.1m` up to this timeframe, and resolving
/// `Universe::Screen` to a concrete symbol list, are the runtime's job —
/// spec-engine only ever sees resolved symbols and timeframe bars.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bar {
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    pub ts_ns: i64,
}

/// A currently-open position, as reported by the runtime. Authoritative:
/// the interpreter reconciles its own per-symbol tracking to this every bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub symbol: String,
    pub qty: Decimal,
    pub avg_price: Decimal,
}

/// A synthetic news-sentiment reading for the `NewsSentiment` signal. `None`
/// in `EvalCtx` until the `news_sentiment` feed lands live; unit tests
/// supply this directly.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NewsInput {
    pub score: Decimal,
    pub ts_ns: i64,
}

/// A synthetic funding-rate reading for the `FundingRateExtreme` signal.
/// `None` in `EvalCtx` until the `funding_rates` feed lands live.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FundingInput {
    pub rate_bps: Decimal,
}

/// Which way an order trades at the broker. Deliberately not [`Side`]: a buy
/// opens a long OR covers a short, so an order's direction alone does not say
/// what it does to a position. [`Side::entry_order_side`] is the one mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderSide {
    Buy,
    Sell,
}

/// An order THIS strategy placed that the broker still holds open (#154).
///
/// "This strategy" is the attribution core-api records at intent time
/// (`order_submissions.strategy_id`), matched against the broker's own open
/// orders -- so it is a live broker fact, never a timer or a memory of what
/// was sent. The backtester supplies the same fact from its queue of decided
/// but not yet filled intents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkingOrder {
    pub symbol: String,
    pub side: OrderSide,
    /// When the order was submitted, in unix nanoseconds -- the broker's own
    /// `submitted_at` live, [`StrategyEngine::submission_ns`] of the deciding
    /// bar in the backtest. How long an entry has rested is derived from this,
    /// never from memory, so a restart cannot reset it
    /// ([`bars_rested`]).
    pub submitted_ns: i64,
}

/// The portfolio/market snapshot at the bar being evaluated.
#[derive(Debug, Clone, Copy)]
pub struct EvalCtx<'a> {
    pub positions: &'a [Position],
    /// This strategy's own orders still open at the broker. An entry here with
    /// no position yet is an entry in flight: the interpreter neither drops its
    /// tracking nor enters that symbol again until it fills or the broker lets
    /// it go (#154).
    ///
    /// `None` means they could not be read. A symbol with a position is
    /// decided as ever; a symbol without one is never entered on that guess.
    pub working_orders: Option<&'a [WorkingOrder]>,
    pub equity: Decimal,
    pub day_start_equity: Decimal,
    pub peak_equity: Decimal,
    pub news: Option<NewsInput>,
    pub funding: Option<FundingInput>,
}

/// Position direction. `Interpreter::new` takes this as an explicit
/// argument (never read off `contracts::spec::StrategySpec`, which has no
/// `side` field at all — only the v0.2 `SignalBasedBody` does) — see
/// `StrategyEngine::build`/`from_any` for where a spec's side is resolved
/// into this before construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Long,
    Short,
}

impl Side {
    /// The broker side an entry in this direction trades: a long is opened by
    /// a buy, a short by a sell. The reducing side (a long's stop, a short's
    /// cover) is the other one.
    pub fn entry_order_side(self) -> OrderSide {
        match self {
            Side::Long => OrderSide::Buy,
            Side::Short => OrderSide::Sell,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExitReason {
    StopLoss,
    TakeProfit,
    TrailingStop,
    TimeStop,
    Signal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HaltReason {
    DailyLossKill,
    MaxDrawdownKill,
}

/// What the interpreter emits. Never an order — the runtime translates
/// intents into broker orders (bot-runtime) or simulated fills (backtester).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Intent {
    Enter {
        symbol: String,
        side: Side,
        /// Fraction of equity (0..=1) the runtime multiplies by portfolio
        /// value to size the position.
        target_fraction: Decimal,
        /// The exit legs this entry's ATR resolved to (SOXL desk D2). Empty
        /// for every spec without an `exit.atr` block, which keeps each leg at
        /// the spec's own percent exactly as before. The runtime prices the
        /// broker-held bracket from these, and the backtester its fills, so
        /// the stop the broker holds is the stop the interpreter evaluates.
        #[serde(default, skip_serializing_if = "ExitOverride::is_empty")]
        exit_override: ExitOverride,
    },
    Exit {
        symbol: String,
        reason: ExitReason,
    },
    /// A fixed-notional accumulating buy (e.g. a DCA cadence firing). Additive
    /// beside `Enter`: `Enter` opens a fresh position sized by `target_fraction`
    /// of equity; `Buy` spends a fixed `notional` and merges into any existing
    /// position via a qty-weighted average (`tools/backtester/src/portfolio.rs`).
    Buy {
        symbol: String,
        notional: Decimal,
    },
    Halt {
        reason: HaltReason,
    },
    /// Withdraw this strategy's own resting entry on `symbol` (the order on
    /// `side`'s entry side): it has rested unfilled for
    /// [`MAX_ENTRY_REST_BARS`] bars (#154). Emitted again on every
    /// later bar the entry still works, so a cancel that did not take is
    /// retried. Live, the runtime cancels those orders by id; the backtester
    /// drops the queued entry.
    CancelEntry {
        symbol: String,
        side: Side,
    },
}

/// Percent exit legs resolved for ONE position at its entry, replacing the
/// spec's own percent for each leg that is `Some` (SOXL desk D2).
///
/// Each is a percent of the DECISION close, like the spec's own percents, so
/// every consumer keeps measuring it from the reference it already uses (the
/// interpreter and backtester from entry, bot-runtime from the mark). A leg is
/// `Some` only when the spec gave it an ATR multiple; it is then
/// `min(multiple × ATR / close × 100, the leg's spec percent)` — the spec
/// percent is always the outer bound, so a spec's worst-case loss is still its
/// `stop_loss_pct`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_loss_pct: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit_pct: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing_stop_pct: Option<Decimal>,
}

impl ExitOverride {
    /// No leg overridden: the spec's percents apply unchanged.
    pub fn is_empty(&self) -> bool {
        self.stop_loss_pct.is_none()
            && self.take_profit_pct.is_none()
            && self.trailing_stop_pct.is_none()
    }

    /// The stop this position uses, given the spec's own `stop_loss_pct`.
    pub fn stop_loss_or(&self, spec: Decimal) -> Decimal {
        self.stop_loss_pct.unwrap_or(spec)
    }

    /// The target this position uses, given the spec's own `take_profit_pct`.
    pub fn take_profit_or(&self, spec: Option<Decimal>) -> Option<Decimal> {
        self.take_profit_pct.or(spec)
    }

    /// The trailing distance this position uses, given the spec's own.
    pub fn trailing_stop_or(&self, spec: Option<Decimal>) -> Option<Decimal> {
        self.trailing_stop_pct.or(spec)
    }
}

/// `Interpreter::new()` is the single validation gate for cross-field spec
/// semantics `contracts::spec` deliberately leaves out (sma fast < slow,
/// exit-threshold consistency, etc). Never a panic.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum EngineError {
    #[error("invalid spec: {0}")]
    InvalidSpec(String),
}

/// Convert one of the spec's `f64` parameters to `Decimal`, once, at the
/// `new()` boundary. `field` is a dotted path used only for the error
/// message, e.g. `f64_to_decimal("exit.stop_loss_pct", spec.exit.stop_loss_pct)`.
pub(crate) fn f64_to_decimal(field: &str, value: f64) -> Result<Decimal, EngineError> {
    Decimal::from_f64_retain(value).ok_or_else(|| {
        EngineError::InvalidSpec(format!("{field}: {value} is not a finite decimal"))
    })
}

/// `base * (1 + pct/100)` if `add`, else `base * (1 - pct/100)`. Used for
/// every percent-of-price/equity level (exit thresholds, kill-switch
/// floors). Checked throughout so an extreme `base`/`pct` combination
/// yields `None` (the caller treats the check as "not triggered") rather
/// than panicking — this is what keeps `Interpreter::on_bar` total over
/// arbitrary Decimal inputs (see Task 8's proptests).
pub(crate) fn checked_pct_level(base: Decimal, pct: Decimal, add: bool) -> Option<Decimal> {
    let hundred = Decimal::from(100);
    let ratio = pct.checked_div(hundred)?;
    let factor = if add {
        Decimal::ONE.checked_add(ratio)?
    } else {
        Decimal::ONE.checked_sub(ratio)?
    };
    base.checked_mul(factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f64_to_decimal_converts_a_normal_value() {
        assert_eq!(f64_to_decimal("x", 12.5).unwrap(), Decimal::new(125, 1));
    }

    #[test]
    fn f64_to_decimal_rejects_nan() {
        assert!(f64_to_decimal("x", f64::NAN).is_err());
    }

    #[test]
    fn checked_pct_level_computes_a_stop_below_base() {
        let level = checked_pct_level(Decimal::from(100), Decimal::from(5), false).unwrap();
        assert_eq!(level, Decimal::from(95));
    }

    #[test]
    fn checked_pct_level_computes_a_target_above_base() {
        let level = checked_pct_level(Decimal::from(100), Decimal::from(20), true).unwrap();
        assert_eq!(level, Decimal::from(120));
    }

    #[test]
    fn intent_buy_variant_constructs_and_round_trips_through_json() {
        let intent = Intent::Buy {
            symbol: "BTC-USD.X".to_string(),
            notional: Decimal::new(10000, 2), // 100.00
        };
        let json = serde_json::to_string(&intent).unwrap();
        let back: Intent = serde_json::from_str(&json).unwrap();
        assert_eq!(intent, back);
    }
}
