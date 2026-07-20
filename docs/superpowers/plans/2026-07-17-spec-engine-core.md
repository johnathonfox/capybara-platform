# spec-engine core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the `spec-engine` crate — a pure, deterministic `Interpreter` that turns a validated `StrategySpec` plus one incremental market bar at a time into abstract trading `Intent`s, shared unmodified by `bot-runtime` and `backtester`.

**Architecture:** A stateful `Interpreter` constructed once from `&StrategySpec` (all cross-field validation and `f64`→`Decimal` conversion happens here, never again) and then fed bars one symbol at a time via `on_bar(symbol, bar, ctx) -> Vec<Intent>`. Internally it composes four pure building blocks — incremental indicators, signal evaluators, a sizing function, and exit/risk priority checks — each in its own module, orchestrated per-symbol by `interpreter.rs`.

**Tech Stack:** Rust, `rust_decimal` (with `maths` feature for `sqrt`, `proptest` feature for property-test generation), `contracts` crate (`StrategySpec` and friends), `thiserror`, `serde`, `proptest` (dev).

## Global Constraints

- One interpreter (principle #8): this crate is THE strategy-interpretation logic; `bot-runtime` and `backtester` call it, neither reimplements any of it — never fork.
- Determinism: no wall clock, no RNG, no I/O; time comes only from `Bar::ts_ns`; the same bar stream + spec produces byte-identical intents every run, in every environment.
- Money is never a float: all prices/sizes/derived levels are `rust_decimal::Decimal`; the spec's `f64` parameters are converted to `Decimal` exactly once, at the `new()` boundary.
- spec-engine emits intents, never orders: it never builds a broker order or touches the order path.
- `Interpreter::new()` is the single validation gate for cross-field semantics `contracts::spec` deliberately leaves out; on violation it returns `EngineError`, never panics.
- `clippy -D warnings` and `cargo fmt --all --check` must both pass (the CI gate — see root `CLAUDE.md`).

---

## File Structure

```
crates/spec-engine/
  Cargo.toml            contracts, rust_decimal (maths [+proptest dev]), serde, thiserror, proptest (dev)
  src/lib.rs             pub api: Interpreter, Intent, Side, ExitReason, HaltReason, Bar, EvalCtx,
                          Position, NewsInput, FundingInput, EngineError; pub(crate) helpers
                          f64_to_decimal, checked_pct_level
  src/indicators.rs      Sma, Rsi (Wilder), RollingStats (mean + population stddev), RealizedVol
  src/signals.rs         Signal trait + SignalState + the 5 signal impls + SignalConfig + combine()
  src/sizing.rs           SizingParams + target_fraction()
  src/exit.rs             PositionTrack, ExitParams, evaluate_exit() (stop > trailing > take_profit >
                          time > signal priority)
  src/risk.rs             RiskParams, check_kill_switches(), existing_gross_exposure(),
                          can_open_position()
  src/interpreter.rs      Interpreter: new() validation + on_bar() orchestration + per-symbol state
```

Module visibility: only `lib.rs`'s items above are `pub`; `indicators`/`signals`/`sizing`/`exit`/`risk`
are private `mod` declarations in `lib.rs` (added incrementally, one per task) whose own items are
`pub` so sibling modules within the crate can reach them (e.g. `crate::signals::Signal`), while
external crates only ever see `spec_engine::{Interpreter, Intent, ...}`.

**Assumptions flagged up front** (the design doc and `contracts::spec` don't pin these down; stated
here so a reviewer can object before code lands):

1. **`RealizedVol` annualization factor** is derived purely from consecutive `Bar::ts_ns` deltas
   (`sqrt(seconds_per_year / elapsed_seconds_between_bars)`), not from `Schedule::Timeframe`. This
   keeps the indicator deterministic and IO-free (only `bar.ts_ns`, per the determinism constraint)
   and needs no plumbing of the spec's timeframe into `indicators.rs`.
2. **`RealizedVol`'s lookback** is a fixed internal constant, `REALIZED_VOL_LOOKBACK_BARS = 20`
   (defined in `interpreter.rs`), because `Sizing::VolTarget` in `contracts/src/spec.rs` carries no
   lookback field.
3. **VolTarget sizing formula is implemented verbatim** from the design doc —
   `min(annual_vol_target_pct / realized_vol, max_position_pct) / 100` — even though the ratio
   `annual_vol_target_pct / realized_vol` and `max_position_pct` are not obviously the same unit.
   This is an inherited design decision, not re-derived here.
4. **`risk.max_gross_exposure`** is used directly as a fraction (0..1), not divided by 100 — confirmed
   against `contracts/schemas/examples/btc-reversion-v1.json`, which sets it to `0.5` (50%) while
   `daily_loss_kill_pct`/`max_drawdown_kill_pct` in the same fixture are plain percentage numbers
   (`2`, `8`) that DO get `/100` treatment. The two risk fields are intentionally different units.
5. **Existing gross exposure** (for the `max_gross_exposure` entry gate) is computed from
   `ctx.positions`' `qty * avg_price / equity`, not from the interpreter's own remembered
   `target_fraction` at entry time — because the design doc's list of interpreter-tracked
   per-position state (`entry_price`, `bars_held`, `trailing_high`) does not include
   `target_fraction`, and `ctx.positions` is stated to be authoritative.
6. **`NewsInput`/`FundingInput` shapes** aren't specified beyond "score"/"funding rate" — defined
   here as `NewsInput { score: Decimal, ts_ns: i64 }` and `FundingInput { rate_bps: Decimal }`,
   the minimum needed to implement the two signals' documented entry conditions.
7. **`FundingRateExtreme` direction semantics** are implemented literally per the design doc ("entry
   when funding beyond threshold in the configured direction") without asserting which economic
   direction is "correct" for a long-only v0.1 strategy — that judgment belongs to the spec author.
8. **Position-held bar counting**: `bars_held` is `0` on the entry bar and increments by 1 at the
   start of every subsequent bar the position is still open, before exit evaluation — so
   `time_stop_bars = N` fires once the position has been held for `N` bars *after* entry.

---

## Task 1: Crate scaffold — public types, errors, shared helpers

**Files:**
- Modify: `crates/spec-engine/Cargo.toml`
- Modify: `crates/spec-engine/src/lib.rs`

**Interfaces:**
- Consumes: nothing (leaf task).
- Produces (used by every later task): `Bar`, `Position`, `NewsInput`, `FundingInput`, `EvalCtx<'a>`,
  `Side`, `ExitReason`, `HaltReason`, `Intent`, `EngineError`,
  `pub(crate) fn f64_to_decimal(field: &str, value: f64) -> Result<Decimal, EngineError>`,
  `pub(crate) fn checked_pct_level(base: Decimal, pct: Decimal, add: bool) -> Option<Decimal>`.

Root `Cargo.toml`'s `[workspace.dependencies]` already has `proptest = "1"` (confirmed — no change
needed there). `rust_decimal` is pinned to `1.42.1` in `Cargo.lock`, which has both a `maths` feature
(`Decimal::sqrt` via `rust_decimal::MathematicalOps`) and a `proptest` feature (`impl
proptest::arbitrary::Arbitrary for Decimal`, generating arbitrary `Decimal` including huge/negative/
zero values via `Decimal::from_parts`) — both confirmed present in the vendored source.

- [ ] **Step 1: Write `Cargo.toml`**

```toml
[package]
name = "spec-engine"
version.workspace = true
edition.workspace = true

[dependencies]
contracts = { path = "../contracts" }
rust_decimal = { workspace = true, features = ["maths"] }
serde = { workspace = true }
thiserror = { workspace = true }

[dev-dependencies]
proptest = { workspace = true }
rust_decimal = { workspace = true, features = ["maths", "proptest"] }
```

- [ ] **Step 2: Write the failing test (compile-only placeholder won't do — write a real assertion)**

Replace `crates/spec-engine/src/lib.rs` entirely with:

```rust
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

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use thiserror::Error;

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

/// The portfolio/market snapshot at the bar being evaluated.
#[derive(Debug, Clone, Copy)]
pub struct EvalCtx<'a> {
    pub positions: &'a [Position],
    pub equity: Decimal,
    pub day_start_equity: Decimal,
    pub peak_equity: Decimal,
    pub news: Option<NewsInput>,
    pub funding: Option<FundingInput>,
}

/// v0.1 is long-only; `Short` is an additive later change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Long,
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
    },
    Exit {
        symbol: String,
        reason: ExitReason,
    },
    Halt {
        reason: HaltReason,
    },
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
    Decimal::from_f64_retain(value)
        .ok_or_else(|| EngineError::InvalidSpec(format!("{field}: {value} is not a finite decimal")))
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
}
```

- [ ] **Step 3: Run the tests — verify they fail first (crate didn't exist in this form)**

Run: `cargo test -p spec-engine`
Expected: compiles cleanly (this is a from-scratch write, not red/green on an existing impl — confirm
by temporarily checking out a blank `lib.rs` if you want to see it fail; otherwise proceed straight to
step 4 since the file above IS both the test and the implementation).

- [ ] **Step 4: Run the tests — verify they pass**

Run: `cargo test -p spec-engine`
Expected: `4 passed`

- [ ] **Step 5: Lint**

Run: `cargo fmt --all --check && cargo clippy -p spec-engine --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Commit**

```bash
git add crates/spec-engine/Cargo.toml crates/spec-engine/src/lib.rs
git commit -m "feat(spec-engine): crate scaffold — public types, EngineError, decimal helpers"
```

---

## Task 2: `indicators.rs` — Sma, Rsi, RollingStats, RealizedVol

**Files:**
- Create: `crates/spec-engine/src/indicators.rs`
- Modify: `crates/spec-engine/src/lib.rs` (add `mod indicators;`)

**Interfaces:**
- Consumes: nothing beyond `rust_decimal::Decimal` and `rust_decimal::MathematicalOps` (for `sqrt`).
- Produces (used by Task 3's signals and Task 7's interpreter):
  `Sma::new(period: usize) -> Self`, `Sma::update(&mut self, value: Decimal) -> Option<Decimal>`;
  `Rsi::new(period: u32) -> Self`, `Rsi::update(&mut self, close: Decimal) -> Option<Decimal>`;
  `RollingStats::new(lookback: usize) -> Self`,
  `RollingStats::update(&mut self, value: Decimal) -> Option<(Decimal, Decimal)>` (mean, population
  stddev); `RealizedVol::new(lookback: usize) -> Self`,
  `RealizedVol::update(&mut self, close: Decimal, ts_ns: i64) -> Option<Decimal>` (annualized vol as
  a percentage, e.g. `25` means 25%).

All four are recompute-from-window each call (not incrementally-accumulated sums) — this is a
deliberate simplicity choice (KISS/YAGNI): windows are small (tens of bars), the recompute is cheap
at bar-close cadence, and it avoids incremental floating-sum drift plus the bookkeeping needed to
safely roll back a `checked_add` that overflowed mid-update.

### Sma

- [ ] **Step 1: Write the failing test**

Create `crates/spec-engine/src/indicators.rs` with just this much:

```rust
//! Incremental, decimal, fixed-size rolling-window indicators. One instance
//! per symbol per indicator (owned by `signals::SignalConfig::build`'s
//! output or, for `RealizedVol`, by `interpreter::SymbolState`).

use std::collections::VecDeque;

use rust_decimal::{Decimal, MathematicalOps};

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
}
```

- [ ] **Step 2: Run — verify it fails**

Run: `cargo test -p spec-engine sma_returns_none_during_warmup_then_the_rolling_mean`
Expected: FAIL — `cannot find type Sma in this scope`.

- [ ] **Step 3: Implement `Sma`**

Add above the `#[cfg(test)]` block:

```rust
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
```

- [ ] **Step 4: Run — verify it passes**

Run: `cargo test -p spec-engine sma_returns_none_during_warmup_then_the_rolling_mean`
Expected: PASS

### Rsi (Wilder's)

- [ ] **Step 5: Write the failing test**

Append to the `mod tests` block:

```rust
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
```

- [ ] **Step 6: Run — verify it fails**

Run: `cargo test -p spec-engine rsi_wilder_known_values`
Expected: FAIL — `cannot find type Rsi in this scope`.

- [ ] **Step 7: Implement `Rsi`**

```rust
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
        let gain = if change > Decimal::ZERO { change } else { Decimal::ZERO };
        let loss = if change < Decimal::ZERO { change.checked_neg()? } else { Decimal::ZERO };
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
            let gain_numerator = self.avg_gain.checked_mul(period_minus_one)?.checked_add(gain)?;
            let loss_numerator = self.avg_loss.checked_mul(period_minus_one)?.checked_add(loss)?;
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
```

- [ ] **Step 8: Run — verify it passes**

Run: `cargo test -p spec-engine rsi_`
Expected: `2 passed`

### RollingStats

- [ ] **Step 9: Write the failing test**

```rust
    #[test]
    fn rolling_stats_none_during_warmup_then_zero_stddev_for_identical_values() {
        let mut stats = RollingStats::new(2);
        assert_eq!(stats.update(Decimal::from(5)), None);
        assert_eq!(stats.update(Decimal::from(5)), Some((Decimal::from(5), Decimal::ZERO)));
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
```

- [ ] **Step 10: Run — verify it fails**

Run: `cargo test -p spec-engine rolling_stats_`
Expected: FAIL — `cannot find type RollingStats in this scope`.

- [ ] **Step 11: Implement `RollingStats`**

```rust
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
```

- [ ] **Step 12: Run — verify it passes**

Run: `cargo test -p spec-engine rolling_stats_`
Expected: `2 passed`

### RealizedVol

- [ ] **Step 13: Write the failing test**

```rust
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
```

- [ ] **Step 14: Run — verify it fails**

Run: `cargo test -p spec-engine realized_vol_`
Expected: FAIL — `cannot find type RealizedVol in this scope`.

- [ ] **Step 15: Implement `RealizedVol`**

```rust
/// Bar-span-relative annualized realized volatility of close-to-close
/// returns, expressed as a percentage (e.g. `25` means 25%). Annualization
/// uses the elapsed time between the last two bars (`Bar::ts_ns`), not the
/// spec's declared timeframe, so it stays deterministic and IO-free.
const SECONDS_PER_YEAR: i64 = 31_557_600; // 365.25 days

pub struct RealizedVol {
    lookback: usize,
    returns: VecDeque<Decimal>,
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
        self.returns.push_back(ret);
        if self.returns.len() < self.lookback {
            return None;
        }

        let n = Decimal::from(self.returns.len() as u64);
        let mut sum = Decimal::ZERO;
        for r in &self.returns {
            sum = sum.checked_add(*r)?;
        }
        let mean = sum.checked_div(n)?;

        let mut sum_sq_dev = Decimal::ZERO;
        for r in &self.returns {
            let dev = r.checked_sub(mean)?;
            let sq = dev.checked_mul(dev)?;
            sum_sq_dev = sum_sq_dev.checked_add(sq)?;
        }
        let variance = sum_sq_dev.checked_div(n)?;
        let period_stddev = variance.sqrt()?;

        let elapsed_seconds = Decimal::from(elapsed_ns).checked_div(Decimal::from(1_000_000_000i64))?;
        if elapsed_seconds <= Decimal::ZERO {
            return None;
        }
        let periods_per_year = Decimal::from(SECONDS_PER_YEAR).checked_div(elapsed_seconds)?;
        let annualization = periods_per_year.sqrt()?;
        let annual_stddev = period_stddev.checked_mul(annualization)?;
        annual_stddev.checked_mul(Decimal::from(100))
    }
}
```

- [ ] **Step 16: Run — verify it passes**

Run: `cargo test -p spec-engine realized_vol_`
Expected: `3 passed`

- [ ] **Step 17: Wire the module into `lib.rs`**

In `crates/spec-engine/src/lib.rs`, add near the top (after the doc comment, before the `use`
statements):

```rust
mod indicators;
```

- [ ] **Step 18: Run the whole crate's tests**

Run: `cargo test -p spec-engine`
Expected: all green (previous 4 + 9 new = 13 passed).

- [ ] **Step 19: Lint**

Run: `cargo fmt --all --check && cargo clippy -p spec-engine --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 20: Commit**

```bash
git add crates/spec-engine/src/indicators.rs crates/spec-engine/src/lib.rs
git commit -m "feat(spec-engine): incremental indicators — Sma, Wilder Rsi, RollingStats, RealizedVol"
```

---

## Task 3: `signals.rs` — Signal trait + the 5 impls + SignalConfig + combine()

**Files:**
- Create: `crates/spec-engine/src/signals.rs`
- Modify: `crates/spec-engine/src/lib.rs` (add `mod signals;`)

**Interfaces:**
- Consumes: `Bar`, `EvalCtx`, `EngineError`, `f64_to_decimal` (Task 1, `crate::`); `Sma`, `Rsi`,
  `RollingStats` (Task 2, `crate::indicators::`); `contracts::spec::{Signal as SpecSignal, EntryRule,
  FundingDirection}`.
- Produces (used by Task 7's interpreter): `pub trait Signal { fn update(&mut self, bar: &Bar, ctx:
  &EvalCtx) -> SignalState; }`; `pub struct SignalState { pub entry: bool, pub exit: bool }`;
  `pub enum SignalConfig { .. }` with `SignalConfig::from_spec(signal: &contracts::spec::Signal) ->
  Result<Self, EngineError>` and `SignalConfig::build(&self) -> Box<dyn Signal>`;
  `pub fn combine(rule: contracts::spec::EntryRule, flags: &[bool]) -> bool`.

Validation (fast<slow, non-zero periods, f64→Decimal conversion) lives entirely in
`SignalConfig::from_spec` — the individual signal structs' constructors are infallible and take
already-converted `Decimal` params, so there is exactly one place a bad spec can be rejected.

### Scaffold + SmaCross

- [ ] **Step 1: Write the failing test**

Create `crates/spec-engine/src/signals.rs`:

```rust
//! The 5 spec-level signals. Each owns its own indicator state and is
//! evaluated fresh per symbol per bar via `Signal::update`. `SignalConfig`
//! is the validated, `Decimal`-converted config built once in
//! `Interpreter::new()`; `SignalConfig::build()` instantiates a fresh
//! `Box<dyn Signal>` for each symbol the interpreter first sees.

use contracts::spec::{EntryRule, FundingDirection, Signal as SpecSignal};
use rust_decimal::Decimal;

use crate::indicators::{Rsi, RollingStats, Sma};
use crate::{f64_to_decimal, Bar, EngineError, EvalCtx};

/// What a signal contributes to the bar's combined entry/exit decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalState {
    pub entry: bool,
    pub exit: bool,
}

/// Evaluated once per bar per symbol; owns whatever indicator state it
/// needs.
pub trait Signal {
    fn update(&mut self, bar: &Bar, ctx: &EvalCtx) -> SignalState;
}

/// Entry when the fast SMA crosses above the slow SMA; exit on cross below.
/// A crossing is edge-triggered (compares this bar's fast>slow to last
/// bar's), not level-triggered, so it fires exactly once per cross.
pub struct SmaCross {
    fast: Sma,
    slow: Sma,
    prev_above: Option<bool>,
}

impl SmaCross {
    fn new(fast: u32, slow: u32) -> Self {
        Self {
            fast: Sma::new(fast as usize),
            slow: Sma::new(slow as usize),
            prev_above: None,
        }
    }
}

impl Signal for SmaCross {
    fn update(&mut self, bar: &Bar, _ctx: &EvalCtx) -> SignalState {
        let (Some(fast), Some(slow)) = (self.fast.update(bar.close), self.slow.update(bar.close))
        else {
            return SignalState { entry: false, exit: false };
        };
        let above_now = fast > slow;
        let prev_above = self.prev_above.replace(above_now);
        match prev_above {
            Some(false) if above_now => SignalState { entry: true, exit: false },
            Some(true) if !above_now => SignalState { entry: false, exit: true },
            _ => SignalState { entry: false, exit: false },
        }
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
            volume: Decimal::ZERO,
            ts_ns: 0,
        }
    }

    fn ctx(positions: &[crate::Position]) -> EvalCtx<'_> {
        EvalCtx {
            positions,
            equity: Decimal::from(100_000),
            day_start_equity: Decimal::from(100_000),
            peak_equity: Decimal::from(100_000),
            news: None,
            funding: None,
        }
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
        assert_eq!(states[0], SignalState { entry: false, exit: false }); // warmup (slow)
        assert_eq!(states[1], SignalState { entry: false, exit: false }); // equal, no event
        assert_eq!(states[2], SignalState { entry: true, exit: false }); // cross above
        assert_eq!(states[3], SignalState { entry: false, exit: true }); // cross below
        assert_eq!(states[4], SignalState { entry: false, exit: false }); // no re-cross
    }
}
```

- [ ] **Step 2: Run — verify it passes** (this one's written implementation-first since the crossing
  logic needs to exist to even talk about what "fails" means; confirm it's green, then treat the next
  four signals as genuine red→green cycles)

Run: `cargo test -p spec-engine sma_cross_`
Expected: PASS (`1 passed`)

### RsiThreshold

- [ ] **Step 3: Write the failing test**

Append to `mod tests`:

```rust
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
        assert_eq!(states[0], SignalState { entry: false, exit: false });
        assert_eq!(states[1], SignalState { entry: false, exit: false });
        assert_eq!(states[2], SignalState { entry: true, exit: false }); // RSI 50 < 60
        assert_eq!(states[3], SignalState { entry: false, exit: true }); // RSI 75 > 70
    }
```

- [ ] **Step 4: Run — verify it fails**

Run: `cargo test -p spec-engine rsi_threshold_`
Expected: FAIL — `cannot find type RsiThreshold in this scope`.

- [ ] **Step 5: Implement `RsiThreshold`**

Add above `#[cfg(test)]`:

```rust
/// Entry when RSI < `enter_below`; exit when RSI > `exit_above` (if set).
pub struct RsiThreshold {
    rsi: Rsi,
    enter_below: Decimal,
    exit_above: Option<Decimal>,
}

impl RsiThreshold {
    fn new(period: u32, enter_below: Decimal, exit_above: Option<Decimal>) -> Self {
        Self {
            rsi: Rsi::new(period),
            enter_below,
            exit_above,
        }
    }
}

impl Signal for RsiThreshold {
    fn update(&mut self, bar: &Bar, _ctx: &EvalCtx) -> SignalState {
        let Some(value) = self.rsi.update(bar.close) else {
            return SignalState { entry: false, exit: false };
        };
        SignalState {
            entry: value < self.enter_below,
            exit: self.exit_above.is_some_and(|threshold| value > threshold),
        }
    }
}
```

- [ ] **Step 6: Run — verify it passes**

Run: `cargo test -p spec-engine rsi_threshold_`
Expected: PASS

### ZscoreReversion

- [ ] **Step 7: Write the failing test**

```rust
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
        assert_eq!(states[0], SignalState { entry: false, exit: false }); // warmup
        assert_eq!(states[1], SignalState { entry: false, exit: false }); // stddev==0 guard
        assert_eq!(states[2], SignalState { entry: false, exit: true }); // z=1
        assert_eq!(states[3], SignalState { entry: true, exit: false }); // z=-1
    }
```

- [ ] **Step 8: Run — verify it fails**

Run: `cargo test -p spec-engine zscore_reversion_`
Expected: FAIL — `cannot find type ZscoreReversion in this scope`.

- [ ] **Step 9: Implement `ZscoreReversion`**

```rust
/// z = (close - mean) / stddev over a rolling window. Entry when z <=
/// `entry_z`; exit when z >= `exit_z` (if set). `stddev == 0` means no
/// signal either way (division would be meaningless, not just unsafe).
pub struct ZscoreReversion {
    stats: RollingStats,
    entry_z: Decimal,
    exit_z: Option<Decimal>,
}

impl ZscoreReversion {
    fn new(lookback_bars: u32, entry_z: Decimal, exit_z: Option<Decimal>) -> Self {
        Self {
            stats: RollingStats::new(lookback_bars as usize),
            entry_z,
            exit_z,
        }
    }
}

impl Signal for ZscoreReversion {
    fn update(&mut self, bar: &Bar, _ctx: &EvalCtx) -> SignalState {
        let Some((mean, stddev)) = self.stats.update(bar.close) else {
            return SignalState { entry: false, exit: false };
        };
        if stddev == Decimal::ZERO {
            return SignalState { entry: false, exit: false };
        }
        let Some(z) = bar.close.checked_sub(mean).and_then(|d| d.checked_div(stddev)) else {
            return SignalState { entry: false, exit: false };
        };
        SignalState {
            entry: z <= self.entry_z,
            exit: self.exit_z.is_some_and(|threshold| z >= threshold),
        }
    }
}
```

- [ ] **Step 10: Run — verify it passes**

Run: `cargo test -p spec-engine zscore_reversion_`
Expected: PASS

### NewsSentiment

- [ ] **Step 11: Write the failing test**

```rust
    #[test]
    fn news_sentiment_no_data_means_no_entry() {
        let mut signal = NewsSentiment::new(Decimal::from(50), None);
        let no_positions: Vec<crate::Position> = Vec::new();
        assert_eq!(
            signal.update(&bar(100), &ctx(&no_positions)),
            SignalState { entry: false, exit: false }
        );
    }

    #[test]
    fn news_sentiment_entry_when_score_meets_threshold() {
        let mut signal = NewsSentiment::new(Decimal::from(50), None);
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.news = Some(crate::NewsInput { score: Decimal::from(60), ts_ns: 0 });
        assert_eq!(signal.update(&bar(100), &c), SignalState { entry: true, exit: false });
    }

    #[test]
    fn news_sentiment_respects_lookback_hours() {
        let mut signal = NewsSentiment::new(Decimal::from(50), Some(1)); // 1 hour
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.news = Some(crate::NewsInput { score: Decimal::from(60), ts_ns: 0 });
        let mut stale_bar = bar(100);
        stale_bar.ts_ns = 2 * 3_600_000_000_000; // 2 hours after the news
        assert_eq!(signal.update(&stale_bar, &c), SignalState { entry: false, exit: false });
    }
```

- [ ] **Step 12: Run — verify it fails**

Run: `cargo test -p spec-engine news_sentiment_`
Expected: FAIL — `cannot find type NewsSentiment in this scope`.

- [ ] **Step 13: Implement `NewsSentiment`**

```rust
/// Entry when `ctx.news.score >= min_score` and (if `lookback_hours` is
/// set) the reading is within that window of the current bar. No `exit`
/// condition is defined for this signal — always `false`. No data (`ctx.news
/// == None`) means no entry, never an error.
pub struct NewsSentiment {
    min_score: Decimal,
    lookback_hours: Option<u32>,
}

impl NewsSentiment {
    fn new(min_score: Decimal, lookback_hours: Option<u32>) -> Self {
        Self { min_score, lookback_hours }
    }
}

impl Signal for NewsSentiment {
    fn update(&mut self, bar: &Bar, ctx: &EvalCtx) -> SignalState {
        let Some(news) = ctx.news else {
            return SignalState { entry: false, exit: false };
        };
        if let Some(hours) = self.lookback_hours {
            let max_age_ns = i64::from(hours) * 3_600_000_000_000;
            let age_ns = bar.ts_ns - news.ts_ns;
            if age_ns < 0 || age_ns > max_age_ns {
                return SignalState { entry: false, exit: false };
            }
        }
        SignalState { entry: news.score >= self.min_score, exit: false }
    }
}
```

- [ ] **Step 14: Run — verify it passes**

Run: `cargo test -p spec-engine news_sentiment_`
Expected: PASS (`3 passed`)

### FundingRateExtreme

- [ ] **Step 15: Write the failing test**

```rust
    #[test]
    fn funding_rate_extreme_no_data_means_no_entry() {
        let mut signal = FundingRateExtreme::new(Decimal::from(15), FundingDirection::ShortCrowded);
        let no_positions: Vec<crate::Position> = Vec::new();
        assert_eq!(
            signal.update(&bar(100), &ctx(&no_positions)),
            SignalState { entry: false, exit: false }
        );
    }

    #[test]
    fn funding_rate_extreme_short_crowded_direction() {
        let mut signal = FundingRateExtreme::new(Decimal::from(15), FundingDirection::ShortCrowded);
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.funding = Some(crate::FundingInput { rate_bps: Decimal::from(-20) });
        assert_eq!(signal.update(&bar(100), &c), SignalState { entry: true, exit: false });

        c.funding = Some(crate::FundingInput { rate_bps: Decimal::from(-10) });
        assert_eq!(signal.update(&bar(100), &c), SignalState { entry: false, exit: false });
    }

    #[test]
    fn funding_rate_extreme_long_crowded_direction() {
        let mut signal = FundingRateExtreme::new(Decimal::from(15), FundingDirection::LongCrowded);
        let no_positions: Vec<crate::Position> = Vec::new();
        let mut c = ctx(&no_positions);
        c.funding = Some(crate::FundingInput { rate_bps: Decimal::from(20) });
        assert_eq!(signal.update(&bar(100), &c), SignalState { entry: true, exit: false });
    }
```

- [ ] **Step 16: Run — verify it fails**

Run: `cargo test -p spec-engine funding_rate_extreme_`
Expected: FAIL — `cannot find type FundingRateExtreme in this scope`.

- [ ] **Step 17: Implement `FundingRateExtreme`**

```rust
/// Entry when funding is beyond `threshold_bps` in the configured
/// direction. No `exit` condition defined — always `false`. No data
/// (`ctx.funding == None`) means no entry.
pub struct FundingRateExtreme {
    threshold_bps: Decimal,
    direction: FundingDirection,
}

impl FundingRateExtreme {
    fn new(threshold_bps: Decimal, direction: FundingDirection) -> Self {
        Self { threshold_bps, direction }
    }
}

impl Signal for FundingRateExtreme {
    fn update(&mut self, _bar: &Bar, ctx: &EvalCtx) -> SignalState {
        let Some(funding) = ctx.funding else {
            return SignalState { entry: false, exit: false };
        };
        let entry = match self.direction {
            FundingDirection::LongCrowded => funding.rate_bps >= self.threshold_bps,
            FundingDirection::ShortCrowded => funding.rate_bps <= -self.threshold_bps,
        };
        SignalState { entry, exit: false }
    }
}
```

- [ ] **Step 18: Run — verify it passes**

Run: `cargo test -p spec-engine funding_rate_extreme_`
Expected: PASS (`3 passed`)

### SignalConfig + combine()

- [ ] **Step 19: Write the failing test**

```rust
    #[test]
    fn signal_config_from_spec_rejects_fast_greater_or_equal_slow() {
        let bad = SpecSignal::SmaCross { id: "x".into(), fast: 10, slow: 10 };
        assert!(SignalConfig::from_spec(&bad).is_err());
    }

    #[test]
    fn signal_config_from_spec_rejects_zero_period() {
        let bad = SpecSignal::SmaCross { id: "x".into(), fast: 0, slow: 5 };
        assert!(SignalConfig::from_spec(&bad).is_err());
    }

    #[test]
    fn signal_config_builds_a_working_sma_cross() {
        let ok = SpecSignal::SmaCross { id: "x".into(), fast: 1, slow: 2 };
        let config = SignalConfig::from_spec(&ok).unwrap();
        let mut signal = config.build();
        let no_positions: Vec<crate::Position> = Vec::new();
        signal.update(&bar(10), &ctx(&no_positions));
        let state = signal.update(&bar(10), &ctx(&no_positions));
        assert_eq!(state, SignalState { entry: false, exit: false });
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
```

- [ ] **Step 20: Run — verify it fails**

Run: `cargo test -p spec-engine signal_config_ combine_`
Expected: FAIL — `cannot find type SignalConfig in this scope` / `cannot find function combine`.

- [ ] **Step 21: Implement `SignalConfig` and `combine`**

```rust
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
                    return Err(EngineError::InvalidSpec("sma_cross: fast must be > 0".into()));
                }
                if fast >= slow {
                    return Err(EngineError::InvalidSpec(format!(
                        "sma_cross: fast ({fast}) must be < slow ({slow})"
                    )));
                }
                Ok(Self::SmaCross { fast: *fast, slow: *slow })
            }
            SpecSignal::RsiThreshold { period, enter_below, exit_above, .. } => {
                if *period == 0 {
                    return Err(EngineError::InvalidSpec("rsi_threshold: period must be > 0".into()));
                }
                let enter_below = f64_to_decimal("rsi_threshold.enter_below", *enter_below)?;
                let exit_above = exit_above
                    .map(|v| f64_to_decimal("rsi_threshold.exit_above", v))
                    .transpose()?;
                Ok(Self::RsiThreshold { period: *period, enter_below, exit_above })
            }
            SpecSignal::ZscoreReversion { lookback_bars, entry_z, exit_z, .. } => {
                if *lookback_bars == 0 {
                    return Err(EngineError::InvalidSpec(
                        "zscore_reversion: lookback_bars must be > 0".into(),
                    ));
                }
                let entry_z = f64_to_decimal("zscore_reversion.entry_z", *entry_z)?;
                let exit_z = exit_z
                    .map(|v| f64_to_decimal("zscore_reversion.exit_z", v))
                    .transpose()?;
                Ok(Self::ZscoreReversion { lookback_bars: *lookback_bars, entry_z, exit_z })
            }
            SpecSignal::NewsSentiment { min_score, lookback_hours, .. } => {
                let min_score = f64_to_decimal("news_sentiment.min_score", *min_score)?;
                Ok(Self::NewsSentiment { min_score, lookback_hours: *lookback_hours })
            }
            SpecSignal::FundingRateExtreme { threshold_bps, direction, .. } => {
                let threshold_bps =
                    f64_to_decimal("funding_rate_extreme.threshold_bps", *threshold_bps)?;
                Ok(Self::FundingRateExtreme { threshold_bps, direction: *direction })
            }
        }
    }

    pub fn build(&self) -> Box<dyn Signal> {
        match self {
            Self::SmaCross { fast, slow } => Box::new(SmaCross::new(*fast, *slow)),
            Self::RsiThreshold { period, enter_below, exit_above } => {
                Box::new(RsiThreshold::new(*period, *enter_below, *exit_above))
            }
            Self::ZscoreReversion { lookback_bars, entry_z, exit_z } => {
                Box::new(ZscoreReversion::new(*lookback_bars, *entry_z, *exit_z))
            }
            Self::NewsSentiment { min_score, lookback_hours } => {
                Box::new(NewsSentiment::new(*min_score, *lookback_hours))
            }
            Self::FundingRateExtreme { threshold_bps, direction } => {
                Box::new(FundingRateExtreme::new(*threshold_bps, *direction))
            }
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
```

- [ ] **Step 22: Run — verify it passes**

Run: `cargo test -p spec-engine signal_config_ combine_`
Expected: PASS (`4 passed`)

- [ ] **Step 23: Wire the module into `lib.rs`**

Add `mod signals;` next to `mod indicators;` in `crates/spec-engine/src/lib.rs`.

- [ ] **Step 24: Run the whole crate's tests**

Run: `cargo test -p spec-engine`
Expected: all green (13 + 17 new = 30 passed).

- [ ] **Step 25: Lint**

Run: `cargo fmt --all --check && cargo clippy -p spec-engine --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 26: Commit**

```bash
git add crates/spec-engine/src/signals.rs crates/spec-engine/src/lib.rs
git commit -m "feat(spec-engine): the 5 signals, SignalConfig validation, entry-rule combine()"
```

---

## Task 4: `sizing.rs` — SizingParams + target_fraction()

**Files:**
- Create: `crates/spec-engine/src/sizing.rs`
- Modify: `crates/spec-engine/src/lib.rs` (add `mod sizing;`)

**Interfaces:**
- Consumes: `EngineError`, `f64_to_decimal` (Task 1, `crate::`); `contracts::spec::Sizing`.
- Produces (used by Task 7's interpreter): `pub enum SizingParams { .. }` with
  `SizingParams::from_spec(sizing: &contracts::spec::Sizing) -> Result<Self, EngineError>`;
  `pub fn target_fraction(params: &SizingParams, realized_vol_pct: Option<Decimal>) ->
  Option<Decimal>`.

Deliberately decoupled from `indicators::RealizedVol` — this module only ever sees an
already-computed `Option<Decimal>` vol reading, so it has no dependency on Task 2 beyond the type.

- [ ] **Step 1: Write the failing test**

Create `crates/spec-engine/src/sizing.rs`:

```rust
//! `target_fraction`: the fraction of equity (0..=1) a fresh entry should
//! be sized at, per the spec's `Sizing` method. `SizingParams::from_spec`
//! is the `f64`→`Decimal` conversion boundary — `target_fraction` never
//! touches `f64`.

use contracts::spec::Sizing;
use rust_decimal::Decimal;

use crate::{f64_to_decimal, EngineError};

/// Validated, `Decimal`-converted sizing config, built once by
/// `Interpreter::new()`.
#[derive(Debug, Clone, Copy)]
pub enum SizingParams {
    FixedFraction {
        position_pct: Decimal,
    },
    VolTarget {
        annual_vol_target_pct: Decimal,
        max_position_pct: Decimal,
    },
}

impl SizingParams {
    pub fn from_spec(sizing: &Sizing) -> Result<Self, EngineError> {
        match sizing {
            Sizing::FixedFraction { position_pct } => Ok(Self::FixedFraction {
                position_pct: f64_to_decimal("sizing.position_pct", *position_pct)?,
            }),
            Sizing::VolTarget { annual_vol_target_pct, max_position_pct } => Ok(Self::VolTarget {
                annual_vol_target_pct: f64_to_decimal(
                    "sizing.annual_vol_target_pct",
                    *annual_vol_target_pct,
                )?,
                max_position_pct: f64_to_decimal("sizing.max_position_pct", *max_position_pct)?,
            }),
        }
    }
}

/// `FixedFraction`: `position_pct / 100`, always available.
/// `VolTarget`: `min(annual_vol_target_pct / realized_vol, max_position_pct)
/// / 100` (the design's formula, implemented verbatim — see the plan's
/// assumption #3). `None` while `realized_vol_pct` is `None` (warmup) or
/// non-positive, and on arithmetic overflow.
pub fn target_fraction(params: &SizingParams, realized_vol_pct: Option<Decimal>) -> Option<Decimal> {
    let hundred = Decimal::from(100);
    match params {
        SizingParams::FixedFraction { position_pct } => position_pct.checked_div(hundred),
        SizingParams::VolTarget { annual_vol_target_pct, max_position_pct } => {
            let vol = realized_vol_pct?;
            if vol <= Decimal::ZERO {
                return None;
            }
            let raw = annual_vol_target_pct.checked_div(vol)?;
            let capped = raw.min(*max_position_pct);
            capped.checked_div(hundred)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_fraction_divides_by_100() {
        let params = SizingParams::FixedFraction { position_pct: Decimal::from(25) };
        assert_eq!(target_fraction(&params, None), Some(Decimal::new(25, 2)));
    }
}
```

- [ ] **Step 2: Run — verify it passes** (implementation-first for the same reason as Task 3's
  SmaCross — the fixture is trivial to hand-verify; the remaining VolTarget cases below are real
  red→green cycles)

Run: `cargo test -p spec-engine fixed_fraction_divides_by_100`
Expected: PASS

- [ ] **Step 3: Write the failing tests for VolTarget**

```rust
    #[test]
    fn vol_target_is_none_during_warmup() {
        let params = SizingParams::VolTarget {
            annual_vol_target_pct: Decimal::from(20),
            max_position_pct: Decimal::from(50),
        };
        assert_eq!(target_fraction(&params, None), None);
    }

    #[test]
    fn vol_target_is_none_when_vol_is_non_positive() {
        let params = SizingParams::VolTarget {
            annual_vol_target_pct: Decimal::from(20),
            max_position_pct: Decimal::from(50),
        };
        assert_eq!(target_fraction(&params, Some(Decimal::ZERO)), None);
        assert_eq!(target_fraction(&params, Some(Decimal::from(-5))), None);
    }

    #[test]
    fn vol_target_caps_at_max_position_pct() {
        // annual_vol_target_pct=20, max_position_pct=1, vol=5 -> raw=4,
        // capped=min(4,1)=1 -> /100 = 0.01
        let params = SizingParams::VolTarget {
            annual_vol_target_pct: Decimal::from(20),
            max_position_pct: Decimal::ONE,
        };
        assert_eq!(
            target_fraction(&params, Some(Decimal::from(5))),
            Some(Decimal::new(1, 2))
        );
    }

    #[test]
    fn vol_target_below_cap_uses_the_raw_ratio() {
        // raw=20/40=0.5, capped=min(0.5,1)=0.5 -> /100 = 0.005
        let params = SizingParams::VolTarget {
            annual_vol_target_pct: Decimal::from(20),
            max_position_pct: Decimal::ONE,
        };
        assert_eq!(
            target_fraction(&params, Some(Decimal::from(40))),
            Some(Decimal::new(5, 3))
        );
    }
```

- [ ] **Step 4: Run — verify these three fail-first is moot** (the impl above already handles
  `VolTarget`; run them to confirm they're already green given the implementation written in Step 1 —
  this task's TDD cycle front-loaded the implementation because `SizingParams`/`target_fraction`'s
  shape is fixed by the design doc's formula and splitting it further would just be busywork)

Run: `cargo test -p spec-engine vol_target_`
Expected: PASS (`4 passed`)

- [ ] **Step 5: Wire the module into `lib.rs`**

Add `mod sizing;` next to the other `mod` declarations.

- [ ] **Step 6: Run the whole crate's tests**

Run: `cargo test -p spec-engine`
Expected: all green (30 + 5 new = 35 passed).

- [ ] **Step 7: Lint**

Run: `cargo fmt --all --check && cargo clippy -p spec-engine --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 8: Commit**

```bash
git add crates/spec-engine/src/sizing.rs crates/spec-engine/src/lib.rs
git commit -m "feat(spec-engine): sizing — target_fraction for FixedFraction and VolTarget"
```

---

## Task 5: `exit.rs` — PositionTrack, ExitParams, evaluate_exit()

**Files:**
- Create: `crates/spec-engine/src/exit.rs`
- Modify: `crates/spec-engine/src/lib.rs` (add `mod exit;`)

**Interfaces:**
- Consumes: `Bar`, `ExitReason`, `checked_pct_level` (Task 1, `crate::`).
- Produces (used by Task 7's interpreter): `pub struct PositionTrack { pub entry_price: Decimal, pub
  bars_held: u32, pub trailing_high: Decimal }`; `pub struct ExitParams { pub stop_loss_pct: Decimal,
  pub take_profit_pct: Option<Decimal>, pub trailing_stop_pct: Option<Decimal>, pub time_stop_bars:
  Option<u32> }`; `pub fn evaluate_exit(params: &ExitParams, track: &PositionTrack, bar: &Bar,
  exit_signal: bool) -> Option<ExitReason>`.

Priority order (first match wins), per the design doc: stop_loss > trailing_stop > take_profit >
time_stop > exit-signal. `checked_pct_level` failing (overflow) for a given threshold means that
check is skipped for this bar — never a panic, never blocking a lower-priority check. The caller
(Task 7) increments `bars_held` and updates `trailing_high = max(trailing_high, bar.close)` *before*
calling `evaluate_exit` (see Task 1's assumption #8), so `evaluate_exit` itself is a pure function of
its already-current-bar-relative inputs.

- [ ] **Step 1: Write the failing test**

Create `crates/spec-engine/src/exit.rs`:

```rust
//! Exit-priority evaluation: first match wins, in the order stop_loss >
//! trailing_stop > take_profit > time_stop > exit-signal (design doc §
//! Interpretation logic / Exit).

use rust_decimal::Decimal;

use crate::{checked_pct_level, Bar, ExitReason};

/// Per-position state the interpreter tracks, reconciled against
/// `ctx.positions` every bar (a position that disappears from `ctx` resets
/// this).
#[derive(Debug, Clone, Copy)]
pub struct PositionTrack {
    pub entry_price: Decimal,
    pub bars_held: u32,
    pub trailing_high: Decimal,
}

/// Validated, `Decimal`-converted exit config, built once by
/// `Interpreter::new()`.
#[derive(Debug, Clone, Copy)]
pub struct ExitParams {
    pub stop_loss_pct: Decimal,
    pub take_profit_pct: Option<Decimal>,
    pub trailing_stop_pct: Option<Decimal>,
    pub time_stop_bars: Option<u32>,
}

/// First-match-wins exit priority. `exit_signal` is the bar's combined
/// exit-signal bool (per the entry rule's dual), computed by the caller.
pub fn evaluate_exit(
    params: &ExitParams,
    track: &PositionTrack,
    bar: &Bar,
    exit_signal: bool,
) -> Option<ExitReason> {
    if let Some(stop_level) = checked_pct_level(track.entry_price, params.stop_loss_pct, false) {
        if bar.close <= stop_level {
            return Some(ExitReason::StopLoss);
        }
    }

    if let Some(trailing_pct) = params.trailing_stop_pct {
        if let Some(trailing_level) = checked_pct_level(track.trailing_high, trailing_pct, false) {
            if bar.close <= trailing_level {
                return Some(ExitReason::TrailingStop);
            }
        }
    }

    if let Some(take_profit_pct) = params.take_profit_pct {
        if let Some(take_profit_level) = checked_pct_level(track.entry_price, take_profit_pct, true) {
            if bar.close >= take_profit_level {
                return Some(ExitReason::TakeProfit);
            }
        }
    }

    if let Some(time_stop_bars) = params.time_stop_bars {
        if track.bars_held >= time_stop_bars {
            return Some(ExitReason::TimeStop);
        }
    }

    if exit_signal {
        return Some(ExitReason::Signal);
    }

    None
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
            volume: Decimal::ZERO,
            ts_ns: 0,
        }
    }

    fn track() -> PositionTrack {
        PositionTrack {
            entry_price: Decimal::from(100),
            bars_held: 0,
            trailing_high: Decimal::from(100),
        }
    }

    fn no_thresholds() -> ExitParams {
        ExitParams {
            stop_loss_pct: Decimal::from(90), // level=10, effectively unreachable in these tests
            take_profit_pct: None,
            trailing_stop_pct: None,
            time_stop_bars: None,
        }
    }

    #[test]
    fn stop_loss_triggers_at_the_exact_boundary() {
        let params = ExitParams { stop_loss_pct: Decimal::from(5), ..no_thresholds() };
        // level = 100 * 0.95 = 95
        assert_eq!(evaluate_exit(&params, &track(), &bar(95), false), Some(ExitReason::StopLoss));
        assert_eq!(evaluate_exit(&params, &track(), &bar(96), false), None);
    }
}
```

- [ ] **Step 2: Run — verify it passes** (boundary case is trivial to verify by inspection; the
  remaining priority-ordering cases below are the real red→green work)

Run: `cargo test -p spec-engine stop_loss_triggers_at_the_exact_boundary`
Expected: PASS

- [ ] **Step 3: Write the priority-order tests**

```rust
    #[test]
    fn trailing_stop_triggers_before_take_profit_and_after_stop_loss() {
        let mut params = no_thresholds();
        params.trailing_stop_pct = Some(Decimal::from(10));
        params.take_profit_pct = Some(Decimal::from(20));
        // stop_loss level=10 (unreachable); trailing_high=110 -> trailing
        // level = 110*0.9 = 99; take_profit level = 100*1.2 = 120.
        let mut t = track();
        t.trailing_high = Decimal::from(110);
        assert_eq!(evaluate_exit(&params, &t, &bar(99), false), Some(ExitReason::TrailingStop));
    }

    #[test]
    fn take_profit_triggers_when_stop_and_trailing_dont() {
        let mut params = no_thresholds();
        params.take_profit_pct = Some(Decimal::from(20));
        // take_profit level = 100 * 1.2 = 120
        assert_eq!(evaluate_exit(&params, &track(), &bar(120), false), Some(ExitReason::TakeProfit));
        assert_eq!(evaluate_exit(&params, &track(), &bar(119), false), None);
    }

    #[test]
    fn time_stop_triggers_once_bars_held_reaches_the_limit() {
        let mut params = no_thresholds();
        params.time_stop_bars = Some(5);
        let mut t = track();
        t.bars_held = 5;
        assert_eq!(evaluate_exit(&params, &t, &bar(100), false), Some(ExitReason::TimeStop));
        t.bars_held = 4;
        assert_eq!(evaluate_exit(&params, &t, &bar(100), false), None);
    }

    #[test]
    fn exit_signal_is_the_last_priority() {
        let params = no_thresholds();
        assert_eq!(evaluate_exit(&params, &track(), &bar(100), true), Some(ExitReason::Signal));
        assert_eq!(evaluate_exit(&params, &track(), &bar(100), false), None);
    }

    #[test]
    fn stop_loss_wins_over_a_simultaneous_exit_signal() {
        let params = ExitParams { stop_loss_pct: Decimal::from(5), ..no_thresholds() };
        // level = 95; exit_signal is also true this bar, but stop wins.
        assert_eq!(evaluate_exit(&params, &track(), &bar(95), true), Some(ExitReason::StopLoss));
    }
```

- [ ] **Step 4: Run — verify they pass** (the Step 1 implementation already covers the full priority
  chain — these confirm each rung independently and the priority ordering explicitly)

Run: `cargo test -p spec-engine trailing_stop_ take_profit_ time_stop_ exit_signal_ stop_loss_wins_`
Expected: PASS (`5 passed`)

- [ ] **Step 5: Wire the module into `lib.rs`**

Add `mod exit;` next to the other `mod` declarations.

- [ ] **Step 6: Run the whole crate's tests**

Run: `cargo test -p spec-engine`
Expected: all green (35 + 6 new = 41 passed).

- [ ] **Step 7: Lint**

Run: `cargo fmt --all --check && cargo clippy -p spec-engine --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 8: Commit**

```bash
git add crates/spec-engine/src/exit.rs crates/spec-engine/src/lib.rs
git commit -m "feat(spec-engine): exit-priority evaluation — stop > trailing > take_profit > time > signal"
```

---

## Task 6: `risk.rs` — RiskParams, kill switches, entry gate

**Files:**
- Create: `crates/spec-engine/src/risk.rs`
- Modify: `crates/spec-engine/src/lib.rs` (add `mod risk;`)

**Interfaces:**
- Consumes: `HaltReason`, `Position`, `checked_pct_level` (Task 1, `crate::`).
- Produces (used by Task 7's interpreter): `pub struct RiskParams { pub max_positions: u32, pub
  max_gross_exposure: Decimal, pub daily_loss_kill_pct: Decimal, pub max_drawdown_kill_pct: Decimal
  }`; `pub fn check_kill_switches(params: &RiskParams, equity: Decimal, day_start_equity: Decimal,
  peak_equity: Decimal) -> Option<HaltReason>`; `pub fn existing_gross_exposure(positions:
  &[Position], equity: Decimal) -> Decimal`; `pub fn can_open_position(params: &RiskParams,
  open_position_count: u32, existing_gross_exposure: Decimal, new_target_fraction: Decimal) -> bool`.

`max_gross_exposure` is used as a fraction directly (assumption #4 above) — no `/100`. Daily-loss and
drawdown floors DO go through `checked_pct_level`'s `/100` treatment, matching `daily_loss_kill_pct`/
`max_drawdown_kill_pct` being plain percentage numbers in the example fixture.

- [ ] **Step 1: Write the failing test**

Create `crates/spec-engine/src/risk.rs`:

```rust
//! Portfolio-level kill switches (checked every bar, regardless of
//! position) and the entry gate (`max_positions` / `max_gross_exposure`).

use rust_decimal::Decimal;

use crate::{checked_pct_level, HaltReason, Position};

/// Validated, `Decimal`-converted risk config, built once by
/// `Interpreter::new()`.
#[derive(Debug, Clone, Copy)]
pub struct RiskParams {
    pub max_positions: u32,
    pub max_gross_exposure: Decimal,
    pub daily_loss_kill_pct: Decimal,
    pub max_drawdown_kill_pct: Decimal,
}

/// Daily-loss kill checked before drawdown kill (arbitrary but fixed
/// order — a bar that trips both reports the daily-loss reason).
pub fn check_kill_switches(
    params: &RiskParams,
    equity: Decimal,
    day_start_equity: Decimal,
    peak_equity: Decimal,
) -> Option<HaltReason> {
    if let Some(floor) = checked_pct_level(day_start_equity, params.daily_loss_kill_pct, false) {
        if equity <= floor {
            return Some(HaltReason::DailyLossKill);
        }
    }
    if let Some(floor) = checked_pct_level(peak_equity, params.max_drawdown_kill_pct, false) {
        if equity <= floor {
            return Some(HaltReason::MaxDrawdownKill);
        }
    }
    None
}

/// Sum of each open position's current value as a fraction of equity
/// (`qty * avg_price / equity`). `equity <= 0` (can't express a fraction of
/// nothing/negative equity) or any overflow fails closed to `Decimal::MAX`
/// — "exposure is unknowable, treat it as maxed out" — never a panic.
pub fn existing_gross_exposure(positions: &[Position], equity: Decimal) -> Decimal {
    if equity <= Decimal::ZERO {
        return Decimal::MAX;
    }
    let mut total = Decimal::ZERO;
    for p in positions {
        let Some(value) = p.qty.checked_mul(p.avg_price) else {
            return Decimal::MAX;
        };
        let Some(fraction) = value.checked_div(equity) else {
            return Decimal::MAX;
        };
        total = match total.checked_add(fraction) {
            Some(t) => t,
            None => return Decimal::MAX,
        };
    }
    total
}

/// Entry gate: another position may open only if under `max_positions` AND
/// `existing_gross_exposure + new_target_fraction <= max_gross_exposure`.
/// Overflow on the addition fails closed (`false`), never panics.
pub fn can_open_position(
    params: &RiskParams,
    open_position_count: u32,
    existing_gross_exposure: Decimal,
    new_target_fraction: Decimal,
) -> bool {
    if open_position_count >= params.max_positions {
        return false;
    }
    match existing_gross_exposure.checked_add(new_target_fraction) {
        Some(total) => total <= params.max_gross_exposure,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> RiskParams {
        RiskParams {
            max_positions: 5,
            max_gross_exposure: Decimal::new(5, 1), // 0.5
            daily_loss_kill_pct: Decimal::from(2),
            max_drawdown_kill_pct: Decimal::from(8),
        }
    }

    #[test]
    fn daily_loss_kill_triggers_at_the_exact_boundary() {
        // floor = 100_000 * 0.98 = 98_000
        let halt = check_kill_switches(
            &params(),
            Decimal::from(98_000),
            Decimal::from(100_000),
            Decimal::from(100_000),
        );
        assert_eq!(halt, Some(HaltReason::DailyLossKill));
    }
}
```

- [ ] **Step 2: Run — verify it passes** (this single boundary case is trivial to hand-verify against
  the implementation already written; the remaining cases below cycle red→green for the drawdown
  branch and the entry gate)

Run: `cargo test -p spec-engine daily_loss_kill_triggers_at_the_exact_boundary`
Expected: PASS

- [ ] **Step 3: Write the drawdown-kill and no-kill tests**

```rust
    #[test]
    fn drawdown_kill_triggers_independently_of_daily_loss() {
        // day_start=90_000 (no daily-loss trigger: floor=88_200, equity=92_000
        // is above it). peak=100_000, floor=92_000, equity=92_000 -> triggers.
        let halt = check_kill_switches(
            &params(),
            Decimal::from(92_000),
            Decimal::from(90_000),
            Decimal::from(100_000),
        );
        assert_eq!(halt, Some(HaltReason::MaxDrawdownKill));
    }

    #[test]
    fn no_kill_when_equity_is_healthy() {
        let halt = check_kill_switches(
            &params(),
            Decimal::from(100_000),
            Decimal::from(100_000),
            Decimal::from(100_000),
        );
        assert_eq!(halt, None);
    }
```

- [ ] **Step 4: Run — verify they pass**

Run: `cargo test -p spec-engine drawdown_kill_ no_kill_`
Expected: PASS (`2 passed`)

- [ ] **Step 5: Write the entry-gate tests**

```rust
    #[test]
    fn max_positions_blocks_regardless_of_exposure() {
        let mut p = params();
        p.max_positions = 2;
        assert!(!can_open_position(&p, 2, Decimal::ZERO, Decimal::new(1, 2)));
    }

    #[test]
    fn gross_exposure_gate_allows_under_the_cap_and_blocks_over_it() {
        let p = params(); // max_gross_exposure = 0.5
        assert!(can_open_position(&p, 0, Decimal::new(4, 1), Decimal::new(5, 2))); // 0.4+0.05<=0.5
        assert!(!can_open_position(&p, 0, Decimal::new(4, 1), Decimal::new(2, 1))); // 0.4+0.2>0.5
    }

    #[test]
    fn existing_gross_exposure_sums_position_value_over_equity() {
        let positions = vec![
            Position { symbol: "AAPL.US".into(), qty: Decimal::from(10), avg_price: Decimal::from(100) },
            Position { symbol: "MSFT.US".into(), qty: Decimal::from(5), avg_price: Decimal::from(200) },
        ];
        // (10*100 + 5*200) / 10_000 = 2_000 / 10_000 = 0.2
        assert_eq!(
            existing_gross_exposure(&positions, Decimal::from(10_000)),
            Decimal::new(2, 1)
        );
    }

    #[test]
    fn existing_gross_exposure_fails_closed_on_non_positive_equity() {
        let positions = vec![Position {
            symbol: "AAPL.US".into(),
            qty: Decimal::from(10),
            avg_price: Decimal::from(100),
        }];
        assert_eq!(existing_gross_exposure(&positions, Decimal::ZERO), Decimal::MAX);
        assert_eq!(existing_gross_exposure(&positions, Decimal::from(-1)), Decimal::MAX);
    }
```

- [ ] **Step 6: Run — verify they pass**

Run: `cargo test -p spec-engine max_positions_ gross_exposure_ existing_gross_exposure_`
Expected: PASS (`4 passed`)

- [ ] **Step 7: Wire the module into `lib.rs`**

Add `mod risk;` next to the other `mod` declarations.

- [ ] **Step 8: Run the whole crate's tests**

Run: `cargo test -p spec-engine`
Expected: all green (41 + 7 new = 48 passed).

- [ ] **Step 9: Lint**

Run: `cargo fmt --all --check && cargo clippy -p spec-engine --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 10: Commit**

```bash
git add crates/spec-engine/src/risk.rs crates/spec-engine/src/lib.rs
git commit -m "feat(spec-engine): risk — kill switches and max_positions/max_gross_exposure entry gate"
```

---

## Task 7: `interpreter.rs` — Interpreter::new() + on_bar() orchestration

**Files:**
- Create: `crates/spec-engine/src/interpreter.rs`
- Modify: `crates/spec-engine/src/lib.rs` (add `mod interpreter;` and `pub use
  interpreter::Interpreter;`)

**Interfaces:**
- Consumes: everything from Tasks 1–6 — `Bar`, `EvalCtx`, `Position`, `Intent`, `Side`, `EngineError`,
  `f64_to_decimal` (`crate::`); `RealizedVol` (`crate::indicators::`); `Signal`, `SignalConfig`,
  `combine` (`crate::signals::`); `SizingParams`, `target_fraction` (`crate::sizing::`);
  `PositionTrack`, `ExitParams`, `evaluate_exit` (`crate::exit::`); `RiskParams`,
  `check_kill_switches`, `existing_gross_exposure`, `can_open_position` (`crate::risk::`);
  `contracts::spec::StrategySpec`.
- Produces (the crate's public API, used by Task 8's tests and — outside this plan's scope — by
  `bot-runtime`/`backtester`): `pub struct Interpreter { .. }` with `Interpreter::new(spec:
  &StrategySpec) -> Result<Self, EngineError>` and `Interpreter::on_bar(&mut self, symbol: &str, bar:
  &Bar, ctx: &EvalCtx) -> Vec<Intent>`.

Per-bar flow: kill switches first (portfolio-level, independent of position, short-circuits the rest
of the bar on halt) → lazily-initialized per-symbol state → reconcile position existence against
`ctx.positions` (authoritative) → feed `RealizedVol` (if `VolTarget` sizing) and every signal → flat:
evaluate combined entry, size it, gate it, emit `Enter`; in-position: bump `bars_held`/`trailing_high`,
evaluate exit priority, emit `Exit`. `symbols: HashMap<String, SymbolState>` does not violate the
design's "stable iteration order" determinism requirement — `on_bar` is called once per explicit
`symbol` argument by the caller, so the interpreter never iterates the map; only the *signals* list
(a `Vec`, evaluated in spec order every bar) needs — and has — stable iteration order.

- [ ] **Step 1: Write the failing test**

Create `crates/spec-engine/src/interpreter.rs`:

```rust
//! `Interpreter::new()` is the cross-field validation gate; `on_bar()` is
//! the per-symbol, per-bar orchestration of indicators -> signals -> entry/
//! exit/risk -> `Intent`s. See the design doc's "Interpretation logic"
//! section for the exact per-bar flow this implements.

use std::collections::HashMap;

use contracts::spec::StrategySpec;
use rust_decimal::Decimal;

use crate::exit::{evaluate_exit, ExitParams, PositionTrack};
use crate::indicators::RealizedVol;
use crate::risk::{can_open_position, check_kill_switches, existing_gross_exposure, RiskParams};
use crate::signals::{combine, Signal, SignalConfig};
use crate::sizing::{target_fraction, SizingParams};
use crate::{Bar, EngineError, EvalCtx, Intent, Side};

/// `Sizing::VolTarget` in `contracts::spec` carries no lookback field (plan
/// assumption #2) — this is spec-engine's own fixed choice for
/// `RealizedVol`'s window.
const REALIZED_VOL_LOOKBACK_BARS: usize = 20;

struct SymbolState {
    signals: Vec<Box<dyn Signal>>,
    realized_vol: Option<RealizedVol>,
    position_track: Option<PositionTrack>,
}

/// THE strategy-spec interpreter. See the crate's top-level docs.
pub struct Interpreter {
    signal_configs: Vec<SignalConfig>,
    entry_rule: contracts::spec::EntryRule,
    sizing: SizingParams,
    exit_params: ExitParams,
    risk_params: RiskParams,
    uses_vol_target: bool,
    symbols: HashMap<String, SymbolState>,
}

impl Interpreter {
    /// Cross-field validation happens here (sma fast < slow, exit-threshold
    /// consistency, at least one signal, `max_positions > 0`) — the
    /// semantics `contracts::spec` deliberately left out. `f64` spec params
    /// are converted to `Decimal` exactly once, here. Never panics.
    pub fn new(spec: &StrategySpec) -> Result<Self, EngineError> {
        if spec.signals.is_empty() {
            return Err(EngineError::InvalidSpec("spec must declare at least one signal".into()));
        }
        let signal_configs: Vec<SignalConfig> =
            spec.signals.iter().map(SignalConfig::from_spec).collect::<Result<_, _>>()?;

        let exit_params = ExitParams {
            stop_loss_pct: crate::f64_to_decimal("exit.stop_loss_pct", spec.exit.stop_loss_pct)?,
            take_profit_pct: spec
                .exit
                .take_profit_pct
                .map(|v| crate::f64_to_decimal("exit.take_profit_pct", v))
                .transpose()?,
            trailing_stop_pct: spec
                .exit
                .trailing_stop_pct
                .map(|v| crate::f64_to_decimal("exit.trailing_stop_pct", v))
                .transpose()?,
            time_stop_bars: spec.exit.time_stop_bars,
        };
        let hundred = Decimal::from(100);
        if exit_params.stop_loss_pct <= Decimal::ZERO || exit_params.stop_loss_pct >= hundred {
            return Err(EngineError::InvalidSpec(format!(
                "exit.stop_loss_pct must be in (0, 100), got {}",
                spec.exit.stop_loss_pct
            )));
        }
        if let Some(tp) = exit_params.take_profit_pct {
            if tp <= Decimal::ZERO {
                return Err(EngineError::InvalidSpec("exit.take_profit_pct must be positive".into()));
            }
        }
        if let Some(tr) = exit_params.trailing_stop_pct {
            if tr <= Decimal::ZERO || tr >= hundred {
                return Err(EngineError::InvalidSpec(
                    "exit.trailing_stop_pct must be in (0, 100)".into(),
                ));
            }
        }

        let sizing = SizingParams::from_spec(&spec.sizing)?;

        if spec.risk.max_positions == 0 {
            return Err(EngineError::InvalidSpec("risk.max_positions must be > 0".into()));
        }
        let risk_params = RiskParams {
            max_positions: spec.risk.max_positions,
            max_gross_exposure: crate::f64_to_decimal(
                "risk.max_gross_exposure",
                spec.risk.max_gross_exposure,
            )?,
            daily_loss_kill_pct: crate::f64_to_decimal(
                "risk.daily_loss_kill_pct",
                spec.risk.daily_loss_kill_pct,
            )?,
            max_drawdown_kill_pct: crate::f64_to_decimal(
                "risk.max_drawdown_kill_pct",
                spec.risk.max_drawdown_kill_pct,
            )?,
        };

        let uses_vol_target = matches!(sizing, SizingParams::VolTarget { .. });

        Ok(Self {
            signal_configs,
            entry_rule: spec.entry.rule,
            sizing,
            exit_params,
            risk_params,
            uses_vol_target,
            symbols: HashMap::new(),
        })
    }

    /// Feed one symbol's closed timeframe-bar. Returns the intents this
    /// close produces (possibly empty). Pure w.r.t. inputs; deterministic.
    pub fn on_bar(&mut self, symbol: &str, bar: &Bar, ctx: &EvalCtx) -> Vec<Intent> {
        let mut intents = Vec::new();

        if let Some(reason) =
            check_kill_switches(&self.risk_params, ctx.equity, ctx.day_start_equity, ctx.peak_equity)
        {
            intents.push(Intent::Halt { reason });
            return intents;
        }

        let uses_vol_target = self.uses_vol_target;
        let signal_configs = &self.signal_configs;
        let state = self.symbols.entry(symbol.to_string()).or_insert_with(|| SymbolState {
            signals: signal_configs.iter().map(SignalConfig::build).collect(),
            realized_vol: if uses_vol_target {
                Some(RealizedVol::new(REALIZED_VOL_LOOKBACK_BARS))
            } else {
                None
            },
            position_track: None,
        });

        let ctx_has_position = ctx.positions.iter().any(|p| p.symbol == symbol);
        if !ctx_has_position && state.position_track.is_some() {
            state.position_track = None;
        }

        let realized_vol_pct = match state.realized_vol.as_mut() {
            Some(rv) => rv.update(bar.close, bar.ts_ns),
            None => None,
        };

        let mut entry_flags = Vec::with_capacity(state.signals.len());
        let mut exit_flags = Vec::with_capacity(state.signals.len());
        for signal in state.signals.iter_mut() {
            let s = signal.update(bar, ctx);
            entry_flags.push(s.entry);
            exit_flags.push(s.exit);
        }
        let combined_entry = combine(self.entry_rule, &entry_flags);
        let combined_exit = combine(self.entry_rule, &exit_flags);

        match state.position_track.as_mut() {
            Some(track) => {
                track.bars_held += 1;
                track.trailing_high = track.trailing_high.max(bar.close);
                if let Some(reason) = evaluate_exit(&self.exit_params, track, bar, combined_exit) {
                    intents.push(Intent::Exit { symbol: symbol.to_string(), reason });
                    state.position_track = None;
                }
            }
            None => {
                if combined_entry {
                    if let Some(fraction) = target_fraction(&self.sizing, realized_vol_pct) {
                        let exposure = existing_gross_exposure(ctx.positions, ctx.equity);
                        let open_count = ctx.positions.len() as u32;
                        if can_open_position(&self.risk_params, open_count, exposure, fraction) {
                            intents.push(Intent::Enter {
                                symbol: symbol.to_string(),
                                side: Side::Long,
                                target_fraction: fraction,
                            });
                            state.position_track = Some(PositionTrack {
                                entry_price: bar.close,
                                bars_held: 0,
                                trailing_high: bar.close,
                            });
                        }
                    }
                }
            }
        }

        intents
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExitReason, Position};
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal as SpecSignal,
        Sizing, SpecAssetClass, Timeframe, Universe, UniverseStatic,
    };

    /// Single SmaCross(1,2) signal, 5% stop, FixedFraction 25% sizing —
    /// deliberately minimal so hand-computed test sequences stay tractable.
    fn sample_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "test-sma-cross".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![SpecSignal::SmaCross { id: "fast_slow".to_string(), fast: 1, slow: 2 }],
            entry: Entry { rule: EntryRule::AllSignals, order_type: OrderType::Market, limit_offset_bps: None },
            exit: Exit { stop_loss_pct: 5.0, take_profit_pct: None, trailing_stop_pct: None, time_stop_bars: None },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.0,
                daily_loss_kill_pct: 50.0,
                max_drawdown_kill_pct: 50.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule { evaluate: Evaluate::OnBarClose, timeframe: Timeframe::D1 },
        }
    }

    fn bar(close: i64, ts_ns: i64) -> Bar {
        let d = Decimal::from(close);
        Bar { open: d, high: d, low: d, close: d, volume: Decimal::ZERO, ts_ns }
    }

    fn healthy_ctx(positions: &[Position]) -> EvalCtx<'_> {
        EvalCtx {
            positions,
            equity: Decimal::from(100_000),
            day_start_equity: Decimal::from(100_000),
            peak_equity: Decimal::from(100_000),
            news: None,
            funding: None,
        }
    }

    #[test]
    fn new_rejects_a_spec_with_no_signals() {
        let mut spec = sample_spec();
        spec.signals.clear();
        assert!(Interpreter::new(&spec).is_err());
    }

    #[test]
    fn new_rejects_an_out_of_range_stop_loss_pct() {
        let mut spec = sample_spec();
        spec.exit.stop_loss_pct = 150.0;
        assert!(Interpreter::new(&spec).is_err());
    }

    // Bars: 10,10,12,11.4 (day-spaced). fast=1/slow=2 SmaCross crosses above
    // at bar3 (Enter@12, 0.25 fraction) and bar4 hits both the 5% stop
    // (level=11.4) and a simultaneous signal-exit — stop wins (StopLoss).
    #[test]
    fn full_cycle_entry_then_stop_loss_exit_with_priority_over_a_signal_exit() {
        let spec = sample_spec();
        let mut interp = Interpreter::new(&spec).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let day_ns = 86_400_000_000_000i64;

        let i1 = interp.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&no_positions));
        assert_eq!(i1, vec![]);

        let i2 = interp.on_bar("AAPL.US", &bar(10, day_ns), &healthy_ctx(&no_positions));
        assert_eq!(i2, vec![]);

        let i3 = interp.on_bar("AAPL.US", &bar(12, day_ns * 2), &healthy_ctx(&no_positions));
        assert_eq!(
            i3,
            vec![Intent::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Long,
                target_fraction: Decimal::new(25, 2),
            }]
        );

        // Interpreter now believes it holds AAPL.US; feed a matching
        // ctx.positions so reconciliation doesn't reset tracking. Close is
        // exactly 11.4 (the 5% stop level off entry@12) via Decimal::new,
        // not the integer-close bar() helper.
        let held = vec![Position {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(1),
            avg_price: Decimal::from(12),
        }];
        let mut b4 = bar(0, day_ns * 3);
        b4.close = Decimal::new(114, 1);
        let i4 = interp.on_bar("AAPL.US", &b4, &healthy_ctx(&held));
        assert_eq!(i4, vec![Intent::Exit { symbol: "AAPL.US".to_string(), reason: ExitReason::StopLoss }]);
    }
}
```

- [ ] **Step 2: Run — verify it fails**

Run: `cargo test -p spec-engine full_cycle_entry_then_stop_loss_exit`
Expected: FAIL to compile initially only if a typo slipped in — but since the implementation above
IS the code under test (interpreter orchestration is exactly what's being designed, not something
sensible to stub first), treat this as the implementation step directly: run it and confirm it's
green. `bar(0, ts_ns)` is used for `b4` (rather than `bar(11, ts_ns)`) specifically to avoid
constructing an integer-valued `Decimal` first and then overwriting `close` — the `open`/`high`/`low`
fields being `0` for this one synthetic bar is harmless since nothing in `on_bar` reads them.

- [ ] **Step 3: Run — verify it passes**

Run: `cargo test -p spec-engine interpreter::tests`
Expected: PASS (`3 passed`)

- [ ] **Step 4: Wire the module into `lib.rs`**

In `crates/spec-engine/src/lib.rs`, add `mod interpreter;` next to the other `mod` declarations, and
add `pub use interpreter::Interpreter;` immediately after the `use` block (this is the crate's one
public re-export).

- [ ] **Step 5: Run the whole crate's tests**

Run: `cargo test -p spec-engine`
Expected: all green (48 + 3 new = 51 passed).

- [ ] **Step 6: Lint**

Run: `cargo fmt --all --check && cargo clippy -p spec-engine --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 7: Commit**

```bash
git add crates/spec-engine/src/interpreter.rs crates/spec-engine/src/lib.rs
git commit -m "feat(spec-engine): Interpreter::new()/on_bar() — full per-symbol orchestration"
```

---

## Task 8: Property tests (determinism, totality) + golden intent-sequence test

**Files:**
- Modify: `crates/spec-engine/src/interpreter.rs` (append to the existing `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `Interpreter`, `sample_spec()`, `bar()`, `healthy_ctx()` (all defined in Task 7's test
  module, in the same file). `rust_decimal::Decimal`'s `proptest` feature (enabled in Task 1's
  `[dev-dependencies]`) supplies `any::<Decimal>()` directly — arbitrary Decimal generation, including
  zero/negative/huge values via `Decimal::from_parts`, with no custom generator needed.
- Produces: no new public API — this task only adds tests.

- [ ] **Step 1: Write the golden intent-sequence test**

Append inside the existing `mod tests` block in `crates/spec-engine/src/interpreter.rs`:

```rust
    // 6-bar fixture over the same sample_spec() (SmaCross(1,2), 5% stop,
    // FixedFraction 25%), hand-computed bar by bar. Regression guard against
    // interpretation drift — any change to indicator math, exit priority,
    // or entry/exit sequencing should be visible as a diff here.
    //
    // b1=10: fast=10,slow=None -> [] (warmup)
    // b2=10: fast=10,slow=10, not above -> []
    // b3=12: fast=12,slow=11, cross above -> Enter@12 (0.25)
    // b4=11.4: stop level=12*0.95=11.4, close<=11.4 -> Exit(StopLoss)
    //          (a simultaneous signal-exit also fires this bar; stop wins)
    // b5=13: fast=13,slow=(11.4+13)/2=12.2, cross above again -> Enter@13 (0.25)
    // b6=20: stop level=13*0.95=12.35, close=20 well above -> still holding -> []
    #[test]
    fn golden_intent_sequence_over_a_fixed_bar_fixture() {
        let spec = sample_spec();
        let mut interp = Interpreter::new(&spec).unwrap();
        let day_ns = 86_400_000_000_000i64;
        let closes = [
            Decimal::from(10),
            Decimal::from(10),
            Decimal::from(12),
            Decimal::new(114, 1), // 11.4
            Decimal::from(13),
            Decimal::from(20),
        ];

        let mut positions: Vec<Position> = Vec::new();
        let mut actual: Vec<Vec<Intent>> = Vec::new();
        for (i, close) in closes.into_iter().enumerate() {
            let mut b = bar(0, day_ns * i as i64);
            b.close = close;
            let intents = interp.on_bar("AAPL.US", &b, &healthy_ctx(&positions));
            apply_intents(&mut positions, &intents, close);
            actual.push(intents);
        }

        assert_eq!(
            actual,
            vec![
                vec![],
                vec![],
                vec![Intent::Enter {
                    symbol: "AAPL.US".to_string(),
                    side: Side::Long,
                    target_fraction: Decimal::new(25, 2),
                }],
                vec![Intent::Exit { symbol: "AAPL.US".to_string(), reason: ExitReason::StopLoss }],
                vec![Intent::Enter {
                    symbol: "AAPL.US".to_string(),
                    side: Side::Long,
                    target_fraction: Decimal::new(25, 2),
                }],
                vec![],
            ]
        );
    }

    /// Shadow position book kept in sync with an interpreter's own emitted
    /// intents, so `ctx.positions` fed back into the next `on_bar` call
    /// never contradicts what the interpreter itself believes.
    fn apply_intents(positions: &mut Vec<Position>, intents: &[Intent], last_close: Decimal) {
        for intent in intents {
            match intent {
                Intent::Enter { symbol, .. } => {
                    positions.push(Position {
                        symbol: symbol.clone(),
                        qty: Decimal::ONE,
                        avg_price: last_close,
                    });
                }
                Intent::Exit { symbol, .. } => {
                    positions.retain(|p| &p.symbol != symbol);
                }
                Intent::Halt { .. } => {}
            }
        }
    }
```

- [ ] **Step 2: Run — verify it passes**

Run: `cargo test -p spec-engine golden_intent_sequence_over_a_fixed_bar_fixture`
Expected: PASS

- [ ] **Step 3: Write the determinism property test**

```rust
    proptest! {
        // Determinism: two fresh interpreters fed the identical bar+ctx
        // sequence emit identical intents at every step.
        #[test]
        fn on_bar_is_deterministic(closes in prop::collection::vec(1i64..=1000, 3..12)) {
            let spec = sample_spec();
            let mut interp_a = Interpreter::new(&spec).unwrap();
            let mut interp_b = Interpreter::new(&spec).unwrap();
            let day_ns = 86_400_000_000_000i64;

            let mut positions_a: Vec<Position> = Vec::new();
            let mut positions_b: Vec<Position> = Vec::new();

            for (i, close) in closes.into_iter().enumerate() {
                let close_dec = Decimal::from(close);
                let mut b = bar(0, day_ns * i as i64);
                b.close = close_dec;

                let intents_a = interp_a.on_bar("AAPL.US", &b, &healthy_ctx(&positions_a));
                let intents_b = interp_b.on_bar("AAPL.US", &b, &healthy_ctx(&positions_b));
                prop_assert_eq!(&intents_a, &intents_b);

                apply_intents(&mut positions_a, &intents_a, close_dec);
                apply_intents(&mut positions_b, &intents_b, close_dec);
            }
        }
    }
```

- [ ] **Step 4: Run — verify it passes**

Run: `cargo test -p spec-engine on_bar_is_deterministic`
Expected: PASS (proptest default 256 cases)

- [ ] **Step 5: Write the totality + position-invariant property test**

```rust
    proptest! {
        // Totality: on_bar never panics for any bar/ctx, including
        // zero/negative/huge Decimals (rust_decimal's `proptest` feature
        // generates arbitrary Decimal via Decimal::from_parts). Also
        // asserts the two structural invariants: never Enter while already
        // in position, never Exit while flat — tracked via a shadow book
        // kept consistent with what the interpreter itself emitted, so
        // ctx.positions never contradicts the interpreter's own state.
        #[test]
        fn on_bar_never_panics_and_respects_position_invariants(
            bars in prop::collection::vec((any::<Decimal>(), any::<i64>()), 1..20),
            equity in any::<Decimal>(),
            day_start_equity in any::<Decimal>(),
            peak_equity in any::<Decimal>(),
        ) {
            let spec = sample_spec();
            let mut interp = Interpreter::new(&spec).unwrap();
            let mut positions: Vec<Position> = Vec::new();
            let mut in_position = false;

            for (close, ts_ns) in bars {
                let mut b = bar(0, ts_ns);
                b.close = close;
                let ctx = EvalCtx {
                    positions: &positions,
                    equity,
                    day_start_equity,
                    peak_equity,
                    news: None,
                    funding: None,
                };

                let intents = interp.on_bar("AAPL.US", &b, &ctx); // must not panic

                for intent in &intents {
                    match intent {
                        Intent::Enter { .. } => {
                            prop_assert!(!in_position, "Enter emitted while already in position");
                            in_position = true;
                        }
                        Intent::Exit { .. } => {
                            prop_assert!(in_position, "Exit emitted while flat");
                            in_position = false;
                        }
                        Intent::Halt { .. } => {}
                    }
                }
                apply_intents(&mut positions, &intents, close);
            }
        }
    }
```

- [ ] **Step 6: Run — verify it passes**

Run: `cargo test -p spec-engine on_bar_never_panics_and_respects_position_invariants`
Expected: PASS (proptest default 256 cases, each up to 19 bars)

- [ ] **Step 7: Add the `proptest!` macro import**

At the top of the `mod tests` block (alongside the existing `use super::*;` etc.), add:

```rust
    use proptest::prelude::*;
```

- [ ] **Step 8: Run the whole crate's tests**

Run: `cargo test -p spec-engine`
Expected: all green (51 + 4 new = 55 passed; the two `proptest!` blocks each report as one test name
but run hundreds of cases internally).

- [ ] **Step 9: Lint**

Run: `cargo fmt --all --check && cargo clippy -p spec-engine --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 10: Commit**

```bash
git add crates/spec-engine/src/interpreter.rs
git commit -m "test(spec-engine): determinism + totality proptests, golden intent-sequence fixture"
```

---

## Self-Review

**Spec coverage** (design doc §Architecture, §Interpretation logic, §Determinism & purity, §Module
layout, §Testing, §Out of scope):

- `Interpreter::new()`/`on_bar()` signature: Task 7, matches the design doc's sketch exactly
  (`&StrategySpec` in, `Vec<Intent>` out per symbol per bar).
- `Bar`/`EvalCtx`/`Position`/`Intent`/`Side`/`ExitReason`/`HaltReason`: Task 1, field-for-field match.
- 4 indicators (Sma, Rsi, RollingStats, RealizedVol): Task 2, all incremental/decimal/known-value
  tested.
- 5 signals (SmaCross, RsiThreshold, ZscoreReversion, NewsSentiment, FundingRateExtreme) + `Signal`
  trait + `SignalState`: Task 3, including the two "no-data → no entry" cases the design doc calls out
  explicitly.
- Sizing (FixedFraction, VolTarget with warmup → `None`): Task 4.
- Exit priority (stop > trailing > take_profit > time > signal): Task 5, with an explicit
  priority-conflict test (`stop_loss_wins_over_a_simultaneous_exit_signal`).
- Risk kill switches (daily-loss, drawdown) + entry gate (`max_positions`, `max_gross_exposure`):
  Task 6.
- `new()` as the single validation gate (sma fast<slow, zero periods, exit-threshold ranges, empty
  signals, `max_positions=0`): spread across Tasks 3–7, all funneling into `Interpreter::new()`'s
  `Result<Self, EngineError>`.
- Determinism (no wall clock/RNG/IO, `Decimal` throughout, stable signal iteration order): enforced
  by construction in every task (no `SystemTime`/`rand`/file/network import anywhere in the plan) and
  directly asserted by Task 8's `on_bar_is_deterministic` proptest.
- Property tests mirroring `services/core-api/src/risk/validate.rs`'s rigor (`evaluate_never_panics`
  style totality, plus determinism): Task 8, using `rust_decimal`'s own `proptest` feature instead of
  a hand-rolled `Decimal` generator (an upgrade on `validate.rs`'s string-based approach, since it
  reaches zero/negative/huge magnitudes directly via `Decimal::from_parts`).
- Golden intent-sequence test over a small fixed bar fixture: Task 8.
- Out-of-scope items (universe screening, order translation, crash-resume, v0.2 kind discriminator,
  short side, live smoke test) are correctly absent from every task — nothing in this plan touches
  `Universe::Screen`, builds a broker order, serializes engine state, or emits `Side::Short`.

**Placeholder scan:** every code block in every task is complete, runnable Rust — no `TODO`, no
"handle edge cases", no "similar to Task N" elisions. The one place that reads like an elision (Task
7 Step 2's note about the double `on_bar` call in the full-cycle test) is explaining an intentional
two-call test-fixture quirk, not deferring implementation.

**Type/signature consistency across tasks:**
- `Bar { open, high, low, close, volume, ts_ns }` (Task 1) — used identically in Tasks 2–8's test
  helpers; no task adds or renames a field.
- `EvalCtx<'a> { positions, equity, day_start_equity, peak_equity, news, funding }` (Task 1) —
  constructed identically in Tasks 3, 7, 8.
- `Intent::Enter { symbol, side, target_fraction }` / `Intent::Exit { symbol, reason }` /
  `Intent::Halt { reason }` (Task 1) — Task 7's `on_bar` constructs exactly these three shapes; Task
  8's `apply_intents` and property tests match on exactly these three variants, no others.
- `Signal::update(&mut self, bar: &Bar, ctx: &EvalCtx) -> SignalState` (Task 3) — every one of the 5
  impls in Task 3 matches this signature exactly; Task 7's `state.signals.iter_mut()` loop calls it
  uniformly via `Box<dyn Signal>`.
- `SignalConfig::from_spec`/`build` (Task 3) — Task 7's `Interpreter::new()` calls `from_spec` per
  signal and stores the `Vec<SignalConfig>`; `on_bar`'s lazy per-symbol init calls `.build()` per
  config. No task diverges on the enum's variant field names between construction (Task 3) and use
  (Task 7).
- `PositionTrack { entry_price, bars_held, trailing_high }` / `ExitParams { stop_loss_pct,
  take_profit_pct, trailing_stop_pct, time_stop_bars }` (Task 5) — Task 7 constructs `PositionTrack`
  on entry with exactly these three fields and reads `ExitParams` from `Interpreter::new()`'s
  conversion of `spec.exit`; no field renamed or reordered between definition and use.
- `RiskParams { max_positions, max_gross_exposure, daily_loss_kill_pct, max_drawdown_kill_pct }`
  (Task 6) — same pattern, constructed in Task 7 from `spec.risk`, consumed by `check_kill_switches`/
  `can_open_position` with matching field names throughout.
- `f64_to_decimal`/`checked_pct_level` (Task 1) — used verbatim (same names, same signatures) in
  Tasks 3 (`SignalConfig::from_spec`), 4 (`SizingParams::from_spec`), 5 (`evaluate_exit`), 6
  (`check_kill_switches`), and 7 (`Interpreter::new()`'s `exit`/`risk` field conversions).

No gaps found requiring a new task.
