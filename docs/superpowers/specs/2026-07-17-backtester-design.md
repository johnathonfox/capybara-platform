# Phase 3 Slice J — backtester — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-3-backtester` (stacked on `phase-3-spec-engine`).
**Depends on:** `crates/spec-engine` (the `Interpreter` it drives), `crates/contracts`
(the `StrategySpec` + proto `Bar`), `crates/marketdata` (decimal helpers). Slice J of
Phase 3; the environment that proves the spec-engine's determinism over history.

## Goal

Build `tools/backtester`: a CLI that drives the **same** `spec-engine::Interpreter`
used live over historical bars, simulating the runtime (translate `Intent`s → fills →
portfolio → equity curve + metrics), fully deterministically. Same interpreter as live
is the point — the backtest can only differ from live in the fill model, never in the
decisions.

## Non-negotiable constraints (inherited)

- **One interpreter (principle #8).** The backtester constructs and drives
  `spec_engine::Interpreter`; it NEVER reimplements any interpretation logic.
- **Determinism.** No wall clock (time from `bar.ts_ns`), no RNG, no ambient state;
  the entire run — intents, fills, equity curve, metrics — is byte-stable for a given
  bars fixture + spec + config. A golden test asserts this.
- **Money is never a float.** All prices/sizes/cash/equity/metrics are
  `rust_decimal::Decimal`; the only `f64` is the spec's config, converted to Decimal
  inside spec-engine (already handled there).
- **No look-ahead.** An intent decided on bar T's close is filled no earlier than bar
  T+1 — never at the same close used to decide.
- **Emits nothing to the order path.** The backtester is an offline tool; it produces a
  report, never a broker order.

## Architecture & data flow

`tools/backtester` is a CLI binary (not a service). Modules:

```
tools/backtester/
  Cargo.toml            spec-engine, contracts, marketdata, rust_decimal, serde, serde_json, clap, thiserror
  src/main.rs           CLI (clap): parse args → run → write JSON report
  src/bars.rs           BarSource trait + NdjsonBarSource (file); Bar row type (Decimal OHLCV + ts_ns)
  src/timeframe.rs       roll_up: 1m bars → spec `schedule.timeframe` bars (open=first,high=max,low=min,close=last,vol=sum)
  src/portfolio.rs      Portfolio: cash + long positions; mark-to-market equity; day_start/peak tracking
  src/fills.rs          resolve a queued Intent on the next bar → a Fill (next-bar-open / intrabar level / gap)
  src/engine.rs         the backtest loop: per bar → build EvalCtx → interpreter.on_bar → queue intents → next-bar resolve → apply fills
  src/metrics.rs        Report: return/CAGR/Sharpe/max-drawdown/#trades/win-rate/avg-win/avg-loss from the equity curve + trade log
  src/report.rs         Report + EquityPoint + Trade types (serde) → JSON
```

**Per-bar loop** (in `engine.rs`), driven over timeframe bars in order:
1. Build `EvalCtx` from the `Portfolio` (positions, equity, day_start_equity, peak_equity)
   + `news`/`funding` = `None` (no historical feed in v1).
2. **Resolve any intents queued from the previous bar** into fills at THIS bar's prices
   (Section: Fill model), apply them to the `Portfolio`, append `Trade`s.
3. `interpreter.on_bar(symbol, &bar, &ctx)` → `Vec<Intent>`; **queue** them for next-bar
   resolution (no same-bar fill). A `Halt` intent flattens all positions at this bar's
   open and stops trading for the rest of the run (recorded).
4. Mark-to-market: `equity = cash + Σ(qty × bar.close)`; append an `EquityPoint`
   `{ts_ns, equity}`; update peak/day-start.

At end-of-data, any still-open position is marked-to-market at the last close (not
force-closed) for the final equity; the trade log notes it open.

**Bar source & timeframe:** `BarSource` trait yields 1m `Bar` rows in ts order; v1
`NdjsonBarSource` reads a file (one JSON bar per line: `{ts_ns, open, high, low, close,
volume}` as decimal strings). `timeframe::roll_up` groups consecutive 1m bars into the
spec's `schedule.timeframe` buckets (OHLC-combine) before feeding the interpreter. (The
existing `marketdata::Aggregator` is trade→1m and is NOT reused here; this is a small
bar→timeframe roll-up.)

## Fill model (`fills.rs`) — no look-ahead

An intent from bar T resolves on bar **T+1** (`open/high/low/close` Decimal). Per intent:
- **Enter** → fill at `T+1.open`, adjusted for slippage (buy: `open × (1 + slippage_bps/10000)`).
- **Exit(Signal | TimeStop)** → fill at `T+1.open`, slippage adverse (sell: `open × (1 − slippage_bps/10000)`).
- **Exit(StopLoss | TakeProfit | TrailingStop)** → the backtester recomputes the trigger
  **level** from the sim position's entry price + the spec's exit pct (stop/take_profit/
  trailing), then:
  - long stop/trailing (a sell): if `T+1.open <= level` → fill at `open` (gapped through);
    else if `T+1.low <= level` → fill at `level` (crossed intrabar); else fill at `open`.
  - take_profit (a sell): if `T+1.open >= level` → fill at `open`; else if `T+1.high >= level`
    → fill at `level`; else fill at `open`.
  - slippage adverse to the sell after the level is chosen.
- **Fees:** `fee_bps` on the fill notional (`|qty| × fill_price × fee_bps/10000`), deducted
  from cash on every fill (entry and exit).
- **Sizing** (Enter): `qty = (target_fraction × equity) / fill_price`, truncated to a
  reasonable scale; long-only (spec-engine v0.1). If `qty <= 0` or cash insufficient →
  no fill (recorded as skipped).

`slippage_bps` and `fee_bps` are CLI config, default `0` (a frictionless baseline is the
cleanest golden-test anchor; friction is opt-in).

## Portfolio (`portfolio.rs`)

`Portfolio { cash: Decimal, positions: Vec<SimPosition> }`, `SimPosition { symbol,
qty, avg_price, entry_ts_ns }`. Long-only. `equity(marks) = cash + Σ(qty × mark)`. Tracks
`day_start_equity` (reset on UTC-day change from `bar.ts_ns`) and `peak_equity` for the
risk kill-switches spec-engine reads. Applying a Fill updates cash/positions and, on a
close, emits a completed `Trade { symbol, entry_ts, entry_px, exit_ts, exit_px, qty,
pnl, reason }`.

## Metrics (`metrics.rs`) — all Decimal, from the equity curve + trades

total_return, CAGR (from first/last ts span), Sharpe (mean/stddev of per-bar returns,
annualized by bars-per-year from the ts cadence), max_drawdown (peak-to-trough on the
curve), num_trades, win_rate, avg_win, avg_loss, final_equity. Sharpe/vol reuse the same
population-stddev approach as spec-engine's indicators for consistency; divide-by-zero
(flat curve) → 0, never panic.

## CLI & output

```
backtester --spec <path.json> --bars <path.ndjson> --capital <decimal>
           [--fee-bps <n>] [--slippage-bps <n>] [--out <report.json>]
```
Parses + validates the spec via `contracts::spec::parse_and_validate` and builds the
`Interpreter` (surfacing `EngineError`). Writes the `Report` (metrics + equity curve +
trade log) as JSON to `--out` (or stdout). Non-zero exit on a bad spec / unreadable bars.

## Testing

- **Unit:** `timeframe::roll_up` (1m→5m OHLC-combine, partial last bucket); `fills`
  (entry at next open; stop gap-through-fills-at-open vs intrabar-fills-at-level vs
  no-cross-fills-at-open; take_profit symmetric; slippage/fee applied correctly);
  `portfolio` (cash/qty/pnl math, day_start/peak tracking); each `metric` known-value
  (a hand-computed equity curve → exact return/drawdown/Sharpe/win-rate).
- **Golden test:** a fixed small 1m bar fixture + a fixed signal_based spec + zero
  friction → a byte-stable `Report` (intents, fills, equity curve, metrics), the
  analogue of phase-1's golden candle test. Guards determinism + interpretation drift
  end-to-end.
- **Determinism:** running the same inputs twice yields an identical report (no
  clock/RNG). (spec-engine's own proptest already guarantees identical intents.)
- **No live smoke** (offline tool). Slice L's bot-runtime is where live execution over
  the real order path is smoked; a natural follow-up is a parity check that the same
  spec+bars yields the same intent sequence in backtester and bot-runtime.

## Out of scope (YAGNI / later)

Timescale bar source (a fast-follow `BarSource` impl); short-selling; margin/leverage;
multi-symbol cross-position effects beyond independent long positions; parameter sweeps /
optimization; portfolio-level rebalancing (v0.2 `rebalance` kind is slice K).
