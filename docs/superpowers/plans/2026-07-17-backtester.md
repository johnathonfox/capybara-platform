# backtester Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `tools/backtester` — a CLI that drives the same `spec_engine::Interpreter` used live over historical bars, translating its `Intent`s into simulated fills, a portfolio, an equity curve, and a metrics report, fully deterministically.

**Architecture:** A pure-function pipeline over an in-memory bar vector: `bars::NdjsonBarSource` reads 1m `spec_engine::Bar` rows from a file, `timeframe::roll_up` combines them to the spec's timeframe, `engine::run` drives `Interpreter::on_bar` bar-by-bar — resolving each bar's queued intents into `fills::resolve_*` fills against a `portfolio::Portfolio` before rebuilding `EvalCtx` for the next `on_bar` call — and `metrics`/`report` turn the resulting equity curve + trade log into a serializable `Report`. `main.rs` is a thin `clap` CLI wiring these together.

**Tech Stack:** Rust, `spec-engine` (the `Interpreter` this crate drives, never reimplements), `contracts` (`StrategySpec`, `parse_and_validate`), `marketdata` (`decimal::parse_decimal` for NDJSON boundary parsing), `rust_decimal` (`maths` feature for `sqrt`/`checked_powd` in metrics), `serde`/`serde_json`, `thiserror` (library errors), `anyhow` (binary edge), `clap` (derive CLI).

## Global Constraints

- One interpreter (principle #8): the backtester constructs and drives `spec_engine::Interpreter`; it never reimplements any interpretation logic.
- Determinism: no wall clock, no RNG, no ambient state — time comes only from `Bar::ts_ns`; the entire run (intents, fills, equity curve, metrics) is byte-stable for a given bars fixture + spec + config.
- Money is never a float: all prices/sizes/cash/equity/metrics are `rust_decimal::Decimal`; the only `f64` is the spec's config, which is converted to `Decimal` inside spec-engine, not here.
- No look-ahead: an intent decided on bar T's close fills no earlier than bar T+1 — never at the same close used to decide.
- The backtester emits a report, never an order — it is an offline tool with no path to the broker.
- `clippy -D warnings` and `cargo fmt --all --check` must both pass (the CI gate — see root `CLAUDE.md`).

---

## File Structure

```
tools/backtester/
  Cargo.toml            spec-engine, contracts, marketdata, rust_decimal (maths), serde, serde_json,
                         thiserror, anyhow, clap (derive)
  src/bars.rs            BarSource trait + NdjsonBarSource (file) + pub(crate) parse_ndjson; bar rows
                          ARE spec_engine::Bar directly (see Task 1 decision)
  src/timeframe.rs        roll_up: 1m Bar rows -> spec schedule.timeframe Bar rows (OHLC-combine)
  src/portfolio.rs       Fill, Trade, SimPosition, Portfolio (cash/positions/day_start/peak/trailing,
                          apply_fill)
  src/fills.rs            FillConfig, resolve_enter, resolve_exit — the T+1 fill model
  src/engine.rs           EquityPoint, BacktestOutput, run() — the per-bar backtest loop
  src/metrics.rs          Metrics + compute() — all Decimal metric formulas
  src/report.rs           Report + from_output() + to_json()
  src/main.rs             clap CLI: parse spec+bars -> run -> write JSON report
```

**Bar type decision:** the backtester's internal bar type IS `spec_engine::Bar` — fed directly into
`Interpreter::on_bar`, never converted to/from a parallel type. `bars.rs`/`timeframe.rs` produce and
transform `Vec<spec_engine::Bar>` throughout.

**Assumptions flagged up front** (resolving gaps/ambiguities between the design doc and the real
`spec-engine`/`contracts` signatures — stated here so a reviewer can object before code lands):

1. **Per-bar loop ordering is fills-then-ctx, not ctx-then-fills.** The design doc's prose lists "1.
   Build EvalCtx... 2. Resolve intents..." but the global no-look-ahead constraint and spec-engine's
   own bidirectional position reconciliation (`crates/spec-engine/src/interpreter.rs` lines ~172–191:
   a `ctx.positions` that doesn't show a position the interpreter itself is tracking causes it to
   *drop* that tracking) require the opposite order: resolve this bar's queued fills into the
   `Portfolio` FIRST, then build `EvalCtx` from the now-current `Portfolio`, then call `on_bar`. Task 5
   implements it in this order and documents why.
2. **`Halt` is queued and resolved at T+1's open, exactly like `Enter`/`Exit`** — not flattened at "this
   bar's open" as the per-bar-loop prose literally reads. The doc's own global constraint ("An intent
   decided on bar T's close is filled no earlier than bar T+1") is authoritative over that one line of
   loop-summary prose, and a same-bar-close flatten would be a direct violation of it. A `Halt` flatten
   is resolved via `fills::resolve_exit` with `ExitReason::Signal` (the closest existing reason —
   `spec_engine::ExitReason` has no halt-specific variant); `BacktestOutput::halted` is the authoritative
   record of *why* the flatten happened, independent of the `Trade.reason` it produced.
3. **Stop-loss/take-profit/trailing-stop LEVELS are recomputed from the backtester's OWN simulated
   position** (`SimPosition.avg_price`, `SimPosition.trailing_high`), not from spec-engine's internal
   `PositionTrack`/`ExitParams` (both `pub(crate)` to spec-engine, unreachable from here, and keyed off
   the *decision bar's close* rather than the backtester's actual T+1 fill price). This is explicitly
   sanctioned by the design doc: "the backtest can only differ from live in the fill model, never in the
   decisions" — the interpreter alone decides WHETHER/WHEN an exit fires (already true by construction,
   since we call `interpreter.on_bar` directly); the backtester's level recompute only decides WHERE
   within the T+1 bar that already-decided exit executes.
4. **`SimPosition.trailing_high`** is tracked by `Portfolio::update_trailing_high`, called once per bar
   with that bar's close (mirroring spec-engine's own `track.trailing_high = track.trailing_high.max(bar.close)`
   update rule), initialized to the fill price on entry.
5. **`D1`/`H1`/etc. timeframe buckets are epoch-aligned**, not market-calendar/session-aligned (`ts_ns.div_euclid(bucket_width_ns) * bucket_width_ns`) — no session-boundary or market-calendar awareness is in scope for v1 `timeframe::roll_up`.
6. **Enter sizing's `equity`** is the `Portfolio`'s mark-to-market equity computed fresh at the fill
   bar's open (not the ctx-equity value from the decision bar) — the most current, cash-consistent
   number available at the moment of sizing.
7. **Backtests are single-symbol in v1** (`engine::run` takes one `symbol: &str`), matching the design
   doc's "Out of scope: multi-symbol cross-position effects" and `BarSource` yielding one instrument's
   bars. `main.rs` errors on a `Universe::Screen` or a `Universe::Static` with more than one symbol.
8. **Fractional shares are out of scope for v1 sizing** — `resolve_enter`'s quantity is `.trunc()`-ed to
   a whole share/unit count.

---

## Task 1: Crate scaffold + `bars.rs` — NDJSON bar ingestion

**Files:**
- Modify: root `Cargo.toml` (add `clap` to `[workspace.dependencies]`)
- Modify: `tools/backtester/Cargo.toml`
- Modify: `tools/backtester/src/main.rs` (replace the stub)
- Create: `tools/backtester/src/bars.rs`

**Interfaces:**
- Consumes: `spec_engine::Bar { open, high, low, close, volume: Decimal, ts_ns: i64 }`;
  `marketdata::decimal::parse_decimal(&str) -> Result<Decimal, MoneyError>`.
- Produces (used by Task 2 and Task 7): `pub trait BarSource { fn bars(&self) -> Result<Vec<Bar>, BarSourceError>; }`,
  `pub struct NdjsonBarSource`, `pub(crate) fn parse_ndjson(reader: impl BufRead) -> Result<Vec<Bar>, BarSourceError>`.

- [ ] **Step 1: Add `clap` to the workspace and wire the crate's dependencies**

Modify root `Cargo.toml`'s `[workspace.dependencies]` — add this line (alphabetical position after
`chrono`, matching the existing list's rough grouping is not required, just append is fine):

```toml
clap = { version = "4", features = ["derive"] }
```

Replace `tools/backtester/Cargo.toml` entirely:

```toml
[package]
name = "backtester"
version.workspace = true
edition.workspace = true

[dependencies]
spec-engine = { path = "../../crates/spec-engine" }
contracts = { path = "../../crates/contracts" }
marketdata = { path = "../../crates/marketdata" }
rust_decimal = { workspace = true, features = ["maths"] }
serde = { workspace = true }
serde_json = { workspace = true }
thiserror = { workspace = true }
anyhow = { workspace = true }
clap = { workspace = true }
```

- [ ] **Step 2: Write the failing test**

Create `tools/backtester/src/bars.rs`:

```rust
//! Historical bar ingestion: the `BarSource` trait + the NDJSON file
//! reader. Bar rows ARE `spec_engine::Bar` directly — the backtester feeds
//! the interpreter the exact same type the live runtime does (no parallel
//! bar type, no conversion step). Money is never a float: NDJSON OHLCV
//! fields are decimal strings, parsed via `marketdata::decimal::parse_decimal`
//! at the boundary, never through `f64` (CLAUDE.md, docs/legacy/LESSONS.md).

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use marketdata::decimal::{parse_decimal, MoneyError};
use serde::Deserialize;
use spec_engine::Bar;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum BarSourceError {
    #[error("opening bars file {path}: {source}")]
    Open {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("reading bars file: {0}")]
    Io(#[from] std::io::Error),
    #[error("line {line}: invalid bar JSON: {source}")]
    Json {
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("line {line}: invalid decimal field {field}: {source}")]
    Decimal {
        line: usize,
        field: &'static str,
        #[source]
        source: MoneyError,
    },
}

/// Yields 1m `Bar` rows in timestamp order for one symbol. v1 has a single
/// file-backed impl (`NdjsonBarSource`); a Timescale-backed impl is a
/// documented fast-follow (design doc, "Out of scope").
pub trait BarSource {
    fn bars(&self) -> Result<Vec<Bar>, BarSourceError>;
}

/// Reads one JSON bar per line from a file:
/// `{"ts_ns":..,"open":"..","high":"..","low":"..","close":"..","volume":".."}`.
/// A blank line is skipped; any other malformed line is a hard error — a
/// backtest over silently-dropped bars would misrepresent the strategy.
pub struct NdjsonBarSource {
    path: PathBuf,
}

impl NdjsonBarSource {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }
}

impl BarSource for NdjsonBarSource {
    fn bars(&self) -> Result<Vec<Bar>, BarSourceError> {
        let file = File::open(&self.path).map_err(|source| BarSourceError::Open {
            path: self.path.display().to_string(),
            source,
        })?;
        parse_ndjson(BufReader::new(file))
    }
}

/// One raw NDJSON bar row — OHLCV fields are decimal strings on the wire,
/// never JSON numbers, so the parse path never touches `f64`.
#[derive(Debug, Deserialize)]
struct RawBar {
    ts_ns: i64,
    open: String,
    high: String,
    low: String,
    close: String,
    volume: String,
}

impl RawBar {
    fn into_bar(self, line: usize) -> Result<Bar, BarSourceError> {
        Ok(Bar {
            open: parse_field(&self.open, "open", line)?,
            high: parse_field(&self.high, "high", line)?,
            low: parse_field(&self.low, "low", line)?,
            close: parse_field(&self.close, "close", line)?,
            volume: parse_field(&self.volume, "volume", line)?,
            ts_ns: self.ts_ns,
        })
    }
}

fn parse_field(
    raw: &str,
    field: &'static str,
    line: usize,
) -> Result<rust_decimal::Decimal, BarSourceError> {
    parse_decimal(raw).map_err(|source| BarSourceError::Decimal {
        line,
        field,
        source,
    })
}

/// Parse NDJSON bar rows from any buffered reader — split out from
/// `NdjsonBarSource::bars` so tests can feed an in-memory `&[u8]` (which
/// implements `BufRead`) instead of touching the filesystem.
pub(crate) fn parse_ndjson(reader: impl BufRead) -> Result<Vec<Bar>, BarSourceError> {
    let mut out = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let raw: RawBar = serde_json::from_str(&line).map_err(|source| BarSourceError::Json {
            line: idx + 1,
            source,
        })?;
        out.push(raw.into_bar(idx + 1)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ndjson_bars_into_spec_engine_bar_rows_skipping_blank_lines() {
        let ndjson = "{\"ts_ns\":1000,\"open\":\"10.00\",\"high\":\"10.50\",\"low\":\"9.90\",\"close\":\"10.25\",\"volume\":\"100\"}\n\
                       \n\
                       {\"ts_ns\":2000,\"open\":\"10.25\",\"high\":\"10.75\",\"low\":\"10.10\",\"close\":\"10.60\",\"volume\":\"150\"}\n";

        let bars = parse_ndjson(ndjson.as_bytes()).unwrap();

        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts_ns, 1000);
        assert_eq!(bars[0].open, parse_decimal("10.00").unwrap());
        assert_eq!(bars[0].high, parse_decimal("10.50").unwrap());
        assert_eq!(bars[0].low, parse_decimal("9.90").unwrap());
        assert_eq!(bars[0].close, parse_decimal("10.25").unwrap());
        assert_eq!(bars[0].volume, parse_decimal("100").unwrap());
        assert_eq!(bars[1].ts_ns, 2000);
        assert_eq!(bars[1].close, parse_decimal("10.60").unwrap());
    }

    #[test]
    fn rejects_a_line_with_an_invalid_decimal_field() {
        let ndjson = "{\"ts_ns\":0,\"open\":\"not-a-number\",\"high\":\"1\",\"low\":\"1\",\"close\":\"1\",\"volume\":\"1\"}\n";
        let err = parse_ndjson(ndjson.as_bytes()).unwrap_err();
        assert!(matches!(err, BarSourceError::Decimal { line: 1, field: "open", .. }));
    }
}
```

Replace `tools/backtester/src/main.rs` with just enough to make the crate compile as a binary while
Task 1 lands (full CLI wiring is Task 7):

```rust
//! CLI over spec-engine, driven over historical bars. Same interpreter as
//! live — that is the point. Phase 3, Slice J.

mod bars;

fn main() {
    println!("backtester: scaffold — see PLAN.md / docs/superpowers/plans/2026-07-17-backtester.md");
}
```

- [ ] **Step 3: Run — verify it fails**

Run: `cargo test -p backtester`
Expected: FAIL to compile (`bars.rs` didn't exist before this step; `contracts`/`spec-engine`/
`marketdata`/`clap` not yet in `Cargo.lock` for this crate) — confirms this is a real from-scratch
addition, not a no-op.

- [ ] **Step 4: Run — verify it passes**

Run: `cargo test -p backtester`
Expected: `2 passed`.

- [ ] **Step 5: Lint**

Run: `cargo fmt --all --check && cargo clippy -p backtester --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml tools/backtester/Cargo.toml tools/backtester/src/main.rs tools/backtester/src/bars.rs
git commit -m "feat(backtester): crate scaffold + NDJSON bar ingestion (bars.rs)"
```

---

## Task 2: `timeframe.rs` — roll 1m bars up to the spec's timeframe

**Files:**
- Create: `tools/backtester/src/timeframe.rs`
- Modify: `tools/backtester/src/main.rs` (add `mod timeframe;`)

**Interfaces:**
- Consumes: `spec_engine::Bar`; `contracts::spec::Timeframe` (`M1`/`M5`/`M15`/`H1`/`D1`).
- Produces (used by Task 7's `main.rs`): `pub fn roll_up(bars: &[Bar], timeframe: Timeframe) -> Vec<Bar>`.

- [ ] **Step 1: Write the failing test**

Create `tools/backtester/src/timeframe.rs`:

```rust
//! Rolls 1m `Bar` rows up to the spec's `schedule.timeframe`: OHLC-combine
//! (open=first, high=max, low=min, close=last, volume=sum) over consecutive
//! fixed-width, epoch-aligned windows keyed off `Bar::ts_ns` (Task 2
//! assumption: no market-calendar/session alignment in v1). NOT
//! `marketdata`'s trade-aggregator — this is bar-to-coarser-bar, a distinct
//! small transform (design doc).

use contracts::spec::Timeframe;
use spec_engine::Bar;

fn bucket_width_ns(timeframe: Timeframe) -> i64 {
    const MINUTE_NS: i64 = 60_000_000_000;
    match timeframe {
        Timeframe::M1 => MINUTE_NS,
        Timeframe::M5 => 5 * MINUTE_NS,
        Timeframe::M15 => 15 * MINUTE_NS,
        Timeframe::H1 => 60 * MINUTE_NS,
        Timeframe::D1 => 24 * 60 * MINUTE_NS,
    }
}

/// Combine consecutive 1m `bars` (assumed sorted ascending by `ts_ns`) into
/// `timeframe`-width OHLC buckets. A bucket's `ts_ns` is its first
/// contributing bar's `ts_ns` (bar-open convention, matching the input). The
/// final bucket is included even if partial — the design doc calls this out
/// explicitly ("partial last bucket").
pub fn roll_up(bars: &[Bar], timeframe: Timeframe) -> Vec<Bar> {
    if timeframe == Timeframe::M1 {
        return bars.to_vec();
    }
    let width = bucket_width_ns(timeframe);
    let mut out: Vec<Bar> = Vec::new();
    let mut current_bucket_start: Option<i64> = None;

    for bar in bars {
        let this_bucket = bar.ts_ns.div_euclid(width) * width;
        if current_bucket_start == Some(this_bucket) {
            let last = out.last_mut().expect("current_bucket_start implies out is non-empty");
            last.high = last.high.max(bar.high);
            last.low = last.low.min(bar.low);
            last.close = bar.close;
            last.volume += bar.volume;
        } else {
            current_bucket_start = Some(this_bucket);
            out.push(*bar);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn bar(ts_ns: i64, o: i64, h: i64, l: i64, c: i64, v: i64) -> Bar {
        Bar {
            open: Decimal::from(o),
            high: Decimal::from(h),
            low: Decimal::from(l),
            close: Decimal::from(c),
            volume: Decimal::from(v),
            ts_ns,
        }
    }

    #[test]
    fn m1_timeframe_is_a_no_op() {
        let bars = vec![bar(0, 1, 2, 0, 1, 10), bar(60_000_000_000, 1, 2, 0, 1, 10)];
        assert_eq!(roll_up(&bars, Timeframe::M1), bars);
    }

    #[test]
    fn rolls_up_six_1m_bars_into_a_full_5m_bucket_plus_a_partial_bucket() {
        let min = 60_000_000_000i64;
        let bars = vec![
            bar(0, 10, 11, 9, 10, 100),
            bar(min, 10, 12, 10, 11, 100),
            bar(2 * min, 11, 13, 11, 12, 100),
            bar(3 * min, 12, 12, 10, 10, 100),
            bar(4 * min, 10, 15, 9, 14, 100), // completes bucket [0, 5m)
            bar(5 * min, 14, 16, 13, 15, 100), // starts a new, partial bucket
        ];

        let rolled = roll_up(&bars, Timeframe::M5);

        assert_eq!(rolled.len(), 2);
        assert_eq!(
            rolled[0],
            bar(0, 10, 15, 9, 14, 500)
        );
        assert_eq!(
            rolled[1],
            bar(5 * min, 14, 16, 13, 15, 100)
        );
    }

    #[test]
    fn empty_input_rolls_up_to_empty_output() {
        assert_eq!(roll_up(&[], Timeframe::D1), Vec::<Bar>::new());
    }
}
```

- [ ] **Step 2: Run — verify it fails**

Run: `cargo test -p backtester`
Expected: FAIL to compile — `timeframe` module not wired into `main.rs` yet, `Timeframe`/`contracts`
usage errors.

- [ ] **Step 3: Wire the module into `main.rs`**

In `tools/backtester/src/main.rs`, add below `mod bars;`:

```rust
mod timeframe;
```

- [ ] **Step 4: Run — verify it passes**

Run: `cargo test -p backtester`
Expected: `5 passed` (2 from `bars.rs` + 3 from `timeframe.rs`).

- [ ] **Step 5: Lint**

Run: `cargo fmt --all --check && cargo clippy -p backtester --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Commit**

```bash
git add tools/backtester/src/timeframe.rs tools/backtester/src/main.rs
git commit -m "feat(backtester): timeframe roll-up — 1m bars to spec schedule.timeframe"
```

---

## Task 3: `portfolio.rs` — Fill, Trade, SimPosition, Portfolio

**Files:**
- Create: `tools/backtester/src/portfolio.rs`
- Modify: `tools/backtester/src/main.rs` (add `mod portfolio;`)

**Interfaces:**
- Consumes: `rust_decimal::Decimal`; `spec_engine::ExitReason`.
- Produces (used by Task 4's `fills.rs` and Task 5's `engine.rs`): `pub enum Fill { Entry {..}, Exit {..}, Skipped {..} }`,
  `pub struct Trade { symbol, entry_ts_ns, entry_price, exit_ts_ns, exit_price, qty, pnl, reason }`,
  `pub struct SimPosition { symbol, qty, avg_price, entry_ts_ns, entry_fee, trailing_high }`,
  `pub struct Portfolio` with `new(starting_capital) -> Self`, `equity(&self, symbol: &str, mark: Decimal) -> Decimal`,
  `mark_day_and_peak(&mut self, ts_ns: i64, equity_now: Decimal)`, `update_trailing_high(&mut self, symbol: &str, bar_close: Decimal)`,
  `position(&self, symbol: &str) -> Option<&SimPosition>`, `apply_fill(&mut self, fill: &Fill) -> Option<Trade>`,
  and public fields `cash`, `positions`, `day_start_equity`, `peak_equity`.

`Fill` is defined here (not in `fills.rs`, which produces it) because `Portfolio::apply_fill` — this
task's own subject — needs the type to compile its test; `fills.rs` (Task 4) imports `portfolio::Fill`.

- [ ] **Step 1: Write the failing test**

Create `tools/backtester/src/portfolio.rs`:

```rust
//! The simulated broker book: cash + long positions, equity mark-to-market,
//! day_start/peak equity tracking (for spec-engine's kill switches, fed via
//! `EvalCtx`), and completed-trade emission. Long-only (spec-engine v0.1;
//! design doc "Out of scope: short-selling").

use rust_decimal::Decimal;
use serde::Serialize;
use spec_engine::ExitReason;

/// One simulated fill the engine applies to the `Portfolio`. Produced by
/// `fills::resolve_enter`/`resolve_exit` (Task 4).
#[derive(Debug, Clone, PartialEq)]
pub enum Fill {
    Entry {
        symbol: String,
        qty: Decimal,
        price: Decimal,
        fee: Decimal,
        ts_ns: i64,
    },
    Exit {
        symbol: String,
        qty: Decimal,
        price: Decimal,
        fee: Decimal,
        reason: ExitReason,
        ts_ns: i64,
    },
    /// No cash/position effect — recorded by the caller (Task 5) for
    /// diagnostics, never applied.
    Skipped { symbol: String, reason: String },
}

/// A completed round-trip, emitted by `Portfolio::apply_fill` when an
/// `Exit` fill closes a position. `pnl` is net of both entry and exit fees:
/// `(exit_price - entry_price) * qty - exit_fee - entry_fee`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Trade {
    pub symbol: String,
    pub entry_ts_ns: i64,
    pub entry_price: Decimal,
    pub exit_ts_ns: i64,
    pub exit_price: Decimal,
    pub qty: Decimal,
    pub pnl: Decimal,
    pub reason: ExitReason,
}

/// One currently-open simulated position.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SimPosition {
    pub symbol: String,
    pub qty: Decimal,
    pub avg_price: Decimal,
    pub entry_ts_ns: i64,
    pub entry_fee: Decimal,
    /// Running max of bar closes since entry — mirrors spec-engine's own
    /// `PositionTrack.trailing_high` update rule (Task 4 assumption #4).
    /// Initialized to the fill price on entry.
    pub trailing_high: Decimal,
}

/// UTC-day width in nanoseconds, for `day_start_equity` rollover detection.
const NS_PER_DAY: i64 = 86_400_000_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Portfolio {
    pub cash: Decimal,
    pub positions: Vec<SimPosition>,
    pub day_start_equity: Decimal,
    pub peak_equity: Decimal,
    current_day: Option<i64>,
}

impl Portfolio {
    pub fn new(starting_capital: Decimal) -> Self {
        Self {
            cash: starting_capital,
            positions: Vec::new(),
            day_start_equity: starting_capital,
            peak_equity: starting_capital,
            current_day: None,
        }
    }

    /// Mark-to-market equity for a single-symbol backtest (Task-list
    /// assumption #7): `cash + qty * mark` for any open position in
    /// `symbol`, `cash` alone if flat.
    pub fn equity(&self, symbol: &str, mark: Decimal) -> Decimal {
        let position_value = self
            .positions
            .iter()
            .filter(|p| p.symbol == symbol)
            .fold(Decimal::ZERO, |acc, p| acc + p.qty * mark);
        self.cash + position_value
    }

    /// Roll `day_start_equity` forward on a UTC-day change (from `ts_ns`)
    /// and extend `peak_equity`. Call once per bar, after `equity_now` is
    /// known, before building `EvalCtx`.
    pub fn mark_day_and_peak(&mut self, ts_ns: i64, equity_now: Decimal) {
        let day = ts_ns.div_euclid(NS_PER_DAY);
        if self.current_day != Some(day) {
            self.current_day = Some(day);
            self.day_start_equity = equity_now;
        }
        self.peak_equity = self.peak_equity.max(equity_now);
    }

    /// Advance `trailing_high` for any open position in `symbol` using this
    /// bar's close. No-op if flat.
    pub fn update_trailing_high(&mut self, symbol: &str, bar_close: Decimal) {
        if let Some(position) = self.positions.iter_mut().find(|p| p.symbol == symbol) {
            position.trailing_high = position.trailing_high.max(bar_close);
        }
    }

    pub fn position(&self, symbol: &str) -> Option<&SimPosition> {
        self.positions.iter().find(|p| p.symbol == symbol)
    }

    /// Apply one resolved `Fill`. Returns `Some(Trade)` when the fill closes
    /// a position (an `Exit` fill matching an open position), `None` for an
    /// `Entry` fill, a `Skipped` fill, or an `Exit` with no matching open
    /// position (defensive — should not happen given the engine's own
    /// bookkeeping).
    pub fn apply_fill(&mut self, fill: &Fill) -> Option<Trade> {
        match fill {
            Fill::Entry {
                symbol,
                qty,
                price,
                fee,
                ts_ns,
            } => {
                self.cash -= *qty * *price + *fee;
                self.positions.push(SimPosition {
                    symbol: symbol.clone(),
                    qty: *qty,
                    avg_price: *price,
                    entry_ts_ns: *ts_ns,
                    entry_fee: *fee,
                    trailing_high: *price,
                });
                None
            }
            Fill::Exit {
                symbol,
                qty,
                price,
                fee,
                reason,
                ts_ns,
            } => {
                let idx = self.positions.iter().position(|p| &p.symbol == symbol)?;
                let position = self.positions.remove(idx);
                self.cash += *qty * *price - *fee;
                let pnl = (*price - position.avg_price) * *qty - *fee - position.entry_fee;
                Some(Trade {
                    symbol: symbol.clone(),
                    entry_ts_ns: position.entry_ts_ns,
                    entry_price: position.avg_price,
                    exit_ts_ns: *ts_ns,
                    exit_price: *price,
                    qty: *qty,
                    pnl,
                    reason: *reason,
                })
            }
            Fill::Skipped { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_entry_fill_debits_cash_and_opens_a_position() {
        let mut portfolio = Portfolio::new(Decimal::from(100_000));

        let trade = portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(100),
            price: Decimal::from(50),
            fee: Decimal::from(5),
            ts_ns: 1000,
        });

        assert_eq!(trade, None);
        assert_eq!(portfolio.cash, Decimal::from(100_000 - 100 * 50 - 5));
        let position = portfolio.position("AAPL.US").unwrap();
        assert_eq!(position.qty, Decimal::from(100));
        assert_eq!(position.avg_price, Decimal::from(50));
        assert_eq!(position.entry_fee, Decimal::from(5));
        assert_eq!(position.trailing_high, Decimal::from(50));
    }

    #[test]
    fn apply_exit_fill_credits_cash_closes_the_position_and_returns_a_trade_with_net_pnl() {
        let mut portfolio = Portfolio::new(Decimal::from(100_000));
        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(100),
            price: Decimal::from(50),
            fee: Decimal::from(5),
            ts_ns: 1000,
        });

        let trade = portfolio
            .apply_fill(&Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(60),
                fee: Decimal::from(6),
                reason: ExitReason::Signal,
                ts_ns: 2000,
            })
            .unwrap();

        assert_eq!(portfolio.position("AAPL.US"), None);
        // cash = 94995 (after entry) + 100*60 - 6 = 94995 + 5994 = 100989
        assert_eq!(portfolio.cash, Decimal::from(100_989));
        assert_eq!(trade.entry_price, Decimal::from(50));
        assert_eq!(trade.exit_price, Decimal::from(60));
        assert_eq!(trade.qty, Decimal::from(100));
        // pnl = (60-50)*100 - 6 - 5 = 1000 - 11 = 989
        assert_eq!(trade.pnl, Decimal::from(989));
        assert_eq!(trade.reason, ExitReason::Signal);
    }

    #[test]
    fn equity_reflects_cash_plus_open_position_marked_at_the_given_price() {
        let mut portfolio = Portfolio::new(Decimal::from(1000));
        assert_eq!(portfolio.equity("AAPL.US", Decimal::from(999)), Decimal::from(1000));

        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(10),
            price: Decimal::from(50),
            fee: Decimal::ZERO,
            ts_ns: 0,
        });
        // cash = 500, position 10 @ mark 55 -> equity = 500 + 550 = 1050
        assert_eq!(portfolio.equity("AAPL.US", Decimal::from(55)), Decimal::from(1050));
    }

    #[test]
    fn mark_day_and_peak_resets_day_start_equity_on_a_utc_day_change_and_tracks_the_running_peak() {
        let mut portfolio = Portfolio::new(Decimal::from(1000));
        let day_ns = NS_PER_DAY;

        portfolio.mark_day_and_peak(0, Decimal::from(1000));
        assert_eq!(portfolio.day_start_equity, Decimal::from(1000));
        assert_eq!(portfolio.peak_equity, Decimal::from(1000));

        portfolio.mark_day_and_peak(1000, Decimal::from(1200)); // same day
        assert_eq!(portfolio.day_start_equity, Decimal::from(1000)); // unchanged
        assert_eq!(portfolio.peak_equity, Decimal::from(1200));

        portfolio.mark_day_and_peak(day_ns, Decimal::from(900)); // next day, equity dropped
        assert_eq!(portfolio.day_start_equity, Decimal::from(900)); // reset to this bar's equity
        assert_eq!(portfolio.peak_equity, Decimal::from(1200)); // peak still stands
    }

    #[test]
    fn update_trailing_high_tracks_the_running_max_close_and_is_a_no_op_when_flat() {
        let mut portfolio = Portfolio::new(Decimal::from(1000));
        portfolio.update_trailing_high("AAPL.US", Decimal::from(999)); // no position: no-op, no panic

        portfolio.apply_fill(&Fill::Entry {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(1),
            price: Decimal::from(100),
            fee: Decimal::ZERO,
            ts_ns: 0,
        });
        assert_eq!(portfolio.position("AAPL.US").unwrap().trailing_high, Decimal::from(100));

        portfolio.update_trailing_high("AAPL.US", Decimal::from(110));
        assert_eq!(portfolio.position("AAPL.US").unwrap().trailing_high, Decimal::from(110));

        portfolio.update_trailing_high("AAPL.US", Decimal::from(105)); // lower close: no regression
        assert_eq!(portfolio.position("AAPL.US").unwrap().trailing_high, Decimal::from(110));
    }
}
```

- [ ] **Step 2: Run — verify it fails**

Run: `cargo test -p backtester`
Expected: FAIL to compile — `portfolio` not wired into `main.rs`.

- [ ] **Step 3: Wire the module into `main.rs`**

Add below `mod timeframe;`:

```rust
mod portfolio;
```

- [ ] **Step 4: Run — verify it passes**

Run: `cargo test -p backtester`
Expected: `10 passed` (5 prior + 5 from `portfolio.rs`).

- [ ] **Step 5: Lint**

Run: `cargo fmt --all --check && cargo clippy -p backtester --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Commit**

```bash
git add tools/backtester/src/portfolio.rs tools/backtester/src/main.rs
git commit -m "feat(backtester): portfolio — Fill/Trade/SimPosition + cash/qty/pnl accounting"
```

---

## Task 4: `fills.rs` — the T+1 fill model

**Files:**
- Create: `tools/backtester/src/fills.rs`
- Modify: `tools/backtester/src/main.rs` (add `mod fills;`)

**Interfaces:**
- Consumes: `spec_engine::{Bar, ExitReason}`; `contracts::spec::Exit`; `crate::portfolio::{Fill, SimPosition}`.
- Produces (used by Task 5's `engine.rs`): `pub struct FillConfig { fee_bps, slippage_bps }`,
  `pub fn resolve_enter(symbol: &str, target_fraction: Decimal, equity: Decimal, cash: Decimal, fill_bar: &Bar, config: &FillConfig) -> Fill`,
  `pub fn resolve_exit(symbol: &str, reason: ExitReason, position: &SimPosition, exit_spec: &Exit, fill_bar: &Bar, config: &FillConfig) -> Fill`.

- [ ] **Step 1: Write the failing test**

Create `tools/backtester/src/fills.rs`:

```rust
//! Resolves one queued `Intent` into a `portfolio::Fill` against the NEXT
//! bar's OHLC — the T+1 no-look-ahead boundary (CLAUDE.md / design doc).
//! Stop/take-profit/trailing LEVELS are recomputed here from the sim
//! position's own tracked entry price / trailing high (plan assumption #3)
//! — spec-engine's internal `PositionTrack`/`ExitParams` are `pub(crate)`
//! and unreachable from here; the interpreter alone decides WHETHER/WHEN an
//! exit fires (already guaranteed, since the engine calls
//! `interpreter.on_bar` directly), this module only decides WHERE within
//! the fill bar it executes.

use contracts::spec::Exit as ExitSpec;
use rust_decimal::Decimal;
use spec_engine::{Bar, ExitReason};

use crate::portfolio::{Fill, SimPosition};

const BPS_DIVISOR: i64 = 10_000;

/// Friction config, both in basis points (1 bp = 0.01%). `Decimal` (not
/// `u32`) so it composes directly with price/notional arithmetic without a
/// conversion at every call site.
#[derive(Debug, Clone, Copy)]
pub struct FillConfig {
    pub fee_bps: Decimal,
    pub slippage_bps: Decimal,
}

fn slip(price: Decimal, slippage_bps: Decimal, favorable_up: bool) -> Decimal {
    let factor = slippage_bps / Decimal::from(BPS_DIVISOR);
    if favorable_up {
        price * (Decimal::ONE + factor)
    } else {
        price * (Decimal::ONE - factor)
    }
}

fn fee(qty: Decimal, price: Decimal, fee_bps: Decimal) -> Decimal {
    (qty * price).abs() * fee_bps / Decimal::from(BPS_DIVISOR)
}

fn level_below(base: Decimal, pct: f64) -> Decimal {
    let pct_dec = Decimal::from_f64_retain(pct).unwrap_or(Decimal::ZERO);
    base * (Decimal::ONE - pct_dec / Decimal::from(100))
}

fn level_above(base: Decimal, pct: f64) -> Decimal {
    let pct_dec = Decimal::from_f64_retain(pct).unwrap_or(Decimal::ZERO);
    base * (Decimal::ONE + pct_dec / Decimal::from(100))
}

/// A sell-side protective level (stop-loss/trailing-stop): gapped through if
/// `open <= level` (fills at `open` — worse for the seller than `level`);
/// else fills at `level` if `low` crossed it intrabar; else the level was
/// never reached this bar (the interpreter already decided to exit on the
/// prior bar's close, so this arm is defensive rather than expected —
/// resolves conservatively to `open` rather than panicking).
fn resolve_sell_level(bar: &Bar, level: Decimal) -> Decimal {
    if bar.open <= level {
        bar.open
    } else if bar.low <= level {
        level
    } else {
        bar.open
    }
}

/// A take-profit level (also a sell, but favorable at a HIGHER price):
/// gapped through if `open >= level`; else fills at `level` if `high`
/// crossed it intrabar; else `open` (same defensive fallback as
/// `resolve_sell_level`).
fn resolve_take_profit_level(bar: &Bar, level: Decimal) -> Decimal {
    if bar.open >= level {
        bar.open
    } else if bar.high >= level {
        level
    } else {
        bar.open
    }
}

/// Resolve a queued `Enter{symbol, target_fraction}` against `fill_bar`
/// (bar T+1). Sizing: `qty = (target_fraction * equity) / fill_price`,
/// `.trunc()`-ed to a whole share/unit (plan assumption #8 — fractional
/// shares are out of scope for v1). `Fill::Skipped` if the sized quantity is
/// `<= 0` or the notional + fee exceeds available cash.
pub fn resolve_enter(
    symbol: &str,
    target_fraction: Decimal,
    equity: Decimal,
    cash: Decimal,
    fill_bar: &Bar,
    config: &FillConfig,
) -> Fill {
    let fill_price = slip(fill_bar.open, config.slippage_bps, true);
    if fill_price <= Decimal::ZERO {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "non-positive fill price".to_string(),
        };
    }
    let target_notional = target_fraction * equity;
    let qty = (target_notional / fill_price).trunc();
    if qty <= Decimal::ZERO {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "sized quantity is zero".to_string(),
        };
    }
    let fee_amt = fee(qty, fill_price, config.fee_bps);
    if qty * fill_price + fee_amt > cash {
        return Fill::Skipped {
            symbol: symbol.to_string(),
            reason: "insufficient cash".to_string(),
        };
    }
    Fill::Entry {
        symbol: symbol.to_string(),
        qty,
        price: fill_price,
        fee: fee_amt,
        ts_ns: fill_bar.ts_ns,
    }
}

/// Resolve a queued `Exit{symbol, reason}` (or a `Halt` flatten, which the
/// engine — Task 5 — resolves via this same function with
/// `ExitReason::Signal`) against `fill_bar` (bar T+1) and the sim
/// `position`.
pub fn resolve_exit(
    symbol: &str,
    reason: ExitReason,
    position: &SimPosition,
    exit_spec: &ExitSpec,
    fill_bar: &Bar,
    config: &FillConfig,
) -> Fill {
    let raw_price = match reason {
        ExitReason::Signal | ExitReason::TimeStop => fill_bar.open,
        ExitReason::StopLoss => {
            resolve_sell_level(fill_bar, level_below(position.avg_price, exit_spec.stop_loss_pct))
        }
        ExitReason::TrailingStop => {
            let pct = exit_spec.trailing_stop_pct.unwrap_or(exit_spec.stop_loss_pct);
            resolve_sell_level(fill_bar, level_below(position.trailing_high, pct))
        }
        ExitReason::TakeProfit => {
            let pct = exit_spec.take_profit_pct.unwrap_or(0.0);
            resolve_take_profit_level(fill_bar, level_above(position.avg_price, pct))
        }
    };
    let fill_price = slip(raw_price, config.slippage_bps, false);
    let fee_amt = fee(position.qty, fill_price, config.fee_bps);
    Fill::Exit {
        symbol: symbol.to_string(),
        qty: position.qty,
        price: fill_price,
        fee: fee_amt,
        reason,
        ts_ns: fill_bar.ts_ns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frictionless() -> FillConfig {
        FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        }
    }

    fn flat_bar(ts_ns: i64, open: i64, high: i64, low: i64, close: i64) -> Bar {
        Bar {
            open: Decimal::from(open),
            high: Decimal::from(high),
            low: Decimal::from(low),
            close: Decimal::from(close),
            volume: Decimal::ZERO,
            ts_ns,
        }
    }

    fn position(avg_price: i64, trailing_high: i64) -> SimPosition {
        SimPosition {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(100),
            avg_price: Decimal::from(avg_price),
            entry_ts_ns: 0,
            entry_fee: Decimal::ZERO,
            trailing_high: Decimal::from(trailing_high),
        }
    }

    fn exit_spec(stop: f64, take_profit: Option<f64>, trailing: Option<f64>) -> ExitSpec {
        ExitSpec {
            stop_loss_pct: stop,
            take_profit_pct: take_profit,
            trailing_stop_pct: trailing,
            time_stop_bars: None,
        }
    }

    #[test]
    fn resolve_enter_sizes_qty_from_target_fraction_and_equity() {
        let bar = flat_bar(1000, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
            Decimal::new(25, 2), // 0.25
            Decimal::from(100_000),
            Decimal::from(100_000),
            &bar,
            &frictionless(),
        );
        assert_eq!(
            fill,
            Fill::Entry {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(500), // 0.25 * 100_000 / 50
                price: Decimal::from(50),
                fee: Decimal::ZERO,
                ts_ns: 1000,
            }
        );
    }

    #[test]
    fn resolve_enter_skips_when_cash_is_insufficient() {
        let bar = flat_bar(0, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
            Decimal::new(5, 1), // 0.5
            Decimal::from(100_000), // equity used for sizing
            Decimal::from(1_000),   // but actual cash is far less
            &bar,
            &frictionless(),
        );
        assert!(matches!(fill, Fill::Skipped { reason, .. } if reason == "insufficient cash"));
    }

    #[test]
    fn resolve_enter_skips_when_sized_quantity_truncates_to_zero() {
        let bar = flat_bar(0, 50, 50, 50, 50);
        let fill = resolve_enter(
            "AAPL.US",
            Decimal::new(1, 3), // 0.001
            Decimal::from(100),
            Decimal::from(100),
            &bar,
            &frictionless(),
        );
        assert!(matches!(fill, Fill::Skipped { reason, .. } if reason == "sized quantity is zero"));
    }

    #[test]
    fn resolve_enter_applies_slippage_up_and_fee_on_notional() {
        let bar = flat_bar(0, 100, 100, 100, 100);
        let config = FillConfig {
            fee_bps: Decimal::from(50),      // 0.5%
            slippage_bps: Decimal::from(100), // 1%
        };
        let fill = resolve_enter(
            "AAPL.US",
            Decimal::ONE,
            Decimal::from(1010),
            Decimal::from(2000),
            &bar,
            &config,
        );
        // fill_price = 100 * 1.01 = 101; qty = trunc(1010/101) = 10;
        // fee = 10*101*0.005 = 5.05
        assert_eq!(
            fill,
            Fill::Entry {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(10),
                price: Decimal::from(101),
                fee: Decimal::new(505, 2),
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_signal_and_time_stop_fill_at_open() {
        let bar = flat_bar(2000, 97, 99, 96, 98);
        let pos = position(100, 100);
        for reason in [ExitReason::Signal, ExitReason::TimeStop] {
            let fill = resolve_exit(
                "AAPL.US",
                reason,
                &pos,
                &exit_spec(5.0, None, None),
                &bar,
                &frictionless(),
            );
            assert_eq!(
                fill,
                Fill::Exit {
                    symbol: "AAPL.US".to_string(),
                    qty: Decimal::from(100),
                    price: Decimal::from(97),
                    fee: Decimal::ZERO,
                    reason,
                    ts_ns: 2000,
                }
            );
        }
    }

    #[test]
    fn resolve_exit_stop_loss_gaps_through_and_fills_at_open() {
        // entry 100, 5% stop -> level 95; bar opens below the level.
        let bar = flat_bar(0, 90, 92, 88, 91);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        );
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(90),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_stop_loss_crosses_intrabar_and_fills_at_the_level() {
        // level = 95; open(97) is above it, but low(93) crosses it.
        let bar = flat_bar(0, 97, 98, 93, 96);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        );
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(95),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_stop_loss_never_crossed_falls_back_to_open() {
        // level = 95; neither open(97) nor low(96) reach it.
        let bar = flat_bar(0, 97, 99, 96, 98);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::StopLoss,
            &position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &frictionless(),
        );
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(97),
                fee: Decimal::ZERO,
                reason: ExitReason::StopLoss,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_trailing_stop_uses_trailing_high_not_avg_price() {
        // avg_price=100 but trailing_high=120, 5% trailing -> level=114.
        let bar = flat_bar(0, 110, 112, 108, 111);
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::TrailingStop,
            &position(100, 120),
            &exit_spec(5.0, None, Some(5.0)),
            &bar,
            &frictionless(),
        );
        // open(110) <= level(114): gapped through, fills at open.
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(110),
                fee: Decimal::ZERO,
                reason: ExitReason::TrailingStop,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_take_profit_is_symmetric_with_stop_loss() {
        // entry 100, 10% take profit -> level 110.
        let gap_bar = flat_bar(0, 115, 116, 114, 115);
        let gap_fill = resolve_exit(
            "AAPL.US",
            ExitReason::TakeProfit,
            &position(100, 100),
            &exit_spec(5.0, Some(10.0), None),
            &gap_bar,
            &frictionless(),
        );
        assert_eq!(
            gap_fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(115),
                fee: Decimal::ZERO,
                reason: ExitReason::TakeProfit,
                ts_ns: 0,
            }
        );

        let intrabar_bar = flat_bar(0, 105, 112, 104, 108);
        let intrabar_fill = resolve_exit(
            "AAPL.US",
            ExitReason::TakeProfit,
            &position(100, 100),
            &exit_spec(5.0, Some(10.0), None),
            &intrabar_bar,
            &frictionless(),
        );
        assert_eq!(
            intrabar_fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(110),
                fee: Decimal::ZERO,
                reason: ExitReason::TakeProfit,
                ts_ns: 0,
            }
        );
    }

    #[test]
    fn resolve_exit_applies_adverse_slippage_and_fee() {
        let bar = flat_bar(0, 100, 100, 100, 100);
        let config = FillConfig {
            fee_bps: Decimal::from(50),
            slippage_bps: Decimal::from(100),
        };
        let fill = resolve_exit(
            "AAPL.US",
            ExitReason::Signal,
            &position(100, 100),
            &exit_spec(5.0, None, None),
            &bar,
            &config,
        );
        // fill_price = 100 * 0.99 = 99; fee = 100*99*0.005 = 49.5
        assert_eq!(
            fill,
            Fill::Exit {
                symbol: "AAPL.US".to_string(),
                qty: Decimal::from(100),
                price: Decimal::from(99),
                fee: Decimal::new(495, 1),
                reason: ExitReason::Signal,
                ts_ns: 0,
            }
        );
    }
}
```

- [ ] **Step 2: Run — verify it fails**

Run: `cargo test -p backtester`
Expected: FAIL to compile — `fills` not wired into `main.rs`.

- [ ] **Step 3: Wire the module into `main.rs`**

Add below `mod portfolio;`:

```rust
mod fills;
```

- [ ] **Step 4: Run — verify it passes**

Run: `cargo test -p backtester`
Expected: `21 passed` (10 prior + 11 from `fills.rs`).

- [ ] **Step 5: Lint**

Run: `cargo fmt --all --check && cargo clippy -p backtester --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Commit**

```bash
git add tools/backtester/src/fills.rs tools/backtester/src/main.rs
git commit -m "feat(backtester): fill model — next-bar-open entry, stop/trailing/take-profit levels, slippage/fees"
```

---

## Task 5: `engine.rs` — the backtest loop

**Files:**
- Create: `tools/backtester/src/engine.rs`
- Modify: `tools/backtester/src/main.rs` (add `mod engine;`)

**Interfaces:**
- Consumes: `spec_engine::{Bar, EvalCtx, ExitReason, HaltReason, Intent, Interpreter, Position}`;
  `contracts::spec::StrategySpec`; `crate::fills::{self, FillConfig}`; `crate::portfolio::{Portfolio, SimPosition, Trade}`.
- Produces (used by Task 6's `report.rs` and Task 7's `main.rs`):
  `pub struct EquityPoint { ts_ns: i64, equity: Decimal }`,
  `pub struct BacktestOutput { equity_curve, trades, open_position, halted }`,
  `pub fn run(interpreter: &mut Interpreter, spec: &StrategySpec, symbol: &str, bars: &[Bar], starting_capital: Decimal, config: &FillConfig) -> BacktestOutput`.

- [ ] **Step 1: Write the failing test**

Create `tools/backtester/src/engine.rs`:

```rust
//! The backtest loop: for each timeframe bar, resolve intents queued from
//! the previous bar into fills (no look-ahead — the constraint this module
//! exists to uphold), rebuild `EvalCtx` from the now-current `Portfolio`,
//! drive `interpreter.on_bar`, queue the new intents for next-bar
//! resolution, mark-to-market, and record.
//!
//! **Ordering note (plan assumption #1):** fills are resolved BEFORE
//! `EvalCtx` is built for this bar — not after, as the design doc's prose
//! numbering reads — so `ctx.positions` reflects the just-applied fill.
//! Otherwise spec-engine's own ctx-vs-tracked-position reconciliation
//! (`crates/spec-engine/src/interpreter.rs`, the `just_appeared_from_ctx`
//! logic) would see a position the interpreter itself believes it holds
//! missing from `ctx.positions` on the bar immediately after an entry
//! fills, and spuriously drop exit tracking for it.
//!
//! **Halt note (plan assumption #2):** a `Halt` intent is queued and
//! resolved at T+1's open exactly like `Enter`/`Exit` (via
//! `fills::resolve_exit` with `ExitReason::Signal`), not flattened
//! same-bar — the global no-look-ahead constraint is authoritative over the
//! design doc's per-bar-loop summary prose. `BacktestOutput::halted` is the
//! authoritative record of why the flatten happened.

use contracts::spec::StrategySpec;
use rust_decimal::Decimal;
use serde::Serialize;
use spec_engine::{EvalCtx, ExitReason, HaltReason, Intent, Interpreter, Position};

use crate::fills::{self, FillConfig};
use crate::portfolio::{Portfolio, SimPosition, Trade};

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct EquityPoint {
    pub ts_ns: i64,
    pub equity: Decimal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BacktestOutput {
    pub equity_curve: Vec<EquityPoint>,
    pub trades: Vec<Trade>,
    /// Any position still open at the end of the bar stream — marked to
    /// market in the final `EquityPoint`, never force-closed (design doc).
    pub open_position: Option<SimPosition>,
    pub halted: Option<HaltReason>,
}

/// Run the backtest loop over `bars` (already rolled up to the spec's
/// timeframe, via `timeframe::roll_up`) for the single `symbol` the
/// interpreter and portfolio track (multi-symbol backtests are out of scope
/// for v1 — plan assumption #7). `interpreter` must already be constructed
/// from `spec` (`Interpreter::new(spec)`); both are taken so `&spec.exit`
/// is available for fill-level recomputation without re-validating the spec
/// here.
pub fn run(
    interpreter: &mut Interpreter,
    spec: &StrategySpec,
    symbol: &str,
    bars: &[spec_engine::Bar],
    starting_capital: Decimal,
    config: &FillConfig,
) -> BacktestOutput {
    let mut portfolio = Portfolio::new(starting_capital);
    let mut equity_curve = Vec::with_capacity(bars.len());
    let mut trades = Vec::new();
    let mut queued: Vec<Intent> = Vec::new();
    let mut halted: Option<HaltReason> = None;

    for bar in bars {
        // 1. Resolve intents queued from the previous bar at THIS bar's
        //    prices — no look-ahead: an intent decided on the prior bar's
        //    close fills no earlier than this bar.
        for intent in queued.drain(..) {
            let fill = match intent {
                Intent::Enter { target_fraction, .. } => {
                    let equity_for_sizing = portfolio.equity(symbol, bar.open);
                    fills::resolve_enter(
                        symbol,
                        target_fraction,
                        equity_for_sizing,
                        portfolio.cash,
                        bar,
                        config,
                    )
                }
                Intent::Exit { reason, .. } => match portfolio.position(symbol) {
                    Some(position) => {
                        fills::resolve_exit(symbol, reason, position, &spec.exit, bar, config)
                    }
                    None => continue, // nothing open to exit; defensive, should not happen
                },
                Intent::Halt { .. } => match portfolio.position(symbol) {
                    Some(position) => fills::resolve_exit(
                        symbol,
                        ExitReason::Signal,
                        position,
                        &spec.exit,
                        bar,
                        config,
                    ),
                    None => continue,
                },
            };
            if let Some(trade) = portfolio.apply_fill(&fill) {
                trades.push(trade);
            }
        }

        // 2. Mark-to-market at this bar's close; this equity value also
        //    seeds `ctx.equity` below.
        let equity_now = portfolio.equity(symbol, bar.close);
        portfolio.mark_day_and_peak(bar.ts_ns, equity_now);
        portfolio.update_trailing_high(symbol, bar.close);

        // 3. Drive the interpreter — unless already halted, in which case
        //    no further bars are evaluated (the flatten already
        //    queued/applied; the loop continues only to keep recording the
        //    equity curve through the end of the data).
        if halted.is_none() {
            let ctx_position = portfolio.position(symbol).map(|p| Position {
                symbol: symbol.to_string(),
                qty: p.qty,
                avg_price: p.avg_price,
            });
            let ctx_positions: Vec<Position> = ctx_position.into_iter().collect();
            let ctx = EvalCtx {
                positions: &ctx_positions,
                equity: equity_now,
                day_start_equity: portfolio.day_start_equity,
                peak_equity: portfolio.peak_equity,
                news: None,
                funding: None,
            };
            let intents = interpreter.on_bar(symbol, bar, &ctx);
            for intent in &intents {
                if let Intent::Halt { reason } = intent {
                    halted = Some(*reason);
                }
            }
            queued = intents;
        }

        equity_curve.push(EquityPoint {
            ts_ns: bar.ts_ns,
            equity: equity_now,
        });
    }

    let open_position = portfolio.position(symbol).cloned();
    BacktestOutput {
        equity_curve,
        trades,
        open_position,
        halted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule,
        Signal as SpecSignal, Sizing, SpecAssetClass, Timeframe, Universe, UniverseStatic,
    };

    /// SmaCross(1,2), 5% stop, FixedFraction 25%, D1 — the same minimal
    /// shape used by spec-engine's own tests, built here against
    /// `contracts::spec` directly (spec-engine's private `sample_spec()`
    /// test helper isn't exported).
    fn sample_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "engine-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![SpecSignal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 1,
                slow: 2,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 5.0,
                take_profit_pct: None,
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.0,
                daily_loss_kill_pct: 50.0,
                max_drawdown_kill_pct: 50.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    fn flat_bar(ts_ns: i64, close: i64) -> spec_engine::Bar {
        let d = Decimal::from(close);
        spec_engine::Bar {
            open: d,
            high: d,
            low: d,
            close: d,
            volume: Decimal::ZERO,
            ts_ns,
        }
    }

    fn frictionless() -> FillConfig {
        FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        }
    }

    // 4 flat daily bars, closes 10,10,12,11.4: SmaCross(1,2) crosses above
    // on bar index 2 (close=12) -> Enter queued; resolves at bar index 3's
    // open (=11.4), opening a position; that same bar's close (11.4) also
    // hits the 5% stop off entry=12 (level=11.4) from the INTERPRETER's own
    // perspective -> Exit(StopLoss) decided but not yet resolved (no bar 4
    // exists) — proving both the entry-fill path and the
    // decided-but-unresolved-at-end-of-data path in one small fixture.
    #[test]
    fn enters_on_the_bar_after_a_cross_and_leaves_the_exit_decision_queued_at_end_of_data() {
        let spec = sample_spec();
        let mut interpreter = Interpreter::new(&spec).unwrap();
        let day_ns = 86_400_000_000_000i64;
        let bars = vec![
            flat_bar(0, 10),
            flat_bar(day_ns, 10),
            flat_bar(2 * day_ns, 12),
            flat_bar(3 * day_ns, 11 /* placeholder, overridden below */),
        ];
        let mut bars = bars;
        bars[3].open = Decimal::new(114, 1);
        bars[3].high = Decimal::new(114, 1);
        bars[3].low = Decimal::new(114, 1);
        bars[3].close = Decimal::new(114, 1);

        let output = run(
            &mut interpreter,
            &spec,
            "AAPL.US",
            &bars,
            Decimal::from(100_000),
            &frictionless(),
        );

        assert_eq!(output.trades, vec![]); // exit decided, not yet resolved
        assert_eq!(output.halted, None);
        let open = output.open_position.expect("entry should have filled");
        assert_eq!(open.avg_price, Decimal::new(114, 1));
        assert_eq!(open.qty, Decimal::from(2192)); // trunc(0.25*100_000/11.4)
        assert_eq!(output.equity_curve.len(), 4);
        // bars 0-2: flat cash, no position yet.
        for point in &output.equity_curve[0..3] {
            assert_eq!(point.equity, Decimal::from(100_000));
        }
        // bar 3: entry filled at 11.4, marked at the same flat close -> unchanged.
        assert_eq!(output.equity_curve[3].equity, Decimal::from(100_000));
    }
}
```

- [ ] **Step 2: Run — verify it fails**

Run: `cargo test -p backtester`
Expected: FAIL to compile — `engine` not wired into `main.rs`.

- [ ] **Step 3: Wire the module into `main.rs`**

Add below `mod fills;`:

```rust
mod engine;
```

- [ ] **Step 4: Run — verify it passes**

Run: `cargo test -p backtester`
Expected: `22 passed` (21 prior + 1 from `engine.rs`).

- [ ] **Step 5: Lint**

Run: `cargo fmt --all --check && cargo clippy -p backtester --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Commit**

```bash
git add tools/backtester/src/engine.rs tools/backtester/src/main.rs
git commit -m "feat(backtester): the backtest loop — fills-then-ctx ordering, Halt flatten, mark-to-market"
```

---

## Task 6: `metrics.rs` + `report.rs` — metric formulas and the JSON report

**Files:**
- Create: `tools/backtester/src/metrics.rs`
- Create: `tools/backtester/src/report.rs`
- Modify: `tools/backtester/src/main.rs` (add `mod metrics;` and `mod report;`)

**Interfaces:**
- Consumes: `crate::engine::{BacktestOutput, EquityPoint}`; `crate::portfolio::{SimPosition, Trade}`;
  `spec_engine::HaltReason`.
- Produces (used by Task 7's `main.rs`): `pub struct Metrics { .. }`,
  `pub fn compute(starting_capital: Decimal, curve: &[EquityPoint], trades: &[Trade]) -> Metrics`,
  `pub struct Report { .. }`, `Report::from_output(spec_id: &str, starting_capital: Decimal, output: BacktestOutput) -> Report`,
  `Report::to_json(&self) -> Result<String, serde_json::Error>`.

- [ ] **Step 1: Write the failing test for `metrics.rs`**

Create `tools/backtester/src/metrics.rs`:

```rust
//! Report metrics computed from the equity curve + trade log, all Decimal.
//! Every formula is div-by-zero-guarded (a flat or single-point curve, or
//! an empty trade log, returns 0 — never panics or produces NaN). Sharpe's
//! mean/population-stddev is reimplemented directly here rather than reused
//! from spec-engine's `RollingStats` (which is `pub(crate)` there).

use rust_decimal::{Decimal, MathematicalOps};
use serde::Serialize;

use crate::engine::EquityPoint;
use crate::portfolio::Trade;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Metrics {
    pub total_return_pct: Decimal,
    pub cagr_pct: Decimal,
    pub sharpe: Decimal,
    pub max_drawdown_pct: Decimal,
    pub num_trades: u32,
    pub win_rate_pct: Decimal,
    pub avg_win: Decimal,
    pub avg_loss: Decimal,
}

const NS_PER_YEAR: i64 = 365 * 86_400 * 1_000_000_000;

pub fn compute(starting_capital: Decimal, curve: &[EquityPoint], trades: &[Trade]) -> Metrics {
    let final_equity = curve.last().map(|p| p.equity).unwrap_or(starting_capital);
    Metrics {
        total_return_pct: total_return_pct(starting_capital, final_equity),
        cagr_pct: cagr_pct(starting_capital, final_equity, curve),
        sharpe: sharpe(curve),
        max_drawdown_pct: max_drawdown_pct(curve),
        num_trades: trades.len() as u32,
        win_rate_pct: win_rate_pct(trades),
        avg_win: avg_win(trades),
        avg_loss: avg_loss(trades),
    }
}

fn total_return_pct(start: Decimal, end: Decimal) -> Decimal {
    if start.is_zero() {
        return Decimal::ZERO;
    }
    (end - start) / start * Decimal::from(100)
}

fn cagr_pct(start: Decimal, end: Decimal, curve: &[EquityPoint]) -> Decimal {
    if start <= Decimal::ZERO || end <= Decimal::ZERO || curve.len() < 2 {
        return Decimal::ZERO;
    }
    let span_ns = curve.last().unwrap().ts_ns - curve.first().unwrap().ts_ns;
    if span_ns <= 0 {
        return Decimal::ZERO;
    }
    let years = Decimal::from(span_ns) / Decimal::from(NS_PER_YEAR);
    if years <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let exponent = match Decimal::ONE.checked_div(years) {
        Some(e) => e,
        None => return Decimal::ZERO,
    };
    let ratio = end / start;
    let growth = match ratio.checked_powd(exponent) {
        Some(g) => g,
        None => return Decimal::ZERO,
    };
    (growth - Decimal::ONE) * Decimal::from(100)
}

/// Per-bar simple returns' mean / population-stddev, annualized by the
/// curve's average bar-to-bar interval.
fn sharpe(curve: &[EquityPoint]) -> Decimal {
    if curve.len() < 3 {
        return Decimal::ZERO;
    }
    let mut returns: Vec<Decimal> = Vec::with_capacity(curve.len() - 1);
    for pair in curve.windows(2) {
        let (prev, next) = (pair[0].equity, pair[1].equity);
        if prev.is_zero() {
            continue;
        }
        returns.push((next - prev) / prev);
    }
    if returns.len() < 2 {
        return Decimal::ZERO;
    }
    let n = Decimal::from(returns.len() as u64);
    let sum: Decimal = returns.iter().fold(Decimal::ZERO, |acc, r| acc + *r);
    let mean = sum / n;
    let variance_sum: Decimal = returns.iter().fold(Decimal::ZERO, |acc, r| {
        let deviation = *r - mean;
        acc + deviation * deviation
    });
    let variance = variance_sum / n;
    let stddev = match variance.sqrt() {
        Some(s) => s,
        None => return Decimal::ZERO,
    };
    if stddev.is_zero() {
        return Decimal::ZERO;
    }

    let total_span_ns = curve.last().unwrap().ts_ns - curve.first().unwrap().ts_ns;
    if total_span_ns <= 0 {
        return Decimal::ZERO;
    }
    let avg_interval_ns = Decimal::from(total_span_ns) / Decimal::from((curve.len() - 1) as u64);
    if avg_interval_ns <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let bars_per_year = Decimal::from(NS_PER_YEAR) / avg_interval_ns;
    let annualization = match bars_per_year.sqrt() {
        Some(a) => a,
        None => return Decimal::ZERO,
    };
    (mean / stddev) * annualization
}

fn max_drawdown_pct(curve: &[EquityPoint]) -> Decimal {
    let mut peak = match curve.first() {
        Some(p) => p.equity,
        None => return Decimal::ZERO,
    };
    let mut max_dd = Decimal::ZERO;
    for point in curve {
        if point.equity > peak {
            peak = point.equity;
        }
        if peak > Decimal::ZERO {
            let dd = (peak - point.equity) / peak * Decimal::from(100);
            if dd > max_dd {
                max_dd = dd;
            }
        }
    }
    max_dd
}

fn win_rate_pct(trades: &[Trade]) -> Decimal {
    if trades.is_empty() {
        return Decimal::ZERO;
    }
    let wins = trades.iter().filter(|t| t.pnl > Decimal::ZERO).count();
    Decimal::from(wins as u64) / Decimal::from(trades.len() as u64) * Decimal::from(100)
}

fn avg_win(trades: &[Trade]) -> Decimal {
    let wins: Vec<Decimal> = trades
        .iter()
        .filter(|t| t.pnl > Decimal::ZERO)
        .map(|t| t.pnl)
        .collect();
    if wins.is_empty() {
        return Decimal::ZERO;
    }
    wins.iter().fold(Decimal::ZERO, |acc, v| acc + *v) / Decimal::from(wins.len() as u64)
}

fn avg_loss(trades: &[Trade]) -> Decimal {
    let losses: Vec<Decimal> = trades
        .iter()
        .filter(|t| t.pnl < Decimal::ZERO)
        .map(|t| t.pnl)
        .collect();
    if losses.is_empty() {
        return Decimal::ZERO;
    }
    losses.iter().fold(Decimal::ZERO, |acc, v| acc + *v) / Decimal::from(losses.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spec_engine::ExitReason;

    fn point(ts_ns: i64, equity: i64) -> EquityPoint {
        EquityPoint {
            ts_ns,
            equity: Decimal::from(equity),
        }
    }

    fn trade(pnl: Decimal) -> Trade {
        Trade {
            symbol: "AAPL.US".to_string(),
            entry_ts_ns: 0,
            entry_price: Decimal::ZERO,
            exit_ts_ns: 1,
            exit_price: Decimal::ZERO,
            qty: Decimal::ONE,
            pnl,
            reason: ExitReason::Signal,
        }
    }

    #[test]
    fn total_return_max_drawdown_and_trade_stats_are_hand_computable() {
        let curve = vec![point(0, 1000), point(1, 1200), point(2, 900), point(3, 1300), point(4, 1300)];
        let trades = vec![
            trade(Decimal::from(10)),
            trade(Decimal::from(-5)),
            trade(Decimal::from(20)),
            trade(Decimal::from(-15)),
        ];

        let m = compute(Decimal::from(1000), &curve, &trades);

        assert_eq!(m.total_return_pct, Decimal::from(30)); // (1300-1000)/1000*100
        assert_eq!(m.max_drawdown_pct, Decimal::from(25)); // (1200-900)/1200*100
        assert_eq!(m.num_trades, 4);
        assert_eq!(m.win_rate_pct, Decimal::from(50)); // 2 of 4
        assert_eq!(m.avg_win, Decimal::from(15)); // (10+20)/2
        assert_eq!(m.avg_loss, Decimal::from(-10)); // (-5-15)/2
    }

    #[test]
    fn cagr_matches_the_hand_computed_square_root_within_tolerance() {
        // start=1000, end=1210, exactly 2 years span -> years=2, ratio=1.21,
        // growth = 1.21^0.5 = 1.1 -> cagr = 10%.
        let curve = vec![point(0, 1000), point(2 * NS_PER_YEAR, 1210)];
        let m = compute(Decimal::from(1000), &curve, &[]);
        let diff = (m.cagr_pct - Decimal::from(10)).abs();
        assert!(diff < Decimal::new(1, 3), "cagr_pct={} not within tolerance of 10", m.cagr_pct);
    }

    #[test]
    fn sharpe_matches_the_hand_computed_value_within_tolerance() {
        // Equally-year-spaced curve (annualization factor = 1 exactly):
        // returns [0.10, -0.10, 0.10, -0.02], mean=0.02, variance=0.0072,
        // stddev=sqrt(0.0072)~=0.0848528137, sharpe=mean/stddev~=0.2357022604.
        let curve = vec![
            point(0, 1000),
            point(NS_PER_YEAR, 1100),
            point(2 * NS_PER_YEAR, 990),
            point(3 * NS_PER_YEAR, 1089),
        ];
        // 1089 * 0.98 = 1067.22 -> use a Decimal literal since EquityPoint's
        // helper here takes an integer equity.
        let mut curve = curve;
        curve.push(EquityPoint {
            ts_ns: 4 * NS_PER_YEAR,
            equity: Decimal::new(106722, 2),
        });

        let m = compute(Decimal::from(1000), &curve, &[]);
        let diff = (m.sharpe - Decimal::new(235702, 6)).abs();
        assert!(diff < Decimal::new(1, 4), "sharpe={} not within tolerance", m.sharpe);
    }

    #[test]
    fn degenerate_inputs_return_zero_never_panic() {
        assert_eq!(compute(Decimal::ZERO, &[], &[]).total_return_pct, Decimal::ZERO);
        let flat = vec![point(0, 1000), point(1, 1000), point(2, 1000)];
        let m = compute(Decimal::from(1000), &flat, &[]);
        assert_eq!(m.sharpe, Decimal::ZERO); // zero stddev guarded
        assert_eq!(m.max_drawdown_pct, Decimal::ZERO);
    }
}
```

- [ ] **Step 2: Run — verify it fails**

Run: `cargo test -p backtester`
Expected: FAIL to compile — `metrics` not wired into `main.rs`.

- [ ] **Step 3: Wire the module into `main.rs`**

Add below `mod engine;`:

```rust
mod metrics;
```

- [ ] **Step 4: Run — verify it passes**

Run: `cargo test -p backtester`
Expected: `26 passed` (22 prior + 4 from `metrics.rs`).

- [ ] **Step 5: Write the failing test for `report.rs`**

Create `tools/backtester/src/report.rs`:

```rust
//! The backtest's output: metrics + equity curve + trade log, serialized to
//! JSON. Assembled from `engine::BacktestOutput` + `metrics::compute` —
//! this module owns only the `Report` struct and its `to_json` writer.

use rust_decimal::Decimal;
use serde::Serialize;
use spec_engine::HaltReason;

use crate::engine::{BacktestOutput, EquityPoint};
use crate::metrics::{self, Metrics};
use crate::portfolio::{SimPosition, Trade};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub spec_id: String,
    pub starting_capital: Decimal,
    pub final_equity: Decimal,
    pub metrics: Metrics,
    pub equity_curve: Vec<EquityPoint>,
    pub trades: Vec<Trade>,
    pub open_position: Option<SimPosition>,
    pub halted: Option<HaltReason>,
}

impl Report {
    pub fn from_output(spec_id: &str, starting_capital: Decimal, output: BacktestOutput) -> Self {
        let final_equity = output
            .equity_curve
            .last()
            .map(|p| p.equity)
            .unwrap_or(starting_capital);
        let metrics = metrics::compute(starting_capital, &output.equity_curve, &output.trades);
        Self {
            spec_id: spec_id.to_string(),
            starting_capital,
            final_equity,
            metrics,
            equity_curve: output.equity_curve,
            trades: output.trades,
            open_position: output.open_position,
            halted: output.halted,
        }
    }

    /// Serialize to pretty JSON. `serde_json::to_string_pretty` on this
    /// `Serialize`-derived, all-Decimal/String/Vec struct cannot fail in
    /// practice (no non-string map keys, no floats) — the signature stays
    /// `Result` rather than panicking, matching
    /// `contracts::spec::parse_and_validate`'s never-panic convention.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_output_computes_final_equity_and_metrics_and_serializes_to_json() {
        let output = BacktestOutput {
            equity_curve: vec![
                EquityPoint { ts_ns: 0, equity: Decimal::from(1000) },
                EquityPoint { ts_ns: 1, equity: Decimal::from(1100) },
            ],
            trades: vec![],
            open_position: None,
            halted: None,
        };

        let report = Report::from_output("test-spec", Decimal::from(1000), output);

        assert_eq!(report.spec_id, "test-spec");
        assert_eq!(report.starting_capital, Decimal::from(1000));
        assert_eq!(report.final_equity, Decimal::from(1100));
        assert_eq!(report.metrics.total_return_pct, Decimal::from(10));
        assert_eq!(report.halted, None);

        let json = report.to_json().unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["spec_id"], "test-spec");
        assert_eq!(value["metrics"]["total_return_pct"], "10");
    }

    #[test]
    fn from_output_defaults_final_equity_to_starting_capital_on_an_empty_curve() {
        let output = BacktestOutput {
            equity_curve: vec![],
            trades: vec![],
            open_position: None,
            halted: None,
        };
        let report = Report::from_output("empty", Decimal::from(500), output);
        assert_eq!(report.final_equity, Decimal::from(500));
    }
}
```

- [ ] **Step 6: Run — verify it fails**

Run: `cargo test -p backtester`
Expected: FAIL to compile — `report` not wired into `main.rs`.

- [ ] **Step 7: Wire the module into `main.rs`**

Add below `mod metrics;`:

```rust
mod report;
```

- [ ] **Step 8: Run — verify it passes**

Run: `cargo test -p backtester`
Expected: `28 passed` (26 prior + 2 from `report.rs`).

- [ ] **Step 9: Lint**

Run: `cargo fmt --all --check && cargo clippy -p backtester --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 10: Commit**

```bash
git add tools/backtester/src/metrics.rs tools/backtester/src/report.rs tools/backtester/src/main.rs
git commit -m "feat(backtester): metrics (return/CAGR/Sharpe/drawdown/win-rate) + JSON Report"
```

---

## Task 7: `main.rs` — CLI wiring + golden + determinism tests

**Files:**
- Modify: `tools/backtester/src/main.rs` (replace the module-stub body with the full CLI)

**Interfaces:**
- Consumes: every module from Tasks 1–6 (`bars`, `timeframe`, `portfolio`, `fills`, `engine`, `metrics`, `report`); `contracts::spec::{parse_and_validate, Universe}`; `spec_engine::Interpreter`; `clap::Parser`.
- Produces: the `backtester` binary — `--spec <path.json> --bars <path.ndjson> --capital <decimal> [--fee-bps <n>] [--slippage-bps <n>] [--out <report.json>]`.

- [ ] **Step 1: Write the failing test — replace `main.rs` with the full CLI + golden/determinism tests**

Replace `tools/backtester/src/main.rs` entirely:

```rust
//! CLI over spec-engine, driven over historical bars. Same interpreter as
//! live — that is the point. Phase 3, Slice J.

mod bars;
mod engine;
mod fills;
mod metrics;
mod portfolio;
mod report;
mod timeframe;

use std::path::PathBuf;

use clap::Parser;
use contracts::spec::Universe;
use rust_decimal::Decimal;

use crate::bars::{BarSource, NdjsonBarSource};

/// Drives `spec_engine::Interpreter` over historical bars, offline —
/// simulates fills/portfolio/equity for a strategy spec and writes a JSON
/// report. Never touches the broker order path.
#[derive(Parser, Debug)]
#[command(name = "backtester")]
struct Cli {
    /// Path to a validated strategy spec JSON file.
    #[arg(long)]
    spec: PathBuf,
    /// Path to an NDJSON file of 1m bars (one JSON object per line).
    #[arg(long)]
    bars: PathBuf,
    /// Starting capital, e.g. `100000`.
    #[arg(long)]
    capital: Decimal,
    /// Fee, in basis points of fill notional, charged on every fill.
    #[arg(long, default_value = "0")]
    fee_bps: Decimal,
    /// Slippage, in basis points, applied adversely to every fill.
    #[arg(long, default_value = "0")]
    slippage_bps: Decimal,
    /// Where to write the JSON report; stdout if omitted.
    #[arg(long)]
    out: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let spec_json = std::fs::read_to_string(&cli.spec)
        .map_err(|e| anyhow::anyhow!("reading spec {}: {e}", cli.spec.display()))?;
    let spec = contracts::spec::parse_and_validate(&spec_json)
        .map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;
    let mut interpreter = spec_engine::Interpreter::new(&spec)
        .map_err(|e| anyhow::anyhow!("invalid spec (engine): {e}"))?;

    let symbol = resolve_single_symbol(&spec.universe)?;

    let source = NdjsonBarSource::new(&cli.bars);
    let raw_bars = source
        .bars()
        .map_err(|e| anyhow::anyhow!("reading bars {}: {e}", cli.bars.display()))?;
    let rolled = timeframe::roll_up(&raw_bars, spec.schedule.timeframe);

    let config = fills::FillConfig {
        fee_bps: cli.fee_bps,
        slippage_bps: cli.slippage_bps,
    };
    let output = engine::run(&mut interpreter, &spec, &symbol, &rolled, cli.capital, &config);
    let report = report::Report::from_output(&spec.id, cli.capital, output);
    let json = report
        .to_json()
        .map_err(|e| anyhow::anyhow!("serializing report: {e}"))?;

    match cli.out {
        Some(path) => std::fs::write(&path, json)
            .map_err(|e| anyhow::anyhow!("writing report {}: {e}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}

/// v1 backtests are single-symbol (plan assumption #7): a `Universe::Static`
/// with exactly one symbol. `Universe::Screen` resolution and multi-symbol
/// runs are out of scope.
fn resolve_single_symbol(universe: &Universe) -> anyhow::Result<String> {
    match universe {
        Universe::Static(u) if u.symbols.len() == 1 => Ok(u.symbols[0].clone()),
        Universe::Static(_) => anyhow::bail!(
            "backtester v1 supports exactly one symbol per run (multi-symbol is out of scope)"
        ),
        Universe::Screen(_) => anyhow::bail!(
            "backtester v1 does not resolve Universe::Screen — pass a Universe::Static spec"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule,
        Signal as SpecSignal, Sizing, SpecAssetClass, StrategySpec, Timeframe, UniverseStatic,
    };

    /// SmaCross(1,2), 5% stop, FixedFraction 25%, D1 — built directly
    /// against `contracts::spec` (spec-engine's own private test helper of
    /// the same shape isn't exported).
    fn golden_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "backtester-golden".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![SpecSignal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 1,
                slow: 2,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 5.0,
                take_profit_pct: None,
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.0,
                daily_loss_kill_pct: 50.0,
                max_drawdown_kill_pct: 50.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    // 6 flat daily bars (open=high=low=close), closes 10,10,12,11.4,13,20 —
    // the SAME close sequence as spec-engine's own
    // `golden_intent_sequence_over_a_fixed_bar_fixture` test, for
    // decision-parity confidence, with real OHLC so the fill model has
    // valid prices. ts_ns values are `i * 86_400_000_000_000` (day-spaced),
    // written as literals since D1 bucket width equals exactly one day, so
    // `timeframe::roll_up` is a byte-for-byte no-op on this fixture (each
    // bar lands alone in its own bucket).
    const GOLDEN_BARS_NDJSON: &str = concat!(
        "{\"ts_ns\":0,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"12.0\",\"high\":\"12.0\",\"low\":\"12.0\",\"close\":\"12.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"11.4\",\"high\":\"11.4\",\"low\":\"11.4\",\"close\":\"11.4\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":345600000000000,\"open\":\"13.0\",\"high\":\"13.0\",\"low\":\"13.0\",\"close\":\"13.0\",\"volume\":\"0\"}\n",
        "{\"ts_ns\":432000000000000,\"open\":\"20.0\",\"high\":\"20.0\",\"low\":\"20.0\",\"close\":\"20.0\",\"volume\":\"0\"}\n",
    );

    /// Runs the same pipeline `main()` does (parse spec, parse bars, roll
    /// up, run, build report) without touching the filesystem or CLI
    /// argument parsing — exercises every module from Tasks 1–6 together.
    fn run_golden() -> report::Report {
        let spec = golden_spec();
        let mut interpreter = spec_engine::Interpreter::new(&spec).unwrap();
        let symbol = resolve_single_symbol(&spec.universe).unwrap();
        let raw_bars = bars::parse_ndjson(GOLDEN_BARS_NDJSON.as_bytes()).unwrap();
        let rolled = timeframe::roll_up(&raw_bars, spec.schedule.timeframe);
        let config = fills::FillConfig {
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        };
        let output = engine::run(
            &mut interpreter,
            &spec,
            &symbol,
            &rolled,
            Decimal::from(100_000),
            &config,
        );
        report::Report::from_output(&spec.id, Decimal::from(100_000), output)
    }

    // b1=10: fast=10,slow=None -> [] (warmup)
    // b2=10: fast=10,slow=10, not above -> []
    // b3=12: fast=12,slow=11, cross above -> Enter queued
    // b4=11.4: Enter fills at open=11.4 (qty=trunc(25000/11.4)=2192); that
    //          same bar's close(11.4) hits the INTERPRETER's own 5% stop off
    //          its internal entry=12 (level=11.4) -> Exit(StopLoss) queued
    // b5=13: Exit fills at open=13 — our recomputed level is off OUR fill
    //        price 11.4 (plan assumption #3: 11.4*0.95=10.83), not the
    //        interpreter's internal 11.4; this bar is flat, so the fill
    //        lands at 13 either way; pnl=(13-11.4)*2192=3507.2; interpreter
    //        re-enters (cross above again) -> Enter queued
    // b6=20: Enter fills at open=20 (qty=trunc(0.25*103507.2/20)=1293);
    //        still holding at end of data -> open_position, not force-closed
    #[test]
    fn golden_report_over_a_fixed_bar_fixture_is_hand_verified() {
        let report = run_golden();
        let day_ns = 86_400_000_000_000i64;

        let expected_curve = vec![
            engine::EquityPoint { ts_ns: 0, equity: Decimal::from(100_000) },
            engine::EquityPoint { ts_ns: day_ns, equity: Decimal::from(100_000) },
            engine::EquityPoint { ts_ns: 2 * day_ns, equity: Decimal::from(100_000) },
            engine::EquityPoint { ts_ns: 3 * day_ns, equity: Decimal::from(100_000) },
            engine::EquityPoint { ts_ns: 4 * day_ns, equity: Decimal::new(1_035_072, 1) },
            engine::EquityPoint { ts_ns: 5 * day_ns, equity: Decimal::new(1_035_072, 1) },
        ];
        assert_eq!(report.equity_curve, expected_curve);

        assert_eq!(report.trades.len(), 1);
        let trade = &report.trades[0];
        assert_eq!(trade.entry_ts_ns, 3 * day_ns);
        assert_eq!(trade.entry_price, Decimal::new(114, 1));
        assert_eq!(trade.exit_ts_ns, 4 * day_ns);
        assert_eq!(trade.exit_price, Decimal::from(13));
        assert_eq!(trade.qty, Decimal::from(2192));
        assert_eq!(trade.pnl, Decimal::new(35_072, 1));
        assert_eq!(trade.reason, spec_engine::ExitReason::StopLoss);

        let open = report
            .open_position
            .as_ref()
            .expect("a position should still be open at end of data");
        assert_eq!(open.qty, Decimal::from(1293));
        assert_eq!(open.avg_price, Decimal::from(20));
        assert_eq!(open.entry_ts_ns, 5 * day_ns);

        assert_eq!(report.halted, None);
        assert_eq!(report.final_equity, Decimal::new(1_035_072, 1));
        assert_eq!(report.metrics.total_return_pct, Decimal::new(35_072, 4)); // 3.5072%
        assert_eq!(report.metrics.max_drawdown_pct, Decimal::ZERO);
        assert_eq!(report.metrics.num_trades, 1);
        assert_eq!(report.metrics.win_rate_pct, Decimal::from(100));
        assert_eq!(report.metrics.avg_win, Decimal::new(35_072, 1));
        assert_eq!(report.metrics.avg_loss, Decimal::ZERO);
        // cagr/sharpe involve `checked_powd`/`sqrt` and are precisely
        // covered by metrics.rs's own known-value tests (Task 6); here we
        // only sanity-check a finite, correctly-signed result rather than
        // re-deriving the irrational exact value.
        assert!(report.metrics.cagr_pct > Decimal::ZERO);
    }

    #[test]
    fn running_the_same_backtest_twice_yields_byte_identical_json() {
        let json_a = run_golden().to_json().unwrap();
        let json_b = run_golden().to_json().unwrap();
        assert_eq!(json_a, json_b);
    }

    #[test]
    fn resolve_single_symbol_rejects_multi_symbol_and_screen_universes() {
        let mut spec = golden_spec();
        if let Universe::Static(u) = &mut spec.universe {
            u.symbols.push("MSFT.US".to_string());
        }
        assert!(resolve_single_symbol(&spec.universe).is_err());

        let screen_universe = Universe::Screen(contracts::spec::UniverseScreen {
            asset_class: SpecAssetClass::UsEquity,
            screen: contracts::spec::Screen {
                min_adv_usd: None,
                min_price: None,
                max_symbols: None,
            },
        });
        assert!(resolve_single_symbol(&screen_universe).is_err());
    }
}
```

- [ ] **Step 2: Run — verify it fails**

Run: `cargo test -p backtester`
Expected: FAIL to compile — this is `main.rs`'s first real use of `clap::Parser`/the full pipeline
wiring; confirm the failure is a straightforward compile error, not a pre-existing pass.

- [ ] **Step 3: Run — verify it passes**

Run: `cargo test -p backtester`
Expected: `31 passed` (28 prior + 3 from `main.rs`).

- [ ] **Step 4: Manual smoke of the actual binary** (the automated tests above already exercise the
  full in-process pipeline; this step proves the CLI's file I/O and argument parsing work too)

```bash
mkdir -p /tmp/backtester-smoke
cat > /tmp/backtester-smoke/spec.json <<'EOF'
{"spec_version":"0.1","id":"smoke","universe":{"asset_class":"us_equity","symbols":["AAPL.US"]},"data":["bars_1m"],"signals":[{"type":"sma_cross","id":"fast_slow","fast":1,"slow":2}],"entry":{"rule":"all_signals","order_type":"market"},"exit":{"stop_loss_pct":5.0},"sizing":{"method":"fixed_fraction","position_pct":25.0},"risk":{"max_positions":5,"max_gross_exposure":1.0,"daily_loss_kill_pct":50.0,"max_drawdown_kill_pct":50.0},"schedule":{"evaluate":"on_bar_close","timeframe":"1d"}}
EOF
cat > /tmp/backtester-smoke/bars.ndjson <<'EOF'
{"ts_ns":0,"open":"10.0","high":"10.0","low":"10.0","close":"10.0","volume":"0"}
{"ts_ns":86400000000000,"open":"10.0","high":"10.0","low":"10.0","close":"10.0","volume":"0"}
{"ts_ns":172800000000000,"open":"12.0","high":"12.0","low":"12.0","close":"12.0","volume":"0"}
EOF
cargo run -p backtester -- --spec /tmp/backtester-smoke/spec.json --bars /tmp/backtester-smoke/bars.ndjson --capital 100000
```

Expected: exit code 0, a JSON report printed to stdout containing `"spec_id": "smoke"` and a `metrics`
object.

- [ ] **Step 5: Lint**

Run: `cargo fmt --all --check && cargo clippy -p backtester --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Full workspace check** (this crate now pulls in every dependency touched across all 7
  tasks — confirm nothing else in the workspace regressed)

Run: `cargo test --workspace`
Expected: all crates' existing tests still pass, plus `backtester`'s 31.

- [ ] **Step 7: Commit**

```bash
git add tools/backtester/src/main.rs
git commit -m "feat(backtester): CLI wiring + golden fixture + determinism test — end to end"
```

---

## Self-Review

**Spec coverage** (design doc §Architecture & data flow, §Fill model, §Portfolio, §Metrics, §CLI &
output, §Testing, §Out of scope):

- Module layout matches the design doc's file structure exactly: `bars.rs`, `timeframe.rs`,
  `portfolio.rs`, `fills.rs`, `engine.rs`, `metrics.rs`, `report.rs`, `main.rs` — one task each
  (Tasks 1–7, with metrics+report combined into Task 6 since `report::Report` is a thin wrapper over
  `metrics::compute`'s output with no independent formula logic of its own to TDD separately).
- "Same interpreter as live": every task calls `spec_engine::Interpreter::new`/`on_bar` directly
  (Task 5, Task 7); no task reimplements indicator/signal/exit/risk logic — `fills.rs`'s level
  recompute is fill-price-execution logic, not interpretation logic (assumption #3 explains the
  distinction explicitly).
- Determinism: no wall-clock/RNG/file-scan-order dependency anywhere — `bars.rs` reads a file
  line-by-line in order, `timeframe.rs`/`engine.rs`/`metrics.rs` are pure functions of their inputs;
  Task 7's `running_the_same_backtest_twice_yields_byte_identical_json` is the direct proof.
  No look-ahead: `engine::run`'s queue-then-resolve-next-bar structure (Task 5) is the single place
  intents become fills, and it always resolves against `bars[i+1]`, never `bars[i]`.
  Money is never a float: every price/size/cash/equity/metric field across all 7 tasks is
  `rust_decimal::Decimal`; the only `f64` values touched are `contracts::spec::Exit`'s stored pcts,
  converted to `Decimal` at the point of use in `fills::level_below`/`level_above` (Task 4), matching
  spec-engine's own `f64_to_decimal` boundary pattern.
- Fill model (design doc's exact rules): next-bar-open entry with favorable slippage (Task 4,
  `resolve_enter`); Exit(Signal|TimeStop) at open (Task 4); stop/trailing gap-vs-intrabar-vs-open with
  `<=`/`>=` in the documented direction (Task 4's `resolve_sell_level`/`resolve_take_profit_level`,
  tested for all three branches); take_profit symmetric (Task 4, dedicated test); fees on notional at
  every fill (Task 3's `apply_fill` fee handling + Task 4's `fee()`); sizing `qty = target_fraction *
  equity / fill_price`, truncated, skip on non-positive qty or insufficient cash (Task 4).
- Portfolio: cash/qty/pnl math, day_start/peak tracking, `Trade` emission on close — all Task 3, with
  `pnl` defined precisely as net of both entry and exit fees (a design-doc gap this plan resolves
  explicitly rather than leaving ambiguous).
- Metrics: all eight fields (`total_return`, `CAGR`, `Sharpe`, `max_drawdown`, `num_trades`,
  `win_rate`, `avg_win`, `avg_loss`) implemented with the exact formulas the design doc names
  (population stddev for Sharpe, peak-to-trough for drawdown), every one div-by-zero-guarded (Task 6's
  `degenerate_inputs_return_zero_never_panic` test).
- CLI & output: `--spec/--bars/--capital/--fee-bps/--slippage-bps/--out`, defaults `fee_bps=0`/
  `slippage_bps=0`, `parse_and_validate` + `Interpreter::new` surfaced as CLI errors, JSON to `--out`
  or stdout — all Task 7, matching the design doc's CLI signature verbatim.
- Testing: unit tests for `roll_up` (1m→5m + partial bucket, Task 2), fills (all three exit-level
  branches + take-profit symmetry + slippage/fee, Task 4), portfolio (cash/qty/pnl + day/peak/trailing,
  Task 3), each metric (Task 6); a byte-stable golden test + a same-inputs-twice determinism test
  (Task 7); no live smoke (correctly absent — this is an offline tool).
- Out-of-scope items (Timescale `BarSource`, short-selling, margin/leverage, multi-symbol
  cross-position effects, parameter sweeps, portfolio rebalancing) are correctly absent from every
  task — nothing here builds a second `BarSource` impl, allows negative `qty`, or accepts more than one
  symbol (`main.rs`'s `resolve_single_symbol` actively rejects multi-symbol/`Universe::Screen`).

**Placeholder scan:** every code block in every task is complete, runnable Rust — no `TODO`, no
"handle edge cases", no "similar to Task N" elisions. The `resolve_sell_level`/`resolve_take_profit_level`
"never crossed" branch reads like a stub (`else { bar.open }`) but is a documented, tested, intentional
defensive fallback (Task 4's own comment and its dedicated
`resolve_exit_stop_loss_never_crossed_falls_back_to_open` test), not an unfinished path.

**Type/signature consistency across tasks:**
- `spec_engine::Bar { open, high, low, close, volume, ts_ns }` — used identically (no parallel bar
  type) from Task 1's `bars::parse_ndjson` through Task 2's `timeframe::roll_up`, Task 5's `engine::run`,
  and Task 7's fixtures.
- `spec_engine::{EvalCtx, Intent, Position, ExitReason, HaltReason, Interpreter}` — Task 5 constructs
  `EvalCtx`/`Position` with exactly the field names from `crates/spec-engine/src/lib.rs`, matches on
  `Intent::{Enter, Exit, Halt}` with the exact variant shapes from the same file, and calls
  `Interpreter::new(&StrategySpec) -> Result<Self, EngineError>` / `on_bar(&mut self, symbol: &str, bar:
  &Bar, ctx: &EvalCtx) -> Vec<Intent>` with the real signatures from `interpreter.rs` — no renamed or
  reordered field anywhere.
- `contracts::spec::{StrategySpec, Exit, Universe, Timeframe, parse_and_validate}` — Task 4 reads
  `Exit`'s three pct fields by their real names (`stop_loss_pct`, `take_profit_pct`,
  `trailing_stop_pct`), Task 7 constructs a full `StrategySpec` literal matching every field in
  `crates/contracts/src/spec.rs` (including the easy-to-miss `venue_deviation_max_bps`/
  `limit_offset_bps` optional fields), and calls `parse_and_validate` only at the CLI boundary
  (Task 7's `main`), never in a test (tests build typed specs directly, matching spec-engine's own test
  convention).
- `portfolio::Fill` (Task 3) — constructed only by `fills::resolve_enter`/`resolve_exit` (Task 4) and
  consumed only by `Portfolio::apply_fill` (Task 3) and `engine::run` (Task 5, which matches on the
  `Fill` variants indirectly via `apply_fill`'s return); no task adds a fourth variant or renames a
  field between definition and use.
- `portfolio::{Trade, SimPosition}` — defined once (Task 3) with `serde::Serialize` already derived
  (needed later by Task 6's `Report`), used unmodified by `engine::BacktestOutput` (Task 5),
  `metrics::compute` (Task 6, reads `Trade.pnl`), and `report::Report` (Task 6) — no task introduces a
  second position/trade shape.
- `engine::{EquityPoint, BacktestOutput}` — `EquityPoint` defined in Task 5 (not `report.rs`, despite
  the design doc listing it there) specifically so Task 5's own tests can assert on it without a
  forward reference to Task 6; Task 6's `Report`/`metrics::compute` both import `engine::EquityPoint`
  rather than redefining it.
- `fills::FillConfig { fee_bps, slippage_bps }` — defined once (Task 4), constructed identically by
  every caller: Task 4's own tests, Task 5's `engine::run` signature, and Task 7's `Cli`→`main`.
- Cargo dependency graph: `backtester` depends on `spec-engine`, `contracts`, `marketdata`,
  `rust_decimal` (`maths` feature, needed by Task 6's `sqrt`/`checked_powd`), `serde`, `serde_json`,
  `thiserror`, `anyhow`, `clap` (Task 1) — every one of these is actually imported by name in at least
  one later task's code, and nothing imported later (e.g. `MathematicalOps` in Task 6) is missing from
  Task 1's `Cargo.toml`.

