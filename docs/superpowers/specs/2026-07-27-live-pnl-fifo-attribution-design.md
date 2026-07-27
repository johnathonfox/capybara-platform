# Live P&L via FIFO Lot Attribution — Design

**Status:** design, pending spec review
**Date:** 2026-07-27
**Scope class:** money-path read computation (leaderboard). Deterministic, no order-path/write change.

## Goal

Make the confidence leaderboard rank on **real realized P&L per strategy**, replacing the SP1 stopgap (`entry_cash_flow`, entry-legs-only, `W_PNL=0`). Attribute closing fills — including broker-generated bracket/OCO child legs that carry no `strategy_id` — to the strategy that OPENED the position, via FIFO lot matching.

## Background — why the stopgap existed

SP1's leaderboard summed signed cash flow of *attributed* fills only, but only OPENING orders carry a `strategy_id` (bot-runtime tags them). Bot positions close via broker-held bracket/OCO child legs that Alpaca generates with its own client_order_ids — they never match an `order_submissions.strategy_id` row. So the sum was entry-legs-only (systematically sign-wrong), and was honestly relabeled `entry_cash_flow` with `W_PNL=0` (ranks on backtest metrics only). This design computes the real number.

## Key insight

**Realized P&L accrues to whoever OPENED a lot, not whoever closed it.** So a closing fill's missing `strategy_id` is irrelevant: when a close FIFO-matches against open lots, the P&L is attributed to each matched lot's *opening* strategy. An untagged bracket-TP closing a bot's long matches the bot's lots → P&L lands on the bot. A manual open creates an untagged lot → its P&L stays unattributed (correctly excluded from the strategy leaderboard).

## Non-negotiable constraints (inherited)

- **Money is never a float.** `rust_decimal::Decimal` throughout the engine and on the wire. No f64 for any money value. (The composite's min-max normalization may use f64 as a ranking weight — never a rendered money value — same as SP1.)
- **No model-stated numbers.** Ranking uses only deterministic backtest metrics + this computed realized P&L. LLM `confidence` never read.
- **No order-path / OMS-write change.** This is a read-time computation. No new proto field, no `oms_orders`/`order_submissions` schema change, no golden fixture touched. The OMS write path is untouched.
- **Determinism.** Same fills → same P&L, always. The engine is a pure function.

## Architecture

### 1. Pure FIFO engine (`services/core-api/src/leaderboard/fifo.rs`, new)

Input — a chronologically-ordered slice of filled orders, each:
```
struct Fill {
    ts_ns: i64,
    instrument_id: String,
    side: Side,            // Buy | Sell (from the proto enum)
    qty: Decimal,          // filled_qty (> 0)
    price: Decimal,        // avg_fill_px (the economically correct realized basis)
    strategy_id: Option<String>, // the OPENER's strategy, from order_submissions; None = manual/unknown
}
```
Output: `fn realized_pnl_by_strategy(fills: &[Fill]) -> BTreeMap<String, Decimal>` (only strategies with non-None attribution appear; unattributed P&L is dropped).

Algorithm — one signed FIFO lot queue **per instrument**:
- Sort fills by `(ts_ns, order_id)` deterministically (ts primary; order_id a stable tiebreak so the result is reproducible).
- For each fill, determine whether it EXTENDS or REDUCES the instrument's net position:
  - Net position starts at 0. A `Buy` is `+qty`, a `Sell` is `−qty`.
  - If the fill has the same sign as the current net position (or net is 0): it EXTENDS → push a lot `{ remaining_qty, price, strategy_id }` (sign = fill direction).
  - If opposite sign: it REDUCES → FIFO-consume the oldest lots. For each `matched = min(fill_remaining, lot.remaining)`:
    - realized P&L for the match = `matched × (fill.price − lot.price) × dir`, where `dir = +1` if the lot is LONG (opening buy) and `−1` if SHORT (opening sell). (Long: profit when close price > open price. Short: profit when close price < open price.)
    - accrue that P&L to `lot.strategy_id` (skip if `None`).
    - decrement both; drop the lot when emptied.
  - If a reducing fill exceeds the open lots (flips the position through zero): consume all existing lots, then the leftover qty OPENS a new lot in the new direction, tagged with THIS fill's `strategy_id` (a flip is a new opening).
- After all fills, open lots simply carry no realized P&L (unrealized is out of scope — realized only).

This is a money function → **property-tested with proptest** (like the risk engine), plus example unit tests:
- open buy 1@100 then sell 1@120 → +20 to the opener; sell price < buy → loss.
- short: sell 1@100 then buy 1@90 → +10.
- open+close at the SAME price → exactly 0.
- partial close: buy 3@100, sell 1@110 → +10, two lots-worth still open.
- scale-in / FIFO order: buy 1@100, buy 1@110, sell 1@130 → +30 (matches the 100 lot first).
- close leg untagged (strategy_id None) still attributes to the opening lot's strategy.
- manual open (None) + close → nothing attributed.
- property: total attributed + unattributed P&L equals the naive signed-cashflow-when-flat for a fully-closed instrument (conservation).

### 2. Leaderboard query change (`services/core-api/src/leaderboard.rs`)

`fetch_metrics` gains the fills for the engine: select filled `oms_orders` (`ts_ns`, `instrument_id`, `side`, `filled_qty`, `avg_fill_px`, `order_id`) `WHERE status = Filled AND avg_fill_px IS NOT NULL`, LEFT JOIN `order_submissions ON oms_orders.order_id = order_submissions.client_order_id` to pull the opener's `strategy_id`. Map rows → `Vec<Fill>`, run `realized_pnl_by_strategy`, and use the per-strategy realized P&L as `realized_pnl` in `StrategyMetrics` (0 when a strategy has no realized P&L). All bind params / enum constants — no interpolation.

### 3. Composite + labeling flip

- Rename `entry_cash_flow` → `realized_pnl` on `StrategyMetrics`, `LeaderboardEntry`, the SQL/mapping, tests, and the web-ui `LeaderboardEntry` + screen.
- Restore the P&L weight: `W_PNL` back to a real value (the original 0.2), renormalize (`W_SHARPE=0.5, W_RETURN=0.3, W_PNL=0.2`). Document the weights as before.
- web-ui leaderboard screen: relabel the column "Realized P&L" (real now), drop the "not P&L / entry-legs-only" caveat subtext/tooltip. Still render as a decimal string verbatim (money never a float).
- Correct the now-stale caveats in the SP1 docs (`docs/superpowers/specs/2026-07-24-dioxus-ui-leaderboard-design.md`, `docs/superpowers/plans/2026-07-24-leaderboard-backend.md`) noting live-P&L is now delivered via FIFO attribution (point to this spec).

## Accuracy notes / scope boundaries (honest)

- **Realized only.** Open positions contribute nothing until closed (no mark-to-market — MTM needs a live price source, out of scope). A strategy holding an open winner shows 0 realized until it closes.
- **Order-level basis.** Each filled order is one lot event at its `avg_fill_px`. Per-execution granularity (`oms_order_events.execution_id`) is not used — order-average price is the correct realized basis and is what `oms_orders` exposes cleanly.
- **Instrument-level ambiguity.** If a MANUAL human trade reduces a bot-owned position in the same instrument, FIFO will match it against the bot's lots (attributing that close to the bot). This is inherent to any instrument-level scheme and is acceptable/rare in the current one-bot-per-instrument model. Documented, not solved here.
- **Query-time replay.** Computed per leaderboard request from order history — no new persisted state, no OMS-write change. Cheap at dev scale; the identical pure engine can move to a write-path accumulator later if scale demands (YAGNI).

## Testing

- `fifo.rs`: proptest invariants (conservation when flat, sign correctness, FIFO ordering) + the example unit tests above.
- `leaderboard.rs`: the existing `score_cohort` tests updated for `realized_pnl` + `W_PNL=0.2`; a postgres IT seeding an open bot order + an untagged closing order in the same instrument, asserting the realized P&L attributes to the bot.
- web-ui: existing screen helper tests updated for the rename.

## Decisions

1. FIFO lot matching; P&L accrues to the opening lot's strategy (solves the untagged-close problem).
2. Pure engine, query-time replay (no OMS-write change, no new table).
3. Order-level basis at `avg_fill_px`; realized-only (no MTM).
4. Restore `W_PNL=0.2`; `entry_cash_flow` → `realized_pnl` end to end.
5. No proto/schema/fixture/order-path change.
