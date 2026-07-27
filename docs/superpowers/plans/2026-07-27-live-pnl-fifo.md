# Live P&L via FIFO Lot Attribution — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Compute real realized P&L per strategy with a pure FIFO lot engine (P&L accrues to whoever OPENED the lot), wire it into `GET /leaderboard`, restore the P&L weight, and rename `entry_cash_flow → realized_pnl` end to end. No order-path/OMS-write/proto change.

**Architecture:** A new pure `leaderboard::fifo` module matches closing fills to opening lots FIFO per instrument and attributes realized P&L to the opening lot's strategy — so broker-generated bracket/OCO close legs (which carry no `strategy_id`) land on the strategy that opened the position. `fetch_metrics` replays each strategy's filled orders through it at query time (no persisted state). Design: `docs/superpowers/specs/2026-07-27-live-pnl-fifo-attribution-design.md`.

**Tech Stack:** Rust (rust_decimal, proptest, sqlx, axum), core-api; web-ui (Dioxus) for the label flip.

## Global Constraints

- **Money is never a float.** `rust_decimal::Decimal` in the engine and on the wire. f64 appears ONLY in the composite's min-max normalization (a ranking weight, never a rendered money value) — unchanged from SP1.
- **No model-stated numbers.** Ranking uses backtest metrics + computed realized P&L only. LLM `confidence` never read.
- **No order-path / OMS-write / proto / fixture change.** Read-time computation over existing tables. `oms_orders`/`order_submissions` schemas untouched.
- **Determinism.** The engine is a pure function; same fills → same P&L. Sort fills by `(ts_ns, order_id)` for a reproducible order.
- **Verify with `cargo test --workspace` and CHECK THE EXIT CODE** (a "test result" grep masks compile failures; `cargo check` skips `#[cfg(test)]`). `cargo fmt --all --check` + `cargo clippy --workspace --all-targets -- -D warnings` clean at every commit. web-ui must also stay green for `wasm32-unknown-unknown` (Task 3).
- **Stage only changed files** (NEVER `git add -A`). Conventional commits, attribution disabled. Branch: `live-pnl-fifo` (current).

---

### Task 1: Pure FIFO engine `leaderboard::fifo` (+ proptests)

A pure, DB-free module that turns filled orders into realized P&L per strategy. This is a money function → proptest it like the risk engine.

**Files:**
- Create: `services/core-api/src/leaderboard/fifo.rs`
- Modify: `services/core-api/src/leaderboard.rs` (add `mod fifo;` near the top; Rust 2018 allows `leaderboard.rs` + `leaderboard/fifo.rs`)
- Modify: `services/core-api/Cargo.toml` (add `proptest` to `[dev-dependencies]` if not already present — check first; the risk engine uses it, so it's likely a workspace dep already)

**Interfaces:**
- Produces: `fifo::{Fill, Side, realized_pnl_by_strategy}`.
  - `pub enum Side { Buy, Sell }`
  - `pub struct Fill { pub ts_ns: i64, pub order_id: String, pub instrument_id: String, pub side: Side, pub qty: Decimal, pub price: Decimal, pub strategy_id: Option<String> }`
  - `pub fn realized_pnl_by_strategy(fills: &[Fill]) -> std::collections::BTreeMap<String, Decimal>`

- [ ] **Step 1: Write failing example tests** in `services/core-api/src/leaderboard/fifo.rs` (write the module skeleton + tests first; tests fail to compile until Step 3):

```rust
//! Pure FIFO lot-attribution engine for realized P&L. Realized P&L accrues to
//! whoever OPENED a lot, not whoever closed it — so a broker-generated bracket/
//! OCO close leg (which carries no strategy_id) FIFO-matches the opening lot and
//! the P&L lands on the strategy that opened the position. Money is Decimal.
//! Deterministic: fills are sorted by (ts_ns, order_id) before processing.

use std::collections::BTreeMap;
use std::collections::VecDeque;

use rust_decimal::Decimal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    pub ts_ns: i64,
    pub order_id: String,
    pub instrument_id: String,
    pub side: Side,
    pub qty: Decimal,
    pub price: Decimal,
    pub strategy_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Decimal { s.parse().unwrap() }

    fn fill(ts: i64, id: &str, inst: &str, side: Side, qty: &str, px: &str, strat: Option<&str>) -> Fill {
        Fill { ts_ns: ts, order_id: id.into(), instrument_id: inst.into(), side,
                qty: dec(qty), price: dec(px), strategy_id: strat.map(|s| s.into()) }
    }

    #[test]
    fn long_win_attributes_to_opener() {
        // buy 1@100 (strat a), sell 1@120 (untagged close leg) -> +20 to a
        let fills = vec![
            fill(1, "o1", "BTC-USD.X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "BTC-USD.X", Side::Sell, "1", "120", None),
        ];
        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(pnl.get("a"), Some(&dec("20")));
    }

    #[test]
    fn short_win() {
        // sell 1@100 (strat s), buy 1@90 (close) -> +10 to s
        let fills = vec![
            fill(1, "o1", "X", Side::Sell, "1", "100", Some("s")),
            fill(2, "o2", "X", Side::Buy, "1", "90", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).get("s"), Some(&dec("10")));
    }

    #[test]
    fn open_and_close_same_price_is_zero() {
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "X", Side::Sell, "1", "100", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).get("a"), Some(&dec("0")));
    }

    #[test]
    fn partial_close_realizes_matched_only() {
        // buy 3@100, sell 1@110 -> +10; two lots still open (no more realized)
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "3", "100", Some("a")),
            fill(2, "o2", "X", Side::Sell, "1", "110", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).get("a"), Some(&dec("10")));
    }

    #[test]
    fn fifo_matches_oldest_lot_first() {
        // buy 1@100, buy 1@110, sell 1@130 -> matches the 100 lot -> +30
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "1", "100", Some("a")),
            fill(2, "o2", "X", Side::Buy, "1", "110", Some("a")),
            fill(3, "o3", "X", Side::Sell, "1", "130", None),
        ];
        assert_eq!(realized_pnl_by_strategy(&fills).get("a"), Some(&dec("30")));
    }

    #[test]
    fn manual_open_is_unattributed() {
        // no strategy on the opener -> no attribution
        let fills = vec![
            fill(1, "o1", "X", Side::Buy, "1", "100", None),
            fill(2, "o2", "X", Side::Sell, "1", "120", None),
        ];
        assert!(realized_pnl_by_strategy(&fills).is_empty());
    }

    #[test]
    fn two_strategies_two_instruments_are_independent() {
        let fills = vec![
            fill(1, "a1", "BTC", Side::Buy, "1", "100", Some("a")),
            fill(2, "a2", "BTC", Side::Sell, "1", "110", None),
            fill(3, "b1", "ETH", Side::Sell, "2", "50", Some("b")),
            fill(4, "b2", "ETH", Side::Buy, "2", "40", None),
        ];
        let pnl = realized_pnl_by_strategy(&fills);
        assert_eq!(pnl.get("a"), Some(&dec("10")));      // long +10
        assert_eq!(pnl.get("b"), Some(&dec("20")));      // short 2*(50-40)=20
    }
}
```

- [ ] **Step 2: Run → fails to compile** (`realized_pnl_by_strategy` undefined). `cargo test -p core-api fifo`.

- [ ] **Step 3: Implement the engine** in `fifo.rs`:

```rust
struct Lot {
    remaining: Decimal,
    price: Decimal,
    is_long: bool,           // opening buy => long; opening sell => short
    strategy_id: Option<String>,
}

pub fn realized_pnl_by_strategy(fills: &[Fill]) -> BTreeMap<String, Decimal> {
    let mut sorted: Vec<&Fill> = fills.iter().collect();
    sorted.sort_by(|a, b| a.ts_ns.cmp(&b.ts_ns).then(a.order_id.cmp(&b.order_id)));

    let mut pnl: BTreeMap<String, Decimal> = BTreeMap::new();
    // One FIFO lot queue per instrument.
    let mut books: BTreeMap<String, VecDeque<Lot>> = BTreeMap::new();

    for f in sorted {
        let book = books.entry(f.instrument_id.clone()).or_default();
        let fill_is_long = matches!(f.side, Side::Buy); // buy extends/opens long
        let mut remaining = f.qty;

        // Net open direction of the book: all lots in a book share one direction
        // because a flip fully clears the book before opening the other side.
        let book_is_long = book.front().map(|l| l.is_long);

        let reduces = match book_is_long {
            Some(true) => matches!(f.side, Side::Sell),   // long book, a sell reduces
            Some(false) => matches!(f.side, Side::Buy),   // short book, a buy reduces
            None => false,                                 // empty book: this fill opens
        };

        if reduces {
            while remaining > Decimal::ZERO {
                let Some(front) = book.front_mut() else { break };
                let matched = remaining.min(front.remaining);
                // dir: long lot profits when close > open; short lot profits when close < open.
                let dir = if front.is_long { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
                let realized = matched * (f.price - front.price) * dir;
                if let Some(sid) = &front.strategy_id {
                    *pnl.entry(sid.clone()).or_insert(Decimal::ZERO) += realized;
                }
                front.remaining -= matched;
                remaining -= matched;
                if front.remaining <= Decimal::ZERO {
                    book.pop_front();
                }
            }
            // Flip through zero: leftover opens a new lot in the fill's direction,
            // tagged with THIS fill's strategy (the flip is a new opening).
            if remaining > Decimal::ZERO {
                book.push_back(Lot { remaining, price: f.price, is_long: fill_is_long, strategy_id: f.strategy_id.clone() });
            }
        } else {
            // Extends or opens: push a lot tagged with the opener's strategy.
            book.push_back(Lot { remaining, price: f.price, is_long: fill_is_long, strategy_id: f.strategy_id.clone() });
        }
    }
    pnl
}
```

- [ ] **Step 4: Run → the 7 example tests PASS.** `cargo test -p core-api fifo`.

- [ ] **Step 5: Add proptest invariants.** Confirm `proptest` is available (workspace dep — the risk engine uses it; add to core-api `[dev-dependencies]` if missing). Add:
  - **Conservation:** for a randomly-generated fully-closed single-instrument single-strategy sequence (net position returns to 0), the strategy's realized P&L equals the naive signed cash flow `Σ(sell_qty*sell_px) − Σ(buy_qty*buy_px)` (all lots opened + closed by that one strategy). Generate balanced buy/sell sequences that end flat.
  - **Sign:** a single long round-trip (buy q@p1, sell q@p2) yields exactly `q*(p2−p1)`; a single short yields `q*(p1−p2)`.
  - **Determinism:** shuffling input order then re-running yields the identical map (distinct ts make the sort order-independent).
  Keep decimals to a bounded scale in generators (integer prices/qtys) so equality asserts are exact — no rounding noise.

- [ ] **Step 6: Verify + commit.** `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(core-api): FIFO lot-attribution engine for realized P&L`.

---

### Task 2: Wire FIFO into `fetch_metrics` + restore the P&L weight

Replace the entry-legs-only cash-flow aggregate with a fills-replay through the engine, rename `entry_cash_flow → realized_pnl` in core-api, and restore `W_PNL`.

**Files:**
- Modify: `services/core-api/src/leaderboard.rs` (`StrategyMetrics.entry_cash_flow → realized_pnl`; `LeaderboardEntry.entry_cash_flow → realized_pnl`; the `score_cohort` pnl vector + tests; the weights; `fetch_metrics` query + mapping)

**Interfaces:**
- Consumes: `fifo::{Fill, Side, realized_pnl_by_strategy}` (Task 1); `Side`/`Status` proto enums (already imported in leaderboard.rs).
- Produces: `GET /leaderboard` returns `realized_pnl` (decimal string) computed by FIFO; ranking includes it at `W_PNL=0.2`.

- [ ] **Step 1: Rename the field + restore weights.** In `leaderboard.rs`:
  - `StrategyMetrics`: `pub entry_cash_flow: Decimal` → `pub realized_pnl: Decimal`.
  - `LeaderboardEntry`: `pub entry_cash_flow: String` → `pub realized_pnl: String`.
  - Weights: `W_SHARPE = 0.5`, `W_RETURN = 0.3`, `W_PNL = 0.2` (restore; sum 1.0). Update the module doc comment: `realized_pnl` is now real FIFO-attributed realized P&L and DOES contribute to the score.
  - `score_cohort`: the pnl vector reads `m.realized_pnl`; `LeaderboardEntry` construction uses `realized_pnl: m.realized_pnl.to_string()`; remove the "W_PNL=0.0, harmless" comments.
  - Update the `score_cohort` unit tests: rename the field in fixtures; the existing test that asserted "W_PNL=0 means pnl has no say" must be REPLACED with a test asserting pnl now DOES affect ranking (two strategies equal on sharpe/return, the one with higher `realized_pnl` ranks higher).

- [ ] **Step 2: Rewrite `fetch_metrics` to replay fills.** Replace the `entry_cash_flow` cash subquery with: (a) fetch the fills, (b) run the engine, (c) look up each strategy's realized P&L. Keep the backtest-metrics half (strategies + latest promotion report) exactly as-is; only the cash computation changes.

```rust
pub async fn fetch_metrics(pool: &PgPool) -> Result<Vec<StrategyMetrics>, sqlx::Error> {
    // 1. Backtest metrics per strategy — keep the existing strategies + latest-
    //    promotion query, MINUS the old entry_cash_flow cash subquery.

    // 2. Fills for FIFO: every filled order + its opener's strategy_id (LEFT JOIN).
    let fill_rows = sqlx::query(
        "SELECT o.ts_ns AS ts_ns, o.order_id AS order_id, o.instrument_id AS instrument_id, \
                o.side AS side, o.filled_qty AS filled_qty, o.avg_fill_px AS avg_fill_px, \
                sub.strategy_id AS strategy_id \
         FROM oms_orders o \
         LEFT JOIN order_submissions sub ON o.order_id = sub.client_order_id \
         WHERE o.status = $1 AND o.avg_fill_px IS NOT NULL AND o.filled_qty > 0 \
         ORDER BY o.ts_ns, o.order_id",
    )
    .bind(Status::Filled as i16)
    .fetch_all(pool)
    .await?;

    let fills: Vec<fifo::Fill> = fill_rows.iter().filter_map(|r| {
        let side_i: i16 = r.get("side");
        let side = if side_i == Side::Sell as i16 { fifo::Side::Sell }
                   else if side_i == Side::Buy as i16 { fifo::Side::Buy }
                   else { return None }; // ignore Unspecified sides
        Some(fifo::Fill {
            ts_ns: r.get("ts_ns"),
            order_id: r.get("order_id"),
            instrument_id: r.get("instrument_id"),
            side,
            qty: r.get("filled_qty"),
            price: r.get("avg_fill_px"),
            strategy_id: r.get::<Option<String>, _>("strategy_id"),
        })
    }).collect();

    let realized = fifo::realized_pnl_by_strategy(&fills);

    // 3. Build StrategyMetrics: backtest metrics + realized_pnl (0 if absent):
    //    realized_pnl: realized.get(&id).copied().unwrap_or(Decimal::ZERO)
}
```

- [ ] **Step 3: Update the postgres IT** (`services/core-api/tests/leaderboard_db_it.rs`): rename references; add/adjust a case that seeds an OPEN bot order (tagged strategy, via an `order_submissions.strategy_id` row) + a later UNTAGGED closing order in the same instrument (a bracket-leg simulation: an `order_submissions` row with `strategy_id = NULL`, or no `order_submissions` row at all), both `Filled` in `oms_orders`, and asserts `fetch_metrics` attributes the round-trip's realized P&L to the bot's strategy (buy 1@100 + sell 1@120 → +20).

- [ ] **Step 4: Verify + commit.** `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(core-api): rank leaderboard on FIFO-attributed realized P&L`.

---

### Task 3: web-ui label flip + doc corrections

`realized_pnl` is now a real number — flip the leaderboard screen's column from the "not P&L" caveat to "Realized P&L", and correct the now-stale caveats in the SP1 docs.

**Files:**
- Modify: `services/web-ui/src/api.rs` (`LeaderboardEntry.entry_cash_flow → realized_pnl`), `services/web-ui/src/screens/leaderboard.rs` (column header/subtext/tooltip + module doc)
- Modify: `docs/superpowers/specs/2026-07-24-dioxus-ui-leaderboard-design.md`, `docs/superpowers/plans/2026-07-24-leaderboard-backend.md` (correct the "entry-only / not P&L / W_PNL=0" caveats to point at this delivered FIFO design)

**Interfaces:**
- Consumes: the renamed `realized_pnl` JSON field from core-api (Task 2).

- [ ] **Step 1: Rename the web-ui field.** In `services/web-ui/src/api.rs`, `LeaderboardEntry`: `entry_cash_flow: String` → `realized_pnl: String` (the serde field name must match core-api's JSON key `realized_pnl`).

- [ ] **Step 2: Flip the column.** In `services/web-ui/src/screens/leaderboard.rs`: change the header to "Realized P&L", remove the "entry legs only — not P&L" subtext + the tooltip caveat, render `{entry.realized_pnl}` verbatim (still a decimal string — money never a float). Update the module doc comment (currently entry-only/not-P&L) to describe real FIFO-attributed realized P&L. Keep the existing `metric_cell`/`rank_cell` tests green (they don't reference the field name).

- [ ] **Step 3: Correct the SP1 docs.** In the two SP1 doc files, replace the "corrected-post-review: entry-only / not P&L / W_PNL=0" notes with a short note that live realized P&L is now delivered via FIFO lot attribution (`docs/superpowers/specs/2026-07-27-live-pnl-fifo-attribution-design.md`), `W_PNL` restored to 0.2. Brief — a pointer, not a rewrite.

- [ ] **Step 4: Verify.** `cargo test --workspace` EXIT 0; `cargo build -p web-ui --no-default-features --features web --target wasm32-unknown-unknown` EXIT 0 (client still builds for WASM); fmt + clippy clean.

- [ ] **Step 5: Commit.** Commit: `feat(web-ui): leaderboard shows real realized P&L (FIFO); correct SP1 caveats`.

---

## Notes for the executor

- Sequential: Task 1 (engine) → Task 2 (integration + weight) → Task 3 (UI/docs). Review after each. The engine (Task 1) is the money core — its proptests are the primary correctness gate. Whole-branch review at the end (most capable model), then `superpowers:finishing-a-development-branch`.
- This is a read-time computation only — the OMS write path, proto, and all schemas are untouched. Confirm no migration is added.
- After each task: append `Task N: complete (...)` to `.superpowers/sdd/progress.md`.
