# Phase 3 Slice I — spec-engine core (signal_based interpreter) — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-3-spec-engine` (stacked on `phase-2-emergency`).
**Depends on:** `crates/contracts` (the v0.1 `StrategySpec`), `crates/marketdata`
(decimal helpers). First slice of Phase 3; the keystone that `backtester` (J) and
`bot-runtime` (L) both consume.

## Goal

Build `spec-engine`: the one deterministic interpreter that turns a validated
`StrategySpec` + incremental market state into abstract trading **intents**. The
same crate runs in backtest and live — interpretation logic is never forked, so
"one spec, three environments" is compiler-enforced.

## Non-negotiable constraints (inherited)

- **One interpreter (principle #8).** This crate is THE strategy-interpretation
  logic. `bot-runtime` and `backtester` call it; neither reimplements any of it.
- **Determinism.** No wall clock (time comes only from bar `ts_ns`), no RNG, no
  I/O, no ambient state. The same bar stream + spec produces byte-identical
  intents every run and in every environment. This is the property J asserts.
- **Money is never a float.** All prices/sizes/derived levels are
  `rust_decimal::Decimal`. The spec's `f64` parameters (percentages/thresholds)
  are converted to `Decimal` at the boundary before any price/size math; nothing
  money-derived is ever an `f64`.
- **LLMs propose, deterministic systems execute (principle #1).** This crate is
  the deterministic executor. No LLM anywhere near it.
- **spec-engine emits intents, never orders.** It never builds a broker order or
  touches the order path; the runtime translates intents into orders (L → the one
  order path) or simulated fills (J).

## Architecture

A pure library crate `spec-engine` exposing a stateful `Interpreter`, constructed
from a `StrategySpec` and fed one timeframe-bar at a time per symbol.

```rust
pub struct Interpreter { /* spec + per-symbol indicator/position state + portfolio state */ }

impl Interpreter {
    /// Cross-field validation happens here (sma fast < slow, exit thresholds
    /// consistent, timeframe/data consistency) — the semantics spec.rs deferred.
    pub fn new(spec: &StrategySpec) -> Result<Self, EngineError>;

    /// Feed one symbol's closed timeframe-bar. Returns the intents this close
    /// produces (possibly empty). Pure w.r.t. inputs; deterministic.
    pub fn on_bar(&mut self, symbol: &str, bar: &Bar, ctx: &EvalCtx) -> Vec<Intent>;
}
```

- **`Bar`**: `{ open, high, low, close, volume: Decimal, ts_ns: i64 }` — a bar at
  the spec's `schedule.timeframe`. The runtime aggregates raw `md.bars.1m` up to
  the spec timeframe and resolves any `Universe::Screen` to a concrete symbol
  list; spec-engine consumes the resolved symbols + timeframe bars. (Aggregation
  + screening are explicitly the runtime's job, not the interpreter's.)
- **`EvalCtx`**: the portfolio/market snapshot at this bar —
  `{ positions: &[Position], equity: Decimal, day_start_equity: Decimal,
  peak_equity: Decimal, news: Option<NewsInput>, funding: Option<FundingInput> }`.
  `Position { symbol, qty: Decimal, avg_price: Decimal }`. news/funding are `None`
  until their feeds land (NewsSentiment/FundingRateExtreme then simply produce no
  signal live; unit tests supply synthetic inputs now).
- **`Intent`** (what the interpreter emits):
  ```rust
  pub enum Intent {
      Enter { symbol: String, side: Side, target_fraction: Decimal },
      Exit  { symbol: String, reason: ExitReason },
      Halt  { reason: HaltReason },
  }
  pub enum Side { Long }                                  // v0.1 is long-only; Short is additive later
  pub enum ExitReason { StopLoss, TakeProfit, TrailingStop, TimeStop, Signal }
  pub enum HaltReason { DailyLossKill, MaxDrawdownKill }
  ```
  `target_fraction` is a fraction of equity (0..=1) the runtime multiplies by
  portfolio value to get shares/notional. `Halt` tells the runtime to flatten and
  stop this strategy.

## Interpretation logic (all `Decimal`)

**Indicators** — incremental, decimal, fixed-size rolling windows, one set per
symbol:
- `Sma(period)` — rolling mean of closes.
- `Rsi(period)` — Wilder's RSI over close-to-close changes.
- `RollingStats(lookback)` — rolling mean + population stddev (for z-score).
- `RealizedVol(lookback)` — stddev of returns, annualized (for VolTarget sizing).

**Signals (5)** — each a `Signal` producing `{ entry: bool, exit: bool }` for the
current bar:
- `SmaCross { fast, slow }` — entry when fast SMA crosses above slow; exit on
  cross below. (`new()` rejects `fast >= slow`.)
- `RsiThreshold { period, enter_below, exit_above? }` — entry when RSI < enter_below;
  exit when RSI > exit_above (if set).
- `ZscoreReversion { lookback_bars, entry_z, exit_z? }` — z = (close − mean)/stddev;
  entry when z <= entry_z; exit when z >= exit_z (if set). stddev==0 → no signal.
- `NewsSentiment { min_score, lookback_hours? }` — entry when `ctx.news.score >=
  min_score` within lookback; no data → no entry.
- `FundingRateExtreme { threshold_bps, direction }` — entry when funding beyond
  threshold in the configured direction; no data → no entry.

**Entry** — evaluated only when flat in that symbol:
- Combine entry-signals per `Entry.rule` (`AllSignals` = AND, `AnySignal` = OR).
- Gate: `risk.max_positions` (open count) and `risk.max_gross_exposure` (sum of
  open target fractions) must allow another position.
- On pass → `Enter { symbol, side: Long, target_fraction }` where target_fraction
  comes from **sizing**.

**Sizing** → `target_fraction: Decimal`:
- `FixedFraction { position_pct }` → `position_pct / 100`.
- `VolTarget { annual_vol_target_pct, max_position_pct }` →
  `min( annual_vol_target_pct / realized_vol , max_position_pct / 100 )`
  where `realized_vol` is the annualized realized volatility **as a percentage**
  (e.g. `30` for 30%), matching `RealizedVol`'s output units; if vol unavailable
  (warmup) or ≤ 0 → no entry yet. (Unit-consistent: `annual_vol_target_pct` and
  `realized_vol` are both percentages, so their ratio is a dimensionless leverage
  fraction; `max_position_pct/100` is the cap as a fraction. Do NOT divide the
  ratio by 100 and do NOT leave the cap as a raw percent — either mistake mis-sizes
  by ~100×.)

**Exit** — evaluated only when in position, first match wins in priority order:
1. **Risk kills** (portfolio-level, checked first every bar regardless of position):
   `equity <= day_start_equity * (1 − daily_loss_kill_pct/100)` → `Halt(DailyLossKill)`;
   `equity <= peak_equity * (1 − max_drawdown_kill_pct/100)` → `Halt(MaxDrawdownKill)`.
2. `stop_loss_pct` — `close <= entry * (1 − stop_loss_pct/100)` → `Exit(StopLoss)`.
3. `trailing_stop_pct` — `close <= trailing_high * (1 − trailing_stop_pct/100)`
   (trailing_high = max close since entry) → `Exit(TrailingStop)`.
4. `take_profit_pct` — `close >= entry * (1 + take_profit_pct/100)` → `Exit(TakeProfit)`.
5. `time_stop_bars` — bars_held >= time_stop_bars → `Exit(TimeStop)`.
6. exit-signal: **any** signal's `exit` flag true (OR — regardless of the entry
   rule; exits are protective and should fire easily) → `Exit(Signal)`.

Per-position state the interpreter tracks: `entry_price`, `bars_held`,
`trailing_high`. Position existence comes from `ctx.positions` (authoritative);
the interpreter reconciles its internal per-symbol tracking to it (a position that
disappeared from ctx — closed by the runtime/reconcile — resets tracking).

## Determinism & purity

- No `SystemTime`/`Instant`/`Date` — only `bar.ts_ns`. No `rand`. No file/network.
- All arithmetic in `Decimal`; spec `f64` params converted via
  `Decimal::from_f64_retain` (or string parse) exactly once at `new()`.
- Stable iteration order (indexed vectors, not `HashMap` iteration) so intent
  order is deterministic.
- `new()` is the single validation gate for cross-field semantics spec.rs left
  out; on violation returns `EngineError` (never panics).

## Module layout

```
crates/spec-engine/
  Cargo.toml            add rust_decimal, contracts, serde, thiserror, proptest(dev)
  src/lib.rs            pub api: Interpreter, Intent, Side, ExitReason, HaltReason, Bar, EvalCtx, Position, EngineError
  src/indicators.rs     Sma, Rsi, RollingStats, RealizedVol (incremental, decimal)
  src/signals.rs        the 5 Signal impls + Signal trait + SignalState
  src/sizing.rs         target_fraction from Sizing
  src/exit.rs           exit-priority evaluation → Option<ExitReason>
  src/risk.rs           kill-switch + gate checks → Option<HaltReason> / gate bools
  src/interpreter.rs    Interpreter: new() validation + on_bar() orchestration + per-symbol state
```

## Testing

- **Unit** per indicator (known-value vectors: SMA/RSI/stddev against hand-computed
  or published references), per signal (entry/exit boundary cases incl. no-data
  news/funding), sizing (both methods incl. warmup no-entry), exit priority
  (stop-before-take-profit, trailing high tracking, time stop, kill switches).
- **`new()` validation**: rejects `fast>=slow`, inconsistent exit thresholds, etc.
- **Property tests (proptest)**, mirroring the risk engine's rigor:
  - **Determinism**: feeding an arbitrary bar sequence twice through two fresh
    interpreters yields identical intent sequences.
  - **Totality**: `on_bar` never panics on any bar/ctx (arbitrary decimals incl.
    zero/negative/huge), and never emits `Enter` while already in position or
    `Exit` while flat.
- **No live smoke** for slice I (pure crate; J's backtester and L's bot-runtime
  exercise it end-to-end). A golden intent-sequence test over a small fixed bar
  fixture guards against interpretation drift, and J will later assert
  backtest≡live on the same specs.

## Out of scope (YAGNI / later slices)

- Universe **screening** resolution (needs ADV data; runtime's job) — slice I
  handles the symbols it's fed (`Universe::Static`).
- Order translation / broker orders (bot-runtime L, backtester J).
- Crash-resume state serialization (add when L needs recovery).
- v0.2 `kind` discriminator + grid/dca/rebalance (slice K).
- Short side (v0.1 is long-only; `Side::Short` is an additive later change).
