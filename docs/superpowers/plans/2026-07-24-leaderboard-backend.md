# Confidence Leaderboard — Backend Plan (SP1, part 1 of 2)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship the data layer for the confidence leaderboard: attribute filled orders to a strategy (additive `strategy_id`), and add `GET /leaderboard` on core-api ranking strategies on a deterministic backtest + realized-P&L composite. Testable on its own (via curl); the Dioxus screen (part 2) consumes it.

**Architecture:** Two additive changes + one new read endpoint. `OrderRequest` gains an optional `strategy_id`; core-api persists it on the existing submit-time `order_submissions` ledger (NOT on the broker-fed `oms_orders` projection). bot-runtime tags its orders. The leaderboard joins `oms_orders.order_id = order_submissions.client_order_id` (the broker echoes our `client_order_id`, so these are equal) to aggregate realized cash flow per strategy, combines it with each strategy's latest promotion backtest metrics, and ranks by a transparent composite.

**Tech Stack:** Rust (axum, sqlx, rust_decimal, serde), core-api, bot-runtime, `promotion`.

## Global Constraints

- **No model-stated numbers in the ranking.** Rank only on the promotion engine's recomputed `BacktestSummary` (`sharpe`, `total_return_pct`, `max_drawdown_pct`, `num_trades`) + realized cash flow from filled orders. The LLM analyst's `confidence` field is never read.
- **Money is never a float.** `rust_decimal::Decimal` in code, decimal strings on the wire. The P&L aggregate and every rendered metric are `Decimal`.
- **Additive only.** `strategy_id` is a new nullable column on `order_submissions` + a new optional `OrderRequest` field (`#[serde(default)]`). No change to `oms_orders`, no proto/topic/fixture mutated. Manual human orders omit `strategy_id` → NULL; existing behavior unchanged.
- **`strategy_id` is metadata, not an execution input.** It must NOT affect risk evaluation, sizing, brackets, or the order sent to Alpaca — only persistence for attribution. The risk `evaluate` path does not read it.
- **Verify with `cargo test --workspace` and CHECK THE EXIT CODE** (a "test result" grep masks compile failures; `cargo check` skips `#[cfg(test)]`). `cargo fmt --all --check` + `cargo clippy --workspace --all-targets -- -D warnings` clean at every commit.
- **Stage only changed files** (NEVER `git add -A`). Conventional commits, attribution disabled. Branch: `sp1-dioxus-foundation` (current; the spec lives here).

---

### Task 1: `OrderRequest.strategy_id` + persist on `order_submissions` (additive)

`OrderRequest` (`services/core-api/src/risk/request.rs`) gains an optional, wire-settable `strategy_id`. Unlike `is_bracket_child`/`is_emergency` (which use `skip_deserializing` because they're server-only bypass flags), `strategy_id` IS legitimately set by a caller (bot-runtime), so it is `#[serde(default)]` (wire-settable; manual orders omit it → `None`). It is pure metadata — do not thread it into `evaluate`/risk. Persist it on the submit-time ledger `order_submissions` (new nullable column), which is written before the vendor call.

**Files:**
- Modify: `services/core-api/src/risk/request.rs` (add field)
- Create: `services/core-api/migrations/0006_order_strategy.sql` (additive column)
- Modify: `services/core-api/src/submit/db.rs` (record `strategy_id` in the `order_submissions` insert)
- Modify: `services/core-api/src/submit/http.rs` (pass `request.strategy_id` into the submit-ledger write) — locate where `order_submissions` is inserted and thread the value through.
- Test: unit in `request.rs` (deser default); extend the existing `#[ignore]` submit DB-IT if present.

**Interfaces:**
- Produces: `OrderRequest.strategy_id: Option<String>`; `order_submissions.strategy_id` column.

- [ ] **Step 1: Migration.** Create `services/core-api/migrations/0006_order_strategy.sql`:

```sql
-- Attribution: which strategy a bot order belongs to. NULL for manual human
-- orders. Additive; the submit path writes it at intent time. The leaderboard
-- joins oms_orders.order_id = order_submissions.client_order_id to aggregate
-- realized P&L per strategy.
ALTER TABLE order_submissions ADD COLUMN IF NOT EXISTS strategy_id TEXT;
CREATE INDEX IF NOT EXISTS order_submissions_strategy_id_idx
    ON order_submissions (strategy_id);
```

- [ ] **Step 2: Failing test for the field default.** In `services/core-api/src/risk/request.rs` tests:

```rust
#[test]
fn strategy_id_defaults_to_none_and_is_wire_settable() {
    let manual: OrderRequest = serde_json::from_str(
        r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market"}"#,
    ).unwrap();
    assert_eq!(manual.strategy_id, None);
    let bot: OrderRequest = serde_json::from_str(
        r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market","strategy_id":"btc-reversion-v1"}"#,
    ).unwrap();
    assert_eq!(bot.strategy_id.as_deref(), Some("btc-reversion-v1"));
}
```

- [ ] **Step 3: Run → fails to compile** (field missing). Add to `OrderRequest`, after `time_in_force` and before the `skip_deserializing` flags:

```rust
    /// Attribution: the strategy that produced this order (bot-runtime sets it
    /// to its configured id; manual orders omit it). Wire-settable metadata —
    /// it is persisted for the leaderboard's realized-P&L attribution and MUST
    /// NOT influence risk evaluation, sizing, or the order sent to the broker.
    #[serde(default)]
    pub strategy_id: Option<String>,
```

  Then fix any struct-literal construction sites (search `OrderRequest {` across the crate — test literals and any server-constructed values; add `strategy_id: None`). Run the test → PASS.

- [ ] **Step 4: Persist it.** In `services/core-api/src/submit/db.rs`, extend the `order_submissions` INSERT (currently `(client_order_id, instrument_id, side, request, status, ts_submitted)`) to also write `strategy_id`. Add a `strategy_id: Option<&str>` param to the insert fn and bind it (the `request` JSONB also carries it, but the dedicated column is what the leaderboard joins on). Update the caller in `submit/http.rs` to pass `request.strategy_id.as_deref()`.

- [ ] **Step 5:** If a `#[ignore]` submit DB-IT exists (search `services/core-api/tests` for the submit ledger IT), extend it to assert a bot order persists `strategy_id` and a manual order stores NULL. If none exists, add a minimal `#[ignore]` IT mirroring the repo's DB-IT pattern.

- [ ] **Step 6: Verify + commit.** `cargo test --workspace` EXIT 0; fmt + clippy clean. Stage touched files explicitly. Commit: `feat(core-api): attribute orders to a strategy_id on the submit ledger`.

- [ ] **Step 7: SECURITY REVIEW** (order-path change): confirm `strategy_id` does not reach `evaluate`/risk, cannot bypass any gate, and is a bind param everywhere (no string interpolation into SQL, incl. Task 3).

---

### Task 2: bot-runtime tags its orders with `strategy_id`

bot-runtime has `config.strategy_id` (from `STRATEGY_ID`). Its `HttpCoreApiClient::submit_order(&serde_json::Value)` posts the order body. Add `strategy_id` to that body so bot orders are attributed.

**Files:**
- Modify: `services/bot-runtime/src/sink.rs` (where the order `serde_json::Value` body is built for `submit_order`) — inject `strategy_id` from the sink's configured id.
- Modify: the `HttpOrderSink` construction site (main/lib) — thread `config.strategy_id` in.
- Test: unit asserting the built body includes `strategy_id`.

**Interfaces:**
- Consumes: `OrderRequest.strategy_id` (Task 1); `bot_runtime::config.strategy_id`.

- [ ] **Step 1: Failing test.** In `sink.rs` tests, construct the sink with a known `strategy_id`, submit an open action, assert the captured body (via the existing `RecordingSink`/dry-run seam or a mock `CoreApiClient`) contains `"strategy_id":"<id>"`. Follow the file's existing test style for building an `OrderAction` → body.

- [ ] **Step 2: Run → fails.** Thread `strategy_id: String` into `HttpOrderSink` (constructor + field) and, in the fn that builds the submit `serde_json::Value`, add `"strategy_id": self.strategy_id` (omit when empty). core-api-generated close/bracket bodies are unaffected. Run → PASS.

- [ ] **Step 3:** Wire `config.strategy_id` into the sink at its construction site. If empty (health-only/misconfig), omit the field rather than send an empty string.

- [ ] **Step 4: Verify + commit.** `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(bot-runtime): tag submitted orders with the strategy_id`.

---

### Task 3: `GET /leaderboard` — deterministic composite ranking

New protected read endpoint. For each strategy: latest promotion report's `BacktestSummary` (`sharpe`, `total_return_pct`, `max_drawdown_pct`, `num_trades`) + realized net cash flow from its filled orders, ranked by a transparent weighted composite. Every raw metric is returned so the rank is auditable.

**Entry cash flow (NOT realized P&L):** over `oms_orders o JOIN order_submissions s ON o.order_id = s.client_order_id` where `s.strategy_id = <id>` and `o.status = <FILLED>`, sum `signed(side) * o.filled_qty * o.avg_fill_px` (`sell = +1` cash in, `buy = -1` cash out). **Corrected post-whole-branch-review:** this only ever sums the ENTRY leg of a trade — explicit closes carry `strategy_id: None`, and bracket/OCO child legs (the dominant way bot positions close, per cardinal rule #6) are broker-generated and never inserted into `order_submissions`. So it is realized cash flow of attributed, entry-only legs, not full P&L: a long strategy always shows a negative value, a short always positive, regardless of whether trades won. Labeled `entry_cash_flow`, not `net_cash_flow`. Full P&L needs close-leg + bracket-child attribution via position lineage — a separate future slice.

**Composite:** min-max-normalize each of `sharpe`, `total_return_pct`, `entry_cash_flow` across the cohort to `[0,1]`; `score = W_SHARPE*n(sharpe) + W_RETURN*n(total_return_pct) + W_PNL*n(entry_cash_flow)`, named `const` weights summing to 1.0. **Corrected post-whole-branch-review:** `W_PNL = 0.0` (renormalized `W_SHARPE = 0.625`, `W_RETURN = 0.375`) until close-leg/bracket-child attribution lands — ranking must not be built on entries-only data; `entry_cash_flow` is still computed and returned as a display/audit column. Strategies with no promotion report → unranked (`score: null`), never dropped.

**Files:**
- Create: `services/core-api/src/leaderboard.rs` (view types, pure `score_cohort`, query, handler); declare `pub mod leaderboard;` in `services/core-api/src/lib.rs`.
- Modify: `services/core-api/src/main.rs` (mount `GET /leaderboard` on the pool-bearing, auth-wrapped router alongside the strategy registry, joined into `protected_extra`).
- Test: unit tests for `score_cohort`; `#[ignore]` postgres IT for the aggregate query.

**Interfaces:**
- Produces: `GET /leaderboard` → JSON array of ranked entries.
- Consumes: `strategies` + `strategy_promotions` (report JSONB → `promotion::BacktestSummary`), `oms_orders`, `order_submissions.strategy_id` (Task 1).

- [ ] **Step 1: Pure scoring with failing tests.** In `services/core-api/src/leaderboard.rs`:

```rust
//! GET /leaderboard: rank strategies on a deterministic, auditable composite of
//! recomputed backtest metrics + realized net cash flow. No model-stated
//! numbers. Money is Decimal; every raw metric is returned so the rank can be
//! checked by hand.

use rust_decimal::Decimal;
use serde::Serialize;

// Weights sum to 1.0 (named, not magic). Sharpe-led. Tune here, in one place.
const W_SHARPE: f64 = 0.5;
const W_RETURN: f64 = 0.3;
const W_PNL: f64 = 0.2;

#[derive(Debug, Clone, PartialEq)]
pub struct StrategyMetrics {
    pub id: String,
    pub sharpe: Option<Decimal>,
    pub total_return_pct: Option<Decimal>,
    pub max_drawdown_pct: Option<Decimal>,
    pub num_trades: Option<i64>,
    pub net_cash_flow: Decimal, // realized cash flow from filled orders (0 if none)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeaderboardEntry {
    pub rank: Option<u32>,
    pub id: String,
    pub sharpe: Option<String>,
    pub total_return_pct: Option<String>,
    pub max_drawdown_pct: Option<String>,
    pub num_trades: Option<i64>,
    pub net_cash_flow: String,
    pub score: Option<String>,
}

fn to_f64(d: Decimal) -> f64 {
    use rust_decimal::prelude::ToPrimitive;
    d.to_f64().unwrap_or(0.0)
}

/// Min-max normalize to [0,1]; a degenerate (all-equal) cohort maps to 0.5.
fn normalize(values: &[f64]) -> Vec<f64> {
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for &v in values { lo = lo.min(v); hi = hi.max(v); }
    let span = hi - lo;
    values.iter().map(|&v| if span.abs() < f64::EPSILON { 0.5 } else { (v - lo) / span }).collect()
}

/// Rank the cohort: backtested strategies scored + ranked (desc, id tiebreak);
/// non-backtested appended unranked. Pure + deterministic.
pub fn score_cohort(metrics: Vec<StrategyMetrics>) -> Vec<LeaderboardEntry> {
    let (scored, unscored): (Vec<_>, Vec<_>) =
        metrics.into_iter().partition(|m| m.sharpe.is_some());

    let sharpe: Vec<f64> = scored.iter().map(|m| to_f64(m.sharpe.unwrap())).collect();
    let ret: Vec<f64> = scored.iter().map(|m| m.total_return_pct.map(to_f64).unwrap_or(0.0)).collect();
    let pnl: Vec<f64> = scored.iter().map(|m| to_f64(m.net_cash_flow)).collect();
    let (ns, nr, np) = (normalize(&sharpe), normalize(&ret), normalize(&pnl));

    let mut scored_entries: Vec<(f64, LeaderboardEntry)> = scored
        .into_iter()
        .enumerate()
        .map(|(i, m)| {
            let score = W_SHARPE * ns[i] + W_RETURN * nr[i] + W_PNL * np[i];
            (score, LeaderboardEntry {
                rank: None,
                id: m.id,
                sharpe: m.sharpe.map(|d| d.to_string()),
                total_return_pct: m.total_return_pct.map(|d| d.to_string()),
                max_drawdown_pct: m.max_drawdown_pct.map(|d| d.to_string()),
                num_trades: m.num_trades,
                net_cash_flow: m.net_cash_flow.to_string(),
                score: Some(format!("{score:.4}")),
            })
        })
        .collect();
    scored_entries.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.id.cmp(&b.1.id)));

    let mut out: Vec<LeaderboardEntry> = scored_entries
        .into_iter()
        .enumerate()
        .map(|(i, (_, mut e))| { e.rank = Some(i as u32 + 1); e })
        .collect();
    let mut rest: Vec<LeaderboardEntry> = unscored.into_iter().map(|m| LeaderboardEntry {
        rank: None, id: m.id, sharpe: None, total_return_pct: None,
        max_drawdown_pct: None, num_trades: None,
        net_cash_flow: m.net_cash_flow.to_string(), score: None,
    }).collect();
    rest.sort_by(|a, b| a.id.cmp(&b.id));
    out.append(&mut rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dec(s: &str) -> Decimal { s.parse().unwrap() }

    #[test]
    fn ranks_by_composite_desc_and_appends_unranked() {
        let m = vec![
            StrategyMetrics { id: "a".into(), sharpe: Some(dec("2.0")), total_return_pct: Some(dec("10")), max_drawdown_pct: Some(dec("5")), num_trades: Some(30), net_cash_flow: dec("100") },
            StrategyMetrics { id: "b".into(), sharpe: Some(dec("1.0")), total_return_pct: Some(dec("2")),  max_drawdown_pct: Some(dec("8")), num_trades: Some(10), net_cash_flow: dec("-20") },
            StrategyMetrics { id: "z".into(), sharpe: None, total_return_pct: None, max_drawdown_pct: None, num_trades: None, net_cash_flow: dec("0") },
        ];
        let out = score_cohort(m);
        assert_eq!(out[0].id, "a"); assert_eq!(out[0].rank, Some(1));
        assert_eq!(out[1].id, "b"); assert_eq!(out[1].rank, Some(2));
        assert_eq!(out[2].id, "z"); assert_eq!(out[2].rank, None);
        assert!(out[0].score.is_some() && out[2].score.is_none());
    }

    #[test]
    fn degenerate_cohort_does_not_divide_by_zero() {
        let m = vec![
            StrategyMetrics { id: "a".into(), sharpe: Some(dec("1")), total_return_pct: Some(dec("1")), max_drawdown_pct: Some(dec("1")), num_trades: Some(1), net_cash_flow: dec("1") },
            StrategyMetrics { id: "b".into(), sharpe: Some(dec("1")), total_return_pct: Some(dec("1")), max_drawdown_pct: Some(dec("1")), num_trades: Some(1), net_cash_flow: dec("1") },
        ];
        let out = score_cohort(m);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|e| e.score.is_some()));
    }
}
```

- [ ] **Step 2: Run pure tests → PASS** (`cargo test -p core-api leaderboard`). Register `pub mod leaderboard;`.

- [ ] **Step 3: Query + handler.** Add `fetch_metrics(pool) -> Result<Vec<StrategyMetrics>, sqlx::Error>`:
  (a) select each strategy `id` + its latest promotion `report` JSONB (`DISTINCT ON (id) ... ORDER BY id, version DESC` over `strategy_promotions`, or a lateral join to `strategies`), parse `report->'backtest'` into `promotion::BacktestSummary` via `serde_json`; and
  (b) LEFT JOIN realized cash flow from a subquery:
  `SELECT s.strategy_id, SUM((CASE WHEN o.side = $SELL THEN 1 ELSE -1 END) * o.filled_qty * o.avg_fill_px) AS net_cash_flow FROM oms_orders o JOIN order_submissions s ON o.order_id = s.client_order_id WHERE s.strategy_id IS NOT NULL AND o.status = $FILLED AND o.avg_fill_px IS NOT NULL GROUP BY s.strategy_id`
  — use the real `Side::Sell`/`Status::Filled` i16 values (proto enums) as **bind params / enum constants**, `strategy_id` never string-interpolated. Coalesce missing cash flow to `0`.
  Then `async fn leaderboard(State) -> Response` → `fetch_metrics` → `score_cohort` → `Json`. DB error → 502.

- [ ] **Step 4: Route.** Mount `GET /leaderboard` on the pool-bearing, auth-wrapped router (mirror the strategy-registry router build + merge into `protected_extra` in `main.rs`).

- [ ] **Step 5: Postgres IT** (`#[ignore]`, repo pattern): seed a strategy + promotion report + a couple of filled `oms_orders` with matching `order_submissions.strategy_id`; call `fetch_metrics`; assert net_cash_flow sign/magnitude and backtest parse. Minimal.

- [ ] **Step 6: Verify + commit.** `cargo test --workspace` EXIT 0; fmt + clippy clean. Commit: `feat(core-api): add GET /leaderboard composite ranking endpoint`.

---

## Notes for the executor

- Sequential: Task 1 (field + column) → Task 2 (bot tagging) → Task 3 (endpoint). Review after each; **security-reviewer** on Task 1. Whole-branch review at the end (most-capable model); part 2 (Dioxus foundation + screen) is a separate plan.
- Intentional deviation from the design spec, and better: attribution lives on `order_submissions` (submit-time ledger), NOT a new `oms_orders` column — `oms_orders.order_id == order_submissions.client_order_id`, so the join works and the broker-fed projection is untouched (lower risk). This supersedes the spec's `oms_orders`-column wording.
- **Corrected post-whole-branch-review (this was wrong):** the field is `entry_cash_flow`, not `net_cash_flow`, and it is NOT "realized P&L when flat" — it only sums the ENTRY leg of a trade (close/bracket-child legs are unattributed; see the Task 3 description above). It is display/audit only; `W_PNL = 0.0` so it does not affect ranking until close-leg + bracket-child attribution lands as a follow-on slice. Open-position MTM is a further-out refinement (needs a price source), out of scope.
- **Superseded (2026-07-27):** the above is now stale. Live realized P&L is delivered via FIFO lot attribution — see `docs/superpowers/specs/2026-07-27-live-pnl-fifo-attribution-design.md` — the field is `realized_pnl`, and `W_PNL` is restored to `0.2`.
- After each task: append `Task N: complete (...)` to `.superpowers/sdd/progress.md`.
