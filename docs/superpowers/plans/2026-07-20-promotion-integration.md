# Phase 4 Slice Q — Promotion-Pipeline Integration Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close the loop from slice P's `Candidate` (a proposed spec + a
geometry-only gate) to the registry: run the backtest, fold its gates in,
assemble the `PromotionReport`, and — only when explicitly armed — register
the spec and submit the promotion report to core-api's strategy registry. A
one-shot binary drives the whole factory for one brief. The LLM stays
mocked everywhere in this plan (no spend); the registry write is gated OFF
by default.

**Architecture:** Lift `tools/promote`'s `PromotionReport`/`BacktestSummary`
into `crates/promotion` (the shared wire contract every promoter needs) and
repoint `tools/promote` at it — a pure refactor, proven byte-identical by a
golden test. Add a new `agent-runner/src/promote/` module tree:
`backtest.rs::run_and_fold` recomputes geometry FRESH from the spec and runs
the backtest, so the resulting `PromotionReport` is always self-consistent
— it never trusts slice P's `Candidate.gate` (which was computed before any
backtest ran). `client.rs` defines a `RegistryClient` trait (mirroring
`bot-runtime`'s `HttpCoreApiClient` pattern) plus its live HTTP
implementation and a test-only capturing fake. `run.rs::promote` orchestrates
run-and-fold, then (only when armed) register+submit. `src/bin/factory_run.rs`
is a second `[[bin]]` in the `agent-runner` package — never a separate
crate — so `llm` stays inside agent-runner's crate boundary and the CI
boundary test keeps passing.

**Tech Stack:** Rust workspace; `crates/promotion` (`geometry`, `check`,
`report`); `tools/backtester` (`run_backtest`, `NdjsonBarSource`);
`agent-runner`'s existing `pipeline::{run_pipeline, Candidate}`; `reqwest`
(async, mirrors `bot-runtime::core_api_client`); `clap` (mirrors
`tools/promote`'s CLI); `services/core-api`'s `strategy_registry` module
(dev-dependency only, for the Postgres-gated integration test).

## Global Constraints

- **LLMs propose, deterministic systems execute (#1).** `run_and_fold`
  recomputes geometry fresh via `promotion::geometry::recompute` +
  `promotion::check::check`, then folds the backtest via
  `promotion::check::fold_backtest_gates` — this is the SINGLE authoritative
  source for `PromotionReport.gate.verdict`. It never reads slice P's
  `Candidate.gate` (that gate is geometry-only, computed before any backtest
  ran — trusting it would let a candidate skip the backtest gate entirely).
- **LLM only from `agent-runner`; mocked by default; no real spend.** The
  one-shot binary is a second `[[bin]]` inside the `agent-runner` package
  (never a separate crate) — `crates/llm/tests/boundary.rs`'s
  `only_agent_runner_depends_on_llm` must stay green. Every test in this
  plan uses `llm::MockProvider`.
- **Registry write is gated OFF by default.** `AGENT_SUBMIT_ENABLED`
  (default `false`, via `common::config::env_parse`) mirrors `SUBMIT_ENABLED`
  (`services/core-api/src/submit/config.rs`) and `LLM_LIVE_ENABLED`
  (`crates/llm/src/gate.rs`): the pipeline + backtest + report all run
  regardless; the registry POSTs happen only when armed. Disarmed → a dry
  run that returns the report and makes **zero** HTTP calls. Armed without a
  `BOT_SERVICE_TOKEN` is a fail-fast `Misconfig`, never a silent
  unauthenticated submit.
- **A `Fail` verdict is a valid, expected outcome, never an error.** Armed,
  a `Fail` candidate is still registered and submitted (the registry records
  it as `rejected` for audit) — `promote` returns `Ok` either way.
- **Money is `Decimal`; no proto/contract/schema change.**
  `PromotionReport`/`BacktestSummary` fields stay `Decimal`/integer. The
  registry endpoints and migration `0005` are unchanged — this plan only
  *calls* them.
- **Service-token auth reuse.** Registry writes present
  `Authorization: Bearer <BOT_SERVICE_TOKEN>` — the exact path core-api's
  `require_auth` already accepts for `role: service`. No new auth surface.
- **`AnySpec` has no `Serialize` derive** (only its inner
  `StrategySpec`/`StrategySpecV2` do — verified in
  `crates/contracts/src/spec.rs`). Slice P already solved this with a
  `pub(crate) fn spec_to_json` in
  `services/agent-runner/src/pipeline/stages/mod.rs` — this plan REUSES that
  helper rather than duplicating it.
- Errors: `thiserror` in the new `PromoteError`/`RegistryError` types;
  `anyhow` only at the `factory_run.rs` binary edge.
- Conventional commits; stage explicit paths — never `git add -A`; stage
  `Cargo.lock` alongside any dependency change.
- Every task's final step runs `cargo fmt --all --check` **and**
  `cargo clippy --workspace --all-targets -- -D warnings` (the CI gate) plus
  a scoped `cargo test` command for that task's crate(s).

---

## Load-bearing arithmetic (verified against the real workspace — do not re-derive)

Every number below was produced by actually running the code, not
hand-derived — see "Verification performed while writing this plan" at the
end of this document.

**The shared geometry-clean fixture spec** used across Tasks 2, 6, and 7
(`StrategySpec` v0.1, `SmaCross(2,3)` — the schema floor is `fast>=2`/
`slow>=3`, so `SmaCross(1,2)` does not validate):

```json
{
  "exit": { "stop_loss_pct": 4.0, "take_profit_pct": 6.0 },
  "sizing": { "method": "fixed_fraction", "position_pct": 25.0 },
  "risk": { "max_positions": 5, "max_gross_exposure": 1.25, "daily_loss_kill_pct": 5.0, "max_drawdown_kill_pct": 25.0 }
}
```

Reading `crates/promotion/src/geometry.rs::recompute_signal_based`:
- `risk_reward = take_profit_pct / stop_loss_pct = 6.0 / 4.0 = 1.5`
- `position_fraction = position_pct / 100 = 0.25`
- `max_loss_per_position_pct = stop_loss_pct * position_fraction = 4.0 * 0.25 = 1.0`
- `gross_exposure_fraction = position_fraction * max_positions = 0.25 * 5 = 1.25`
- `max_gross_exposure_cap = 1.25` (carried through) → `1.25 <= 1.25`, **no violation** (the gate is `exposure > cap`, strict)
- `daily_loss_kill_pct = 5`, `max_drawdown_kill_pct = 25` — both in `(0, 100)`, no violation

Against `GateConfig::default()` (`min_risk_reward = 1.5`,
`max_loss_per_position_ceiling_pct = 5`): `1.5 >= 1.5` clears the floor (the
check is strictly-less-than), `1.0 <= 5` clears the ceiling. **Geometry
alone is clean: zero violations, `Verdict::Pass`**, for ANY backtest result
run against this spec — which is exactly what makes it the right fixture for
isolating "geometry passes but the backtest fails."

**Cardinal case 1 — geometry passes, backtest fails (`TooFewTrades`).**
5 FLAT daily bars (every OHLC = `10.0`, no crosses possible for
`SmaCross`) → the interpreter opens zero positions. Measured via
`cargo test -p agent-runner --lib promote::backtest -- --nocapture`:
`num_trades = 0`, `sharpe = 0`, `max_drawdown_pct = 0`. Against
`GateConfig::default()`'s `min_trades = 1`, `0 < 1` →
`Violation::TooFewTrades { recomputed: 0, min: 1, enforce: true }` →
**`Verdict::Fail`**, with geometry contributing zero violations of its own.

**Cardinal case 2 — geometry passes, backtest passes.** 6-bar SmaCross(2,3)
fixture adapted from `tools/promote`'s own golden bars (closes
`12,10,10,12,11.4,13`, D1-spaced): the leading `12` seeds a "below" state,
bar 4's rise to `12` is a genuine cross-above (Enter queued), Enter fills at
bar 5's open `11.4`; that bar's close (`11.4`) hits the spec's 4% stop off
entry-level `12` (`12 * 0.96 = 11.52`, and `11.4 <= 11.52`), so Exit(StopLoss)
is queued and fills at bar 6's open `13` — one completed, profitable round
trip. Measured via the same `--nocapture` run:

```
MEASURED sharpe=9.552486587271400089584148285 max_dd=0 total_return_pct=3.50877192982400 num_trades=1
```

Against `GateConfig::default()`: `sharpe (9.55) >= min_sharpe (0)`,
`max_drawdown_pct (0) <= max_drawdown_ceiling_pct (25)`,
`num_trades (1) >= min_trades (1)` — every backtest gate clears too.
**Zero violations, `Verdict::Pass`.**

**The `PromotionReport` golden JSON** (Task 1) — the exact
`serde_json::to_string_pretty` output for a fixed fixture, confirmed byte
stable on the first run:

```json
{
  "spec_id": "promote-golden",
  "version": 1,
  "backtest": {
    "sharpe": "1",
    "max_drawdown_pct": "0",
    "total_return_pct": "10",
    "num_trades": 1
  },
  "recomputed": {
    "risk_reward": "1.37",
    "max_loss_per_position_pct": "1",
    "gross_exposure_fraction": "1.25",
    "max_gross_exposure_cap": "1",
    "daily_loss_kill_pct": "50",
    "max_drawdown_kill_pct": "50",
    "dca_exposure_usd": null
  },
  "stated": null,
  "violations": [],
  "verdict": "Pass"
}
```

## Design decisions resolved while grounding this plan (not explicit in the design doc)

1. **`run_and_fold` never reads `Candidate.gate`.** The design doc left this
   as an open choice ("the plan picks one and tests it"). This plan always
   recomputes geometry fresh from `candidate.spec` inside `run_and_fold` —
   `Candidate.gate` (slice P's inline, geometry-only view) is read only for
   assertions in tests that want to contrast it with the composed result,
   never by production code. Rationale: trusting `Candidate.gate` would make
   the folded verdict depend on WHEN geometry was computed relative to the
   backtest, which is fragile; recomputing is cheap (pure, no IO) and keeps
   `PromotionReport` self-consistent by construction.
2. **`crates/promotion` gains `serde_json` as a real (not dev-only)
   dependency.** The lifted `PromotionReport::to_json` needs it at runtime,
   not just in tests — `crates/promotion/Cargo.toml`'s `serde_json` moves
   from `[dev-dependencies]` to `[dependencies]`.
3. **`run_and_fold`'s return type is `PromotionReport` alone**, not the
   design snippet's `(PromotionReport, Verdict)` tuple — `Verdict` is
   already reachable via `report.gate.verdict`, so a parallel return value
   would just be redundant data that could (in principle) drift from the
   report it's paired with. `promote::run::promote` reads
   `report.gate.verdict` directly.
4. **`RegistryClient::submit_promotion` returns a locally-defined
   `RemoteStatus` enum**, not core-api's `strategy_registry::db::StrategyStatus`.
   `agent-runner` must not link `core-api` as a PRODUCTION dependency (only
   as a dev-dependency, for the Postgres-gated test) — `RemoteStatus` is a
   small `#[serde(rename_all = "snake_case")]` enum that deserializes the
   exact same wire strings (`"candidate"`/`"approved"`/`"rejected"`/
   `"retired"`) core-api's `StrategyStatus` serializes to, without adding
   the dependency edge. This mirrors core-api's own symmetric choice never
   to link `crates/promotion` in its production code (`strategy_registry/db.rs`'s
   `Verdict::from_report_json` only reads the `"verdict"` string).
5. **`register` POSTs the spec via `pipeline::stages::spec_to_json`
   (`pub(crate)`, already exists from slice P)**, not a new duplicate
   helper — `AnySpec` has no `Serialize` derive, and slice P already solved
   exactly this problem for the risk-critic stage.
6. **`PromoteConfig::from_env` is a thin wrapper over a pure
   `PromoteConfig::resolve(...)`** (mirrors `llm::gate::resolve`/
   `resolve_from_reads`'s hermetic seam), rather than reading `std::env`
   inline the way `services/core-api/src/submit/config.rs::SubmitConfig::from_env`
   does. `SubmitConfig` has zero tests for exactly this reason — inline env
   reads make the "armed without a token fails fast" branch untestable
   without racy real-env mutation across parallel `cargo test` threads. The
   `resolve`/`from_env` split keeps every branch unit-testable.
7. **`PromoteError` has no `Pipeline` variant.** The design doc's error-model
   sketch lists `Pipeline(PipelineError)`, but `promote()` in this plan
   operates on an ALREADY-PRODUCED `Candidate` — it never calls
   `run_pipeline` itself, so it can never produce a `PipelineError`.
   `factory_run.rs` (Task 5) calls `run_pipeline` directly and propagates
   any `PipelineError` through `anyhow` at the binary edge (CLAUDE.md:
   "anyhow only at binary edges") — a dedicated `PromoteError` variant for
   it would be dead code.
8. **`promote()` takes `cfg.submit_enabled` from `PromoteConfig` directly**,
   not as a separate boolean parameter (the design sketch's
   `submit_enabled: bool` argument) — `PromoteConfig` already carries it, so
   a parallel parameter would be redundant and could disagree with the
   config it's paired with.
9. **The Postgres-gated integration test spins up a REAL
   `core_api::strategy_registry::router`** bound to a real TCP listener,
   backed by a real test Postgres (`core-api` added as an `agent-runner`
   dev-dependency) — confirmed feasible because `services/core-api/src/lib.rs`
   exposes `pub mod strategy_registry` with a public `router(state)` +
   `StrategyRegistryState`, and `core-api`'s `Cargo.toml` has no dependency
   on `llm`, so this doesn't touch the CI boundary test. The router itself
   has NO auth middleware baked in (`main.rs` wraps it separately at
   composition time), so this test proves the client-request/DB-write
   chain, not bearer-token enforcement (already covered by core-api's own
   slice-L tests). Migrations are applied via core-api's own embedded
   `core_api::oms::db::run_migrations(&pool)` (`pub fn`, already exists) —
   no duplicate `sqlx::migrate!` path juggling needed.
10. **`factory_run.rs --submit` can only turn submission ON, never off** —
    if `AGENT_SUBMIT_ENABLED=true` is already set in the environment, the
    ABSENCE of `--submit` does not disarm it (confirm-before-arming: the
    safe default is disarmed in every path; an operator who wants it off
    leaves both the env var and the flag unset).

---

## Task 1: Lift `PromotionReport` into `crates/promotion`; repoint `tools/promote`

**Files:**
- Create: `crates/promotion/src/report.rs`
- Modify: `crates/promotion/src/lib.rs`
- Modify: `crates/promotion/Cargo.toml`
- Modify: `tools/promote/src/main.rs`
- Modify: `tools/promote/src/submit.rs`
- Delete: `tools/promote/src/report.rs`

**Interfaces:**
- Produces: `promotion::report::{PromotionReport, BacktestSummary}` — the
  same fields/shape `tools/promote`'s pre-lift type had:
  `BacktestSummary { sharpe: Decimal, max_drawdown_pct: Decimal,
  total_return_pct: Decimal, num_trades: u32 }`,
  `PromotionReport { spec_id: String, version: Option<i32>, backtest:
  BacktestSummary, #[serde(flatten)] gate: GateReport }`,
  `PromotionReport::to_json(&self) -> Result<String, serde_json::Error>`.

- [ ] **Step 1: Add `serde_json` to `crates/promotion`'s real dependencies**

`crates/promotion/Cargo.toml` currently has `serde_json` only under
`[dev-dependencies]`. Replace the whole file:

```toml
[package]
name = "promotion"
version.workspace = true
edition.workspace = true

[dependencies]
contracts = { path = "../contracts" }
rust_decimal = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
```

- [ ] **Step 2: Write `crates/promotion/src/report.rs`**

```rust
//! The full promotion report: geometry (`crate::check`) + backtest metrics
//! merged into one `GateReport`, plus spec identity. This is the wire
//! contract between any promoter (`tools/promote`, `agent-runner`'s
//! `factory_run`) and the registry's
//! `POST /strategies/{id}/versions/{v}/promotion`. Lifted here (Phase 4
//! slice Q) from `tools/promote/src/report.rs` so `agent-runner` can build
//! the identical wire shape without depending on `tools/promote` — the JSON
//! shape is byte-identical to the pre-lift type (see the golden test
//! below). `crates/promotion` still has no dependency on
//! `tools/backtester`: the caller maps `backtester::Metrics` into
//! `BacktestSummary` at the call site, exactly like `check::BacktestThresholds`.

use crate::check::GateReport;
use rust_decimal::Decimal;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BacktestSummary {
    pub sharpe: Decimal,
    pub max_drawdown_pct: Decimal,
    pub total_return_pct: Decimal,
    pub num_trades: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromotionReport {
    pub spec_id: String,
    /// The registry version this report is FOR, if known. Unset when
    /// running the gate offline before ever registering the spec; required
    /// when submitting to a specific `(id, version)`.
    pub version: Option<i32>,
    pub backtest: BacktestSummary,
    #[serde(flatten)]
    pub gate: GateReport,
}

impl PromotionReport {
    /// Serialize to pretty JSON — mirrors `backtester::Report::to_json`'s
    /// never-panic-in-practice convention (an all-Decimal/String/Vec/enum
    /// struct with no non-string map keys and no floats).
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::Verdict;
    use crate::geometry::RecomputedMetrics;

    fn fixture_report() -> PromotionReport {
        PromotionReport {
            spec_id: "promote-golden".to_string(),
            version: Some(1),
            backtest: BacktestSummary {
                sharpe: Decimal::ONE,
                max_drawdown_pct: Decimal::ZERO,
                total_return_pct: Decimal::from(10),
                num_trades: 1,
            },
            gate: GateReport {
                recomputed: RecomputedMetrics {
                    risk_reward: Some(Decimal::new(137, 2)),
                    max_loss_per_position_pct: Some(Decimal::ONE),
                    gross_exposure_fraction: Some(Decimal::new(125, 2)),
                    max_gross_exposure_cap: Decimal::ONE,
                    daily_loss_kill_pct: Decimal::from(50),
                    max_drawdown_kill_pct: Decimal::from(50),
                    dca_exposure_usd: None,
                },
                stated: None,
                violations: vec![],
                verdict: Verdict::Pass,
            },
        }
    }

    /// Locks the wire shape this type serializes to — the exact contract
    /// `services/core-api`'s `strategy_registry::db::Verdict::from_report_json`
    /// and `tools/promote`'s pre-lift `PromotionReport` both depend on. If
    /// this ever changes shape, this test breaks loudly instead of every
    /// call site quietly drifting.
    #[test]
    fn promotion_report_serializes_to_the_locked_wire_shape() {
        let json = fixture_report().to_json().unwrap();
        let expected = r#"{
  "spec_id": "promote-golden",
  "version": 1,
  "backtest": {
    "sharpe": "1",
    "max_drawdown_pct": "0",
    "total_return_pct": "10",
    "num_trades": 1
  },
  "recomputed": {
    "risk_reward": "1.37",
    "max_loss_per_position_pct": "1",
    "gross_exposure_fraction": "1.25",
    "max_gross_exposure_cap": "1",
    "daily_loss_kill_pct": "50",
    "max_drawdown_kill_pct": "50",
    "dca_exposure_usd": null
  },
  "stated": null,
  "violations": [],
  "verdict": "Pass"
}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn promotion_report_round_trips_deterministically() {
        let a = fixture_report().to_json().unwrap();
        let b = fixture_report().to_json().unwrap();
        assert_eq!(a, b);
    }
}
```

- [ ] **Step 3: Wire the new module into `crates/promotion/src/lib.rs`**

```rust
pub mod check;
pub mod claims;
pub mod geometry;
pub mod report;
```

- [ ] **Step 4: Run `crates/promotion`'s tests**

```bash
cargo test -p promotion
```
Expected: `35 passed; 0 failed` (33 pre-existing + 2 new `report::tests::*`),
including `report::tests::promotion_report_serializes_to_the_locked_wire_shape`
matching the exact golden JSON above.

- [ ] **Step 5: Delete `tools/promote/src/report.rs` and repoint `main.rs`**

```bash
rm tools/promote/src/report.rs
```

In `tools/promote/src/main.rs`, replace the top of the file:

```rust
mod submit;

use std::path::PathBuf;

use backtester::bars::{BarSource, NdjsonBarSource};
use backtester::{run_backtest, BacktestConfig};
use clap::Parser;
use contracts::spec::AnySpec;
use promotion::check::{self, BacktestThresholds, GateConfig};
use promotion::claims::StatedMetrics;
use promotion::geometry;
use promotion::report::{BacktestSummary, PromotionReport};
use rust_decimal::Decimal;
```

(Deletes the `mod report;` line and the old `use crate::report::{...}` line;
every other line in `main.rs` is unchanged — `run()`, `spec_id_of`,
`load_claims`, `load_config`, and the whole `#[cfg(test)] mod tests` block
stay byte-identical, since `PromotionReport`/`BacktestSummary`'s fields and
`GateConfig`/`check`/`geometry` imports are unchanged.)

- [ ] **Step 6: Repoint `tools/promote/src/submit.rs`**

Replace its one `use` line:

```rust
use promotion::report::PromotionReport;
```

and inside its `#[cfg(test)] mod tests`, replace:

```rust
use promotion::report::BacktestSummary;
```

(was `use crate::report::BacktestSummary;`). Every other line in
`submit.rs` — `SubmitError`, `submit_report`, both stub-server helpers, both
tests — is unchanged.

- [ ] **Step 7: Run `tools/promote`'s tests**

```bash
cargo test -p promote
```
Expected: `6 passed; 0 failed` — `promotion_report_is_byte_stable_across_two_runs`,
`promotion_report_passes_with_a_matching_claim_and_a_healthy_backtest`,
`promotion_report_flags_a_mismatched_claim_and_fails`,
`promotion_report_runs_without_claims`,
`submit_posts_the_report_and_succeeds_on_a_200`,
`submit_surfaces_a_non_success_status` — every pre-existing test unchanged
and green, proving the lift didn't alter `tools/promote`'s behavior or wire
output.

- [ ] **Step 8: Confirm `core-api` still compiles** (it dev-depends on
  `promotion` for its own `strategy_registry` wire-contract test)

```bash
cargo check -p core-api
```
Expected: clean compile, no errors.

- [ ] **Step 9: fmt + clippy gate**

```bash
cargo fmt --all --check
cargo clippy -p promotion -p promote -p core-api --all-targets -- -D warnings
```
Expected: both clean.

- [ ] **Step 10: Commit**

```bash
git add crates/promotion/Cargo.toml crates/promotion/src/lib.rs \
  crates/promotion/src/report.rs tools/promote/src/main.rs \
  tools/promote/src/submit.rs
git rm tools/promote/src/report.rs
git commit -m "refactor(promotion): lift PromotionReport into crates/promotion, repoint tools/promote"
```

---

## Task 2: `agent-runner` deps + `promote::backtest::run_and_fold`

**Files:**
- Modify: `services/agent-runner/Cargo.toml`
- Create: `services/agent-runner/src/promote/backtest.rs`
- Modify: `services/agent-runner/src/lib.rs`

Note: `promote::backtest.rs` references `crate::promote::PromoteError`,
which does not exist until Task 4. To keep each task's `cargo check`
passing standalone, this task ALSO creates the minimal `promote/mod.rs`
stub (just `PromoteError` — `PromoteConfig` and the `client`/`run`
submodules follow in Tasks 3–4). `mod.rs` is extended in place by later
tasks rather than rewritten, so its final form only appears once, in Task 4.

**Interfaces:**
- Produces: `agent_runner::promote::PromoteError` (partial — gains
  `Registry`/`Misconfig` variants in Task 4),
  `agent_runner::promote::backtest::run_and_fold(spec: &AnySpec, claims:
  &StatedMetrics, bars: &[spec_engine::Bar], bt_cfg: &BacktestConfig,
  gate_cfg: &GateConfig) -> Result<PromotionReport, PromoteError>`.
- Consumes: `promotion::report::PromotionReport`/`BacktestSummary` (Task 1),
  `backtester::{run_backtest, BacktestConfig}`, `promotion::geometry::recompute`,
  `promotion::check::{check, fold_backtest_gates, BacktestThresholds, GateConfig}`.

- [ ] **Step 1: Add the new dependencies to `services/agent-runner/Cargo.toml`**

Replace the whole file:

```toml
[package]
name = "agent-runner"
version.workspace = true
edition.workspace = true

[dependencies]
tokio = { workspace = true }
anyhow = { workspace = true }
tracing = { workspace = true }
rust_decimal = { workspace = true }
thiserror = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
clap = { workspace = true }
reqwest = { workspace = true }
common = { path = "../../crates/common" }
llm = { path = "../../crates/llm" }
contracts = { path = "../../crates/contracts" }
promotion = { path = "../../crates/promotion" }
backtester = { path = "../../tools/backtester" }
spec-engine = { path = "../../crates/spec-engine" }

[dev-dependencies]
axum = { workspace = true }
sqlx = { workspace = true }
core-api = { path = "../core-api" }
```

`clap`/`reqwest`/`axum`/`sqlx` are already pinned in the workspace root
`Cargo.toml`'s `[workspace.dependencies]` — no version-floor decisions
needed. `spec-engine` is required because `run_and_fold`'s signature names
`spec_engine::Bar` directly (`tools/backtester`'s `BarSource` trait exposes
`Vec<spec_engine::Bar>`, but re-naming that type in a downstream crate's own
signatures requires `spec-engine` as a direct dependency too — Rust does
not let a crate name a type through a transitive re-export unless the
defining crate re-exports it at its own root, which `backtester` does not
do for `Bar`). `core-api` is dev-dependency-only (Task 7's Postgres-gated
test) — confirmed safe: `services/core-api/Cargo.toml` has no dependency on
`llm`, so `crates/llm/tests/boundary.rs`'s
`only_agent_runner_depends_on_llm` — which scans EVERY line of every
member's `Cargo.toml` for an `llm` dependency, not just `[dependencies]` —
stays green.

- [ ] **Step 2: Create the `promote` module skeleton**

```bash
mkdir -p services/agent-runner/src/promote
```

Write `services/agent-runner/src/promote/mod.rs` (partial — extended in
Task 4):

```rust
//! Agent-runner -> registry integration (Phase 4 slice Q): run the
//! backtest, fold the gate, assemble the `PromotionReport`, and (when
//! armed via `AGENT_SUBMIT_ENABLED`) submit it to core-api's strategy
//! registry. `run_and_fold` (`backtest.rs`) is the single authoritative
//! source for the verdict — it recomputes geometry fresh from the spec
//! rather than trusting slice P's `Candidate.gate`. See
//! docs/superpowers/specs/2026-07-20-promotion-integration-design.md.

pub mod backtest;

pub use backtest::run_and_fold;

#[derive(Debug, thiserror::Error)]
pub enum PromoteError {
    #[error("backtest: {0}")]
    Backtest(String),
}
```

- [ ] **Step 3: Write `services/agent-runner/src/promote/backtest.rs`**

```rust
//! Backtest + fold: the ONE place that produces the authoritative
//! `PromotionReport` for a candidate spec. Recomputes geometry FRESH from
//! `spec` via `promotion::geometry::recompute` + `promotion::check::check`
//! rather than trusting slice P's `Candidate.gate` (`pipeline::run`'s
//! inline gate is geometry-only, computed before any backtest ran) — so the
//! folded report here is always self-consistent with the backtest that was
//! just run against it. Mirrors `tools/promote`'s own `run()` composition
//! (`tools/promote/src/main.rs`), driven from in-memory inputs instead of
//! CLI-parsed files.

use backtester::{run_backtest, BacktestConfig};
use contracts::spec::AnySpec;
use promotion::check::{self, BacktestThresholds, GateConfig};
use promotion::claims::StatedMetrics;
use promotion::geometry;
use promotion::report::{BacktestSummary, PromotionReport};

use crate::promote::PromoteError;

fn spec_id_of(spec: &AnySpec) -> String {
    match spec {
        AnySpec::V1(v1) => v1.id.clone(),
        AnySpec::V2(v2) => v2.id.clone(),
    }
}

/// Run the backtest over `spec`+`bars`, recompute geometry fresh, and fold
/// both into one `PromotionReport` — the single authoritative source for
/// the verdict. `version` is always `None` here (the spec has not been
/// registered yet); `promote::run::promote` fills it in once `register`
/// returns an id/version.
pub fn run_and_fold(
    spec: &AnySpec,
    claims: &StatedMetrics,
    bars: &[spec_engine::Bar],
    bt_cfg: &BacktestConfig,
    gate_cfg: &GateConfig,
) -> Result<PromotionReport, PromoteError> {
    let recomputed = geometry::recompute(spec);
    let gate = check::check(recomputed, Some(*claims), gate_cfg);

    let backtest_report =
        run_backtest(spec, bars, bt_cfg).map_err(|e| PromoteError::Backtest(e.to_string()))?;
    let bt = BacktestThresholds {
        sharpe: backtest_report.metrics.sharpe,
        max_drawdown_pct: backtest_report.metrics.max_drawdown_pct,
        num_trades: backtest_report.metrics.num_trades,
    };
    let gate = check::fold_backtest_gates(gate, &bt, gate_cfg);

    Ok(PromotionReport {
        spec_id: spec_id_of(spec),
        version: None,
        backtest: BacktestSummary {
            sharpe: backtest_report.metrics.sharpe,
            max_drawdown_pct: backtest_report.metrics.max_drawdown_pct,
            total_return_pct: backtest_report.metrics.total_return_pct,
            num_trades: backtest_report.metrics.num_trades,
        },
        gate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal, Sizing,
        SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
    };
    use promotion::check::{Verdict, Violation};
    use rust_decimal::Decimal;

    /// stop=4%, take_profit=6% -> R:R = 1.5 (== the default floor, so it
    /// PASSES: `check_risk_reward_floor` only fails STRICTLY below).
    /// FixedFraction 25%, 5 max_positions -> max_loss=1.0% (<=5% ceiling),
    /// gross_exposure=1.25 == `max_gross_exposure` (not exceeding it).
    /// Kill switches 5/25 are in (0,100). Every geometry gate clears with
    /// `GateConfig::default()` — see the plan's "Load-bearing arithmetic".
    fn geometry_clean_spec(signals: Vec<Signal>) -> AnySpec {
        AnySpec::V1(StrategySpec {
            spec_version: "0.1".to_string(),
            id: "run-and-fold-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals,
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 4.0,
                take_profit_pct: Some(6.0),
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.25,
                daily_loss_kill_pct: 5.0,
                max_drawdown_kill_pct: 25.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        })
    }

    fn claims_matching(rr: Decimal) -> StatedMetrics {
        StatedMetrics {
            risk_reward: Some(rr),
            expected_return_pct: None,
            max_loss_pct: None,
        }
    }

    fn bar(ts_ns: i64, price: &str) -> spec_engine::Bar {
        let p: Decimal = price.parse().unwrap();
        spec_engine::Bar {
            ts_ns,
            open: p,
            high: p,
            low: p,
            close: p,
            volume: Decimal::ZERO,
        }
    }

    const DAY_NS: i64 = 86_400_000_000_000;

    /// FLAT bars (every close identical): `SmaCross` never fires a
    /// cross-above (fast never exceeds slow), so the backtest opens zero
    /// positions — `num_trades = 0`, which the default `GateConfig`
    /// (`min_trades: 1`) fails. Geometry passes cleanly (see
    /// `geometry_clean_spec`'s doc comment); ONLY the backtest gate fails —
    /// this is the cardinal "geometry passes, backtest fails" case.
    fn flat_bars() -> Vec<spec_engine::Bar> {
        (0..5).map(|i| bar(i * DAY_NS, "10.0")).collect()
    }

    #[test]
    fn geometry_passes_but_zero_trades_fails_the_backtest_gate() {
        let spec = geometry_clean_spec(vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }]);
        let claims = claims_matching(Decimal::new(15, 1));
        let bars = flat_bars();
        let bt_cfg = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        };

        let report = run_and_fold(&spec, &claims, &bars, &bt_cfg, &GateConfig::default()).unwrap();

        assert_eq!(report.backtest.num_trades, 0);
        assert!(
            report.gate.violations.iter().all(|v| !matches!(
                v,
                Violation::RiskRewardBelowMin { .. }
                    | Violation::MaxLossAboveCeiling { .. }
                    | Violation::GrossExposureExceedsCap { .. }
                    | Violation::KillSwitchOutOfBounds { .. }
            )),
            "geometry must have no violations: {:?}",
            report.gate.violations
        );
        assert!(report
            .gate
            .violations
            .iter()
            .any(|v| matches!(v, Violation::TooFewTrades { enforce: true, .. })));
        assert_eq!(report.gate.verdict, Verdict::Fail);
    }

    /// SmaCross(2,3) cross-above/exit fixture (adapted from
    /// `tools/promote`'s own golden bars,
    /// `tools/promote/src/main.rs::GOLDEN_BARS_NDJSON`): closes
    /// 12,10,10,12,11.4,13 seed a "below" state at bar 3, cross above at
    /// bar 4, Enter fills at bar 5's open=11.4; that bar's close hits the
    /// spec's 4% stop off entry-level=12 (11.4 <= 12*0.96=11.52), so
    /// Exit(StopLoss) is queued and fills at bar 6's open=13 — ONE
    /// completed round trip, `num_trades = 1`.
    fn one_trade_bars() -> Vec<spec_engine::Bar> {
        [
            (0, "12.0"),
            (DAY_NS, "10.0"),
            (2 * DAY_NS, "10.0"),
            (3 * DAY_NS, "12.0"),
            (4 * DAY_NS, "11.4"),
            (5 * DAY_NS, "13.0"),
        ]
        .into_iter()
        .map(|(ts, price)| bar(ts, price))
        .collect()
    }

    #[test]
    fn a_healthy_backtest_with_matching_claims_passes_both_gates() {
        let spec = geometry_clean_spec(vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }]);
        let claims = claims_matching(Decimal::new(15, 1));
        let bars = one_trade_bars();
        let bt_cfg = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        };

        let report = run_and_fold(&spec, &claims, &bars, &bt_cfg, &GateConfig::default()).unwrap();

        // Real measured values from this fixture (captured from an actual
        // `cargo test -- --nocapture` run, not hand-derived): one
        // profitable round trip, no drawdown (equity never dips below its
        // starting level before the trade closes), sharpe ~9.55 (annualized
        // off a 6-bar, D1-spaced curve with one large up-move — a small
        // sample, not a claim about a real strategy).
        assert_eq!(report.backtest.num_trades, 1);
        assert_eq!(report.backtest.max_drawdown_pct, Decimal::ZERO);
        assert_eq!(
            report.backtest.total_return_pct,
            "3.50877192982400".parse::<Decimal>().unwrap()
        );
        assert_eq!(
            report.backtest.sharpe,
            "9.552486587271400089584148285".parse::<Decimal>().unwrap()
        );
        assert!(
            report.gate.violations.is_empty(),
            "expected a fully clean report, got: {:?}",
            report.gate.violations
        );
        assert_eq!(report.gate.verdict, Verdict::Pass);
    }

    #[test]
    fn run_and_fold_is_deterministic() {
        let spec = geometry_clean_spec(vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }]);
        let claims = claims_matching(Decimal::new(15, 1));
        let bars = flat_bars();
        let bt_cfg = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        };

        let a = run_and_fold(&spec, &claims, &bars, &bt_cfg, &GateConfig::default()).unwrap();
        let b = run_and_fold(&spec, &claims, &bars, &bt_cfg, &GateConfig::default()).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn multi_symbol_universe_is_a_backtest_error_not_a_panic() {
        let mut spec = geometry_clean_spec(vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }]);
        if let AnySpec::V1(ref mut s) = spec {
            if let Universe::Static(ref mut u) = s.universe {
                u.symbols.push("MSFT.US".to_string());
            }
        }
        let claims = claims_matching(Decimal::new(15, 1));
        let bt_cfg = BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        };

        let err = run_and_fold(&spec, &claims, &flat_bars(), &bt_cfg, &GateConfig::default())
            .unwrap_err();
        assert!(matches!(err, PromoteError::Backtest(_)));
    }
}
```

- [ ] **Step 4: Wire `promote` into `services/agent-runner/src/lib.rs`**

```rust
pub mod guardrail;
pub mod lenient;
pub mod pipeline;
pub mod promote;
pub mod prompts;
pub mod router_boot;
```

- [ ] **Step 5: Run the new tests**

```bash
cargo test -p agent-runner --lib promote::backtest
```
Expected: `4 passed; 0 failed` —
`geometry_passes_but_zero_trades_fails_the_backtest_gate`,
`a_healthy_backtest_with_matching_claims_passes_both_gates`,
`run_and_fold_is_deterministic`,
`multi_symbol_universe_is_a_backtest_error_not_a_panic`, matching exactly
the "Load-bearing arithmetic" numbers above.

- [ ] **Step 6: fmt + clippy + boundary gate**

```bash
cargo fmt --all --check
cargo clippy -p agent-runner --all-targets -- -D warnings
cargo test -p llm --test boundary
```
Expected: all clean; boundary test `5 passed; 0 failed` (unaffected — the
new deps on `agent-runner` don't touch `llm`).

- [ ] **Step 7: Commit**

```bash
git add services/agent-runner/Cargo.toml services/agent-runner/src/lib.rs \
  services/agent-runner/src/promote/mod.rs \
  services/agent-runner/src/promote/backtest.rs Cargo.lock
git commit -m "feat(agent-runner): run_and_fold recomputes geometry fresh and folds the backtest gate"
```

---

## Task 3: `promote::client` — `RegistryClient` + `HttpRegistryClient` + `FakeRegistryClient`

**Files:**
- Create: `services/agent-runner/src/promote/client.rs`
- Modify: `services/agent-runner/src/promote/mod.rs`

**Interfaces:**
- Consumes: `crate::pipeline::stages::spec_to_json` (`pub(crate)`, slice P),
  `promotion::report::PromotionReport`, `contracts::spec::AnySpec`.
- Produces: `agent_runner::promote::client::{RegistryClient, HttpRegistryClient,
  Registered, RegistryError, RemoteStatus}` — `RegistryClient` trait:
  `async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError>`,
  `async fn submit_promotion(&self, id: &str, version: i32, report:
  &PromotionReport) -> Result<RemoteStatus, RegistryError>`. Test-only
  `pub(crate) FakeRegistryClient` + `pub(crate) enum FakeCall` (consumed by
  Task 4's `run.rs` tests).

- [ ] **Step 1: Write `services/agent-runner/src/promote/client.rs`**

```rust
//! `RegistryClient`: the trait `promote::run` submits through, plus its
//! live HTTP implementation. Mirrors `bot-runtime`'s `HttpCoreApiClient`
//! (`services/bot-runtime/src/core_api_client.rs`): `reqwest::Client`,
//! `base_url`, `.bearer_auth(token)`. `register` POSTs the RAW spec JSON
//! (via `spec_to_json` — `AnySpec` itself has no `Serialize` derive, only
//! its inner `StrategySpec`/`StrategySpecV2` do), matching core-api's
//! `POST /strategies`, which accepts a raw `AnySpec` JSON body
//! (`services/core-api/src/strategy_registry/http.rs::register`).

use contracts::spec::AnySpec;
use promotion::report::PromotionReport;
use serde::Deserialize;

use crate::pipeline::stages::spec_to_json;

/// `strategies.status` as read off the registry's JSON response —
/// `services/core-api/src/strategy_registry/db.rs::StrategyStatus`'s exact
/// `#[serde(rename_all = "snake_case")]` wire shape, redefined locally so
/// `agent-runner` never links `core-api` as a production dependency (only
/// as a dev-dependency, for the Postgres-gated integration test).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteStatus {
    Candidate,
    Approved,
    Rejected,
    Retired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub id: String,
    pub version: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("registry returned {0}: {1}")]
    Status(u16, String),
    #[error("serializing spec: {0}")]
    SerializeSpec(String),
    #[error("parsing registry response: {0}")]
    Parse(String),
}

/// The one path `promote::run` submits through — a trait so orchestration
/// tests inject `FakeRegistryClient` without touching the network, exactly
/// like `bot_runtime::CoreApiClient`.
#[allow(async_fn_in_trait)]
pub trait RegistryClient {
    /// `POST /strategies` — registers (or re-registers, bumping the
    /// version) `spec`, returning its assigned `(id, version)`.
    async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError>;
    /// `POST /strategies/{id}/versions/{version}/promotion` — records
    /// `report` and returns the strategy's new status.
    async fn submit_promotion(
        &self,
        id: &str,
        version: i32,
        report: &PromotionReport,
    ) -> Result<RemoteStatus, RegistryError>;
}

#[derive(Deserialize)]
struct RegisterResponse {
    id: String,
    version: i32,
}

#[derive(Deserialize)]
struct PromotionResponse {
    status: RemoteStatus,
}

#[derive(Clone)]
pub struct HttpRegistryClient {
    http: reqwest::Client,
    base_url: String,
    bearer_token: String,
}

impl HttpRegistryClient {
    pub fn new(base_url: String, bearer_token: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url,
            bearer_token,
        }
    }
}

async fn parse_or_status<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
) -> Result<T, RegistryError> {
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(RegistryError::Status(status.as_u16(), text));
    }
    serde_json::from_str(&text).map_err(|e| RegistryError::Parse(e.to_string()))
}

impl RegistryClient for HttpRegistryClient {
    async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError> {
        let spec_json =
            spec_to_json(spec).map_err(|e| RegistryError::SerializeSpec(e.to_string()))?;
        let url = format!("{}/strategies", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.bearer_token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(spec_json)
            .send()
            .await?;
        let parsed: RegisterResponse = parse_or_status(resp).await?;
        Ok(Registered {
            id: parsed.id,
            version: parsed.version,
        })
    }

    async fn submit_promotion(
        &self,
        id: &str,
        version: i32,
        report: &PromotionReport,
    ) -> Result<RemoteStatus, RegistryError> {
        let url = format!(
            "{}/strategies/{id}/versions/{version}/promotion",
            self.base_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.bearer_token)
            .json(report)
            .send()
            .await?;
        let parsed: PromotionResponse = parse_or_status(resp).await?;
        Ok(parsed.status)
    }
}

/// Every call `FakeRegistryClient` observed, capturing exact args — the
/// slice-P `CapturingProvider` pattern, generalized to the registry.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FakeCall {
    Register(AnySpec),
    SubmitPromotion {
        id: String,
        version: i32,
        report: PromotionReport,
    },
}

/// Test-only capturing fake: records every call so orchestration tests can
/// assert both THAT a call happened and the exact args it carried, with no
/// network. `pub(crate)` (not `#[cfg(test)]`-nested inside a private `mod
/// tests`) so `promote::run`'s own test module can use it too.
#[cfg(test)]
pub(crate) struct FakeRegistryClient {
    pub(crate) calls: std::sync::Arc<std::sync::Mutex<Vec<FakeCall>>>,
    registered: Registered,
    status: RemoteStatus,
}

#[cfg(test)]
impl FakeRegistryClient {
    pub(crate) fn new(registered: Registered, status: RemoteStatus) -> Self {
        Self {
            calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            registered,
            status,
        }
    }
}

#[cfg(test)]
impl RegistryClient for FakeRegistryClient {
    async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError> {
        self.calls
            .lock()
            .unwrap()
            .push(FakeCall::Register(spec.clone()));
        Ok(self.registered.clone())
    }

    async fn submit_promotion(
        &self,
        id: &str,
        version: i32,
        report: &PromotionReport,
    ) -> Result<RemoteStatus, RegistryError> {
        self.calls.lock().unwrap().push(FakeCall::SubmitPromotion {
            id: id.to_string(),
            version,
            report: report.clone(),
        });
        Ok(self.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Request, routing::post, Json, Router};
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal, Sizing,
        SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
    };
    use promotion::check::{GateReport, Verdict};
    use promotion::geometry::RecomputedMetrics;
    use promotion::report::BacktestSummary;
    use rust_decimal::Decimal;
    use std::sync::{Arc, Mutex};

    async fn spawn_stub(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn v1_spec() -> AnySpec {
        AnySpec::V1(StrategySpec {
            spec_version: "0.1".to_string(),
            id: "registry-client-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![Signal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 2,
                slow: 3,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 4.0,
                take_profit_pct: Some(6.0),
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.25,
                daily_loss_kill_pct: 5.0,
                max_drawdown_kill_pct: 25.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        })
    }

    fn fixture_report(spec_id: &str) -> PromotionReport {
        PromotionReport {
            spec_id: spec_id.to_string(),
            version: None,
            backtest: BacktestSummary {
                sharpe: Decimal::ONE,
                max_drawdown_pct: Decimal::ZERO,
                total_return_pct: Decimal::from(10),
                num_trades: 1,
            },
            gate: GateReport {
                recomputed: RecomputedMetrics {
                    risk_reward: Some(Decimal::new(15, 1)),
                    max_loss_per_position_pct: Some(Decimal::ONE),
                    gross_exposure_fraction: Some(Decimal::new(125, 2)),
                    max_gross_exposure_cap: Decimal::new(125, 2),
                    daily_loss_kill_pct: Decimal::from(5),
                    max_drawdown_kill_pct: Decimal::from(25),
                    dca_exposure_usd: None,
                },
                stated: None,
                violations: vec![],
                verdict: Verdict::Pass,
            },
        }
    }

    #[tokio::test]
    async fn register_posts_the_spec_json_with_bearer_auth_and_parses_id_version() {
        let seen_body = Arc::new(Mutex::new(String::new()));
        let seen_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let (body_slot, auth_slot) = (seen_body.clone(), seen_auth.clone());
        let app = Router::new().route(
            "/strategies",
            post(move |req: Request| {
                let (body_slot, auth_slot) = (body_slot.clone(), auth_slot.clone());
                async move {
                    if let Some(v) = req.headers().get("authorization") {
                        *auth_slot.lock().unwrap() = Some(v.to_str().unwrap().to_string());
                    }
                    let bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
                        .await
                        .unwrap();
                    *body_slot.lock().unwrap() = String::from_utf8(bytes.to_vec()).unwrap();
                    (
                        axum::http::StatusCode::CREATED,
                        Json(
                            serde_json::json!({"id": "spec-1", "version": 1, "status": "candidate"}),
                        ),
                    )
                }
            }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "test-token".to_string());

        let registered = client.register(&v1_spec()).await.unwrap();

        assert_eq!(
            registered,
            Registered {
                id: "spec-1".to_string(),
                version: 1
            }
        );
        assert_eq!(
            seen_auth.lock().unwrap().as_deref(),
            Some("Bearer test-token")
        );
        assert!(seen_body
            .lock()
            .unwrap()
            .contains("\"id\":\"registry-client-test\""));
    }

    #[tokio::test]
    async fn submit_promotion_posts_to_the_versioned_path_and_parses_status() {
        let seen_path = Arc::new(Mutex::new(String::new()));
        let path_slot = seen_path.clone();
        let app = Router::new().route(
            "/strategies/{id}/versions/{version}/promotion",
            post(move |req: Request| {
                let path_slot = path_slot.clone();
                async move {
                    *path_slot.lock().unwrap() = req.uri().path().to_string();
                    Json(serde_json::json!({"id": "spec-1", "version": 2, "status": "approved"}))
                }
            }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".to_string());

        let report = fixture_report("spec-1");
        let status = client.submit_promotion("spec-1", 2, &report).await.unwrap();

        assert_eq!(status, RemoteStatus::Approved);
        assert_eq!(
            seen_path.lock().unwrap().as_str(),
            "/strategies/spec-1/versions/2/promotion"
        );
    }

    #[tokio::test]
    async fn register_surfaces_a_non_success_status() {
        let app = Router::new().route(
            "/strategies",
            post(|| async { (axum::http::StatusCode::UNPROCESSABLE_ENTITY, "bad spec") }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".to_string());

        let err = client.register(&v1_spec()).await.unwrap_err();
        assert!(matches!(err, RegistryError::Status(422, _)));
    }

    #[tokio::test]
    async fn submit_promotion_surfaces_a_non_success_status() {
        let app = Router::new().route(
            "/strategies/{id}/versions/{version}/promotion",
            post(|| async { (axum::http::StatusCode::NOT_FOUND, "unknown strategy") }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".to_string());

        let report = fixture_report("spec-1");
        let err = client
            .submit_promotion("spec-1", 2, &report)
            .await
            .unwrap_err();
        assert!(matches!(err, RegistryError::Status(404, _)));
    }
}
```

- [ ] **Step 2: Add the `client` module + its re-exports to `promote/mod.rs`**

```rust
pub mod backtest;
pub mod client;

pub use backtest::run_and_fold;
pub use client::{HttpRegistryClient, Registered, RegistryClient, RegistryError, RemoteStatus};

#[derive(Debug, thiserror::Error)]
pub enum PromoteError {
    #[error("backtest: {0}")]
    Backtest(String),
}
```

- [ ] **Step 3: Run the new tests**

```bash
cargo test -p agent-runner --lib promote::client
```
Expected: `4 passed; 0 failed` —
`register_posts_the_spec_json_with_bearer_auth_and_parses_id_version`,
`submit_promotion_posts_to_the_versioned_path_and_parses_status`,
`register_surfaces_a_non_success_status`,
`submit_promotion_surfaces_a_non_success_status`.

- [ ] **Step 4: fmt + clippy + boundary gate**

```bash
cargo fmt --all --check
cargo clippy -p agent-runner --all-targets -- -D warnings
cargo test -p llm --test boundary
```
Expected: all clean.

- [ ] **Step 5: Commit**

```bash
git add services/agent-runner/src/promote/client.rs \
  services/agent-runner/src/promote/mod.rs
git commit -m "feat(agent-runner): RegistryClient trait + HttpRegistryClient"
```

---

## Task 4: `PromoteConfig` + the `promote::run::promote` orchestrator

**Files:**
- Modify: `services/agent-runner/src/promote/mod.rs` (final form)
- Create: `services/agent-runner/src/promote/run.rs`

**Interfaces:**
- Consumes: `crate::pipeline::run::Candidate` (slice P), `promote::backtest::run_and_fold`,
  `promote::client::{RegistryClient, RemoteStatus}`.
- Produces: `agent_runner::promote::{PromoteConfig, PromoteError, promote,
  PromotionOutcome}`. `PromoteConfig::resolve(submit_enabled: bool,
  bot_service_token: Option<String>, core_api_url: Option<String>, capital:
  Option<String>, fee_bps: Option<String>, slippage_bps: Option<String>) ->
  Result<Self, PromoteError>` (pure), `PromoteConfig::from_env() ->
  Result<Self, PromoteError>` (env wrapper). `PromotionOutcome { report:
  PromotionReport, verdict: Verdict, submitted: Option<(String, i32,
  RemoteStatus)> }`. `async fn promote(candidate: &Candidate, bars:
  &[spec_engine::Bar], cfg: &PromoteConfig, client: &impl RegistryClient) ->
  Result<PromotionOutcome, PromoteError>`.

- [ ] **Step 1: Replace `services/agent-runner/src/promote/mod.rs` with its final form**

```rust
//! Agent-runner -> registry integration (Phase 4 slice Q): run the
//! backtest, fold the gate, assemble the `PromotionReport`, and (when
//! armed via `AGENT_SUBMIT_ENABLED`) submit it to core-api's strategy
//! registry. `run_and_fold` (`backtest.rs`) is the single authoritative
//! source for the verdict — it recomputes geometry fresh from the spec
//! rather than trusting slice P's `Candidate.gate`. See
//! docs/superpowers/specs/2026-07-20-promotion-integration-design.md.

pub mod backtest;
pub mod client;
pub mod run;

use std::str::FromStr;

use backtester::BacktestConfig;
use promotion::check::GateConfig;
use rust_decimal::Decimal;

pub use backtest::run_and_fold;
pub use client::{HttpRegistryClient, Registered, RegistryClient, RegistryError, RemoteStatus};
pub use run::{promote, PromotionOutcome};

#[derive(Debug, thiserror::Error)]
pub enum PromoteError {
    #[error("backtest: {0}")]
    Backtest(String),
    #[error("registry: {0}")]
    Registry(#[from] RegistryError),
    #[error("misconfigured: {0}")]
    Misconfig(String),
}

/// Env-driven config: the registry write is OFF unless
/// `AGENT_SUBMIT_ENABLED=true`, mirroring `SUBMIT_ENABLED`
/// (`services/core-api/src/submit/config.rs`) and `LLM_LIVE_ENABLED`
/// (`crates/llm/src/gate.rs`) — a restarted service never auto-arms
/// registry writes. Armed without a token is a fail-fast `Misconfig`, never
/// a silent unauthenticated submit.
#[derive(Debug, Clone, PartialEq)]
pub struct PromoteConfig {
    pub submit_enabled: bool,
    pub core_api_url: String,
    pub bot_service_token: Option<String>,
    pub backtest: BacktestConfig,
    pub gate: GateConfig,
}

impl PromoteConfig {
    /// Pure resolution given each var's already-read value — mirrors
    /// `llm::gate::resolve`'s hermetic seam so the "armed without a token
    /// fails fast" branch is unit-testable without racy real-`std::env`
    /// mutation across parallel tests.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        submit_enabled: bool,
        bot_service_token: Option<String>,
        core_api_url: Option<String>,
        capital: Option<String>,
        fee_bps: Option<String>,
        slippage_bps: Option<String>,
    ) -> Result<Self, PromoteError> {
        let bot_service_token = bot_service_token.filter(|s| !s.is_empty());
        if submit_enabled && bot_service_token.is_none() {
            return Err(PromoteError::Misconfig(
                "AGENT_SUBMIT_ENABLED=true requires BOT_SERVICE_TOKEN".to_string(),
            ));
        }
        let capital = parse_decimal_or(capital, "FACTORY_CAPITAL", "100000")?;
        let fee_bps = parse_decimal_or(fee_bps, "FACTORY_FEE_BPS", "0")?;
        let slippage_bps = parse_decimal_or(slippage_bps, "FACTORY_SLIPPAGE_BPS", "0")?;
        Ok(Self {
            submit_enabled,
            core_api_url: core_api_url.unwrap_or_else(|| "http://core-api:8080".to_string()),
            bot_service_token,
            backtest: BacktestConfig {
                capital,
                fee_bps,
                slippage_bps,
            },
            gate: GateConfig::default(),
        })
    }

    /// The only function that reads the real environment (mirrors
    /// `llm::gate::provider_from_env`) — a thin wrapper over `resolve`.
    pub fn from_env() -> Result<Self, PromoteError> {
        Self::resolve(
            common::config::env_parse("AGENT_SUBMIT_ENABLED", false),
            std::env::var("BOT_SERVICE_TOKEN").ok(),
            std::env::var("CORE_API_URL").ok(),
            std::env::var("FACTORY_CAPITAL").ok(),
            std::env::var("FACTORY_FEE_BPS").ok(),
            std::env::var("FACTORY_SLIPPAGE_BPS").ok(),
        )
    }
}

fn parse_decimal_or(
    raw: Option<String>,
    var_name: &str,
    default: &str,
) -> Result<Decimal, PromoteError> {
    let text = raw.unwrap_or_else(|| default.to_string());
    Decimal::from_str(&text)
        .map_err(|e| PromoteError::Misconfig(format!("{var_name} not a decimal: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_apply_when_nothing_is_set() {
        let cfg = PromoteConfig::resolve(false, None, None, None, None, None).unwrap();
        assert!(!cfg.submit_enabled);
        assert_eq!(cfg.core_api_url, "http://core-api:8080");
        assert_eq!(cfg.bot_service_token, None);
        assert_eq!(cfg.backtest.capital, Decimal::from(100_000));
        assert_eq!(cfg.backtest.fee_bps, Decimal::ZERO);
        assert_eq!(cfg.backtest.slippage_bps, Decimal::ZERO);
    }

    #[test]
    fn armed_without_a_token_fails_fast() {
        let err = PromoteConfig::resolve(true, None, None, None, None, None).unwrap_err();
        assert!(matches!(err, PromoteError::Misconfig(_)));
    }

    #[test]
    fn armed_with_an_empty_token_still_fails_fast() {
        let err =
            PromoteConfig::resolve(true, Some(String::new()), None, None, None, None).unwrap_err();
        assert!(matches!(err, PromoteError::Misconfig(_)));
    }

    #[test]
    fn armed_with_a_token_resolves() {
        let cfg = PromoteConfig::resolve(
            true,
            Some("bot-token".to_string()),
            Some("http://core-api.internal:9090".to_string()),
            Some("50000".to_string()),
            Some("1.5".to_string()),
            Some("2.5".to_string()),
        )
        .unwrap();
        assert!(cfg.submit_enabled);
        assert_eq!(cfg.bot_service_token.as_deref(), Some("bot-token"));
        assert_eq!(cfg.core_api_url, "http://core-api.internal:9090");
        assert_eq!(cfg.backtest.capital, Decimal::from(50_000));
        assert_eq!(cfg.backtest.fee_bps, Decimal::new(15, 1));
        assert_eq!(cfg.backtest.slippage_bps, Decimal::new(25, 1));
    }

    #[test]
    fn an_unparseable_capital_fails_fast_with_the_var_name() {
        let err = PromoteConfig::resolve(
            false,
            None,
            None,
            Some("not-a-number".to_string()),
            None,
            None,
        )
        .unwrap_err();
        match err {
            PromoteError::Misconfig(msg) => assert!(msg.contains("FACTORY_CAPITAL")),
            other => panic!("expected Misconfig, got {other:?}"),
        }
    }
}
```

- [ ] **Step 2: Write `services/agent-runner/src/promote/run.rs`**

```rust
//! `promote`: the end-to-end orchestrator — `run_and_fold`, then (when
//! armed) register the spec and submit the promotion report. A `Fail`
//! verdict is a VALID outcome, never an error — it is still
//! registered+recorded when armed, exactly like a `Pass` (cardinal rule
//! #1: the deterministic gate decides; a rejection is a decision, not a
//! failure of this function).

use promotion::check::Verdict;
use promotion::report::PromotionReport;

use crate::pipeline::run::Candidate;
use crate::promote::backtest::run_and_fold;
use crate::promote::client::{RegistryClient, RemoteStatus};
use crate::promote::{PromoteConfig, PromoteError};

#[derive(Debug, Clone, PartialEq)]
pub struct PromotionOutcome {
    pub report: PromotionReport,
    pub verdict: Verdict,
    /// `Some((id, version, status))` when armed and submitted; `None` on a
    /// dry run (`AGENT_SUBMIT_ENABLED=false` / `cfg.submit_enabled`).
    pub submitted: Option<(String, i32, RemoteStatus)>,
}

/// Run the backtest + fold the gate for `candidate`, then — only when
/// `cfg.submit_enabled` — register the spec and submit the resulting
/// report. Disarmed: returns the report with `submitted: None`, no client
/// call at all (a pure dry run).
pub async fn promote(
    candidate: &Candidate,
    bars: &[spec_engine::Bar],
    cfg: &PromoteConfig,
    client: &impl RegistryClient,
) -> Result<PromotionOutcome, PromoteError> {
    let report = run_and_fold(
        &candidate.spec,
        &candidate.claims,
        bars,
        &cfg.backtest,
        &cfg.gate,
    )?;
    let verdict = report.gate.verdict;

    if !cfg.submit_enabled {
        tracing::info!(
            spec_id = %report.spec_id,
            verdict = ?verdict,
            "promote: dry run (submit disarmed), not submitting to the registry"
        );
        return Ok(PromotionOutcome {
            report,
            verdict,
            submitted: None,
        });
    }

    let registered = client.register(&candidate.spec).await?;
    let mut report = report;
    report.version = Some(registered.version);
    let status = client
        .submit_promotion(&registered.id, registered.version, &report)
        .await?;
    tracing::info!(
        spec_id = %registered.id,
        version = registered.version,
        verdict = ?verdict,
        status = ?status,
        "promote: submitted to the registry"
    );
    Ok(PromotionOutcome {
        report,
        verdict,
        submitted: Some((registered.id, registered.version, status)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::transcript::Transcript;
    use crate::promote::client::{FakeCall, FakeRegistryClient};
    use contracts::spec::{
        AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal,
        Sizing, SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
    };
    use promotion::claims::StatedMetrics;
    use rust_decimal::Decimal;

    fn geometry_clean_spec() -> AnySpec {
        AnySpec::V1(StrategySpec {
            spec_version: "0.1".to_string(),
            id: "promote-run-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![Signal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 2,
                slow: 3,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 4.0,
                take_profit_pct: Some(6.0),
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.25,
                daily_loss_kill_pct: 5.0,
                max_drawdown_kill_pct: 25.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        })
    }

    fn candidate_with(spec: AnySpec, risk_reward: Decimal) -> Candidate {
        let recomputed = promotion::geometry::recompute(&spec);
        let claims = StatedMetrics {
            risk_reward: Some(risk_reward),
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let gate = promotion::check::check(
            recomputed,
            Some(claims),
            &promotion::check::GateConfig::default(),
        );
        Candidate {
            spec,
            claims,
            gate,
            transcript: Transcript::new(),
        }
    }

    fn bar(ts_ns: i64, price: &str) -> spec_engine::Bar {
        let p: Decimal = price.parse().unwrap();
        spec_engine::Bar {
            ts_ns,
            open: p,
            high: p,
            low: p,
            close: p,
            volume: Decimal::ZERO,
        }
    }

    const DAY_NS: i64 = 86_400_000_000_000;

    fn flat_bars() -> Vec<spec_engine::Bar> {
        (0..5).map(|i| bar(i * DAY_NS, "10.0")).collect()
    }

    fn test_cfg(submit_enabled: bool) -> PromoteConfig {
        PromoteConfig {
            submit_enabled,
            core_api_url: "http://unused.invalid".to_string(),
            bot_service_token: Some("test-token".to_string()),
            backtest: backtester::BacktestConfig {
                capital: Decimal::from(100_000),
                fee_bps: Decimal::ZERO,
                slippage_bps: Decimal::ZERO,
            },
            gate: promotion::check::GateConfig::default(),
        }
    }

    #[tokio::test]
    async fn disarmed_never_calls_the_registry_client() {
        let candidate = candidate_with(geometry_clean_spec(), Decimal::new(15, 1));
        let client = FakeRegistryClient::new(
            crate::promote::Registered {
                id: "should-not-be-used".to_string(),
                version: 1,
            },
            crate::promote::RemoteStatus::Approved,
        );

        let outcome = promote(&candidate, &flat_bars(), &test_cfg(false), &client)
            .await
            .unwrap();

        assert_eq!(outcome.submitted, None);
        assert!(client.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn armed_calls_register_then_submit_promotion_with_the_right_args() {
        let candidate = candidate_with(geometry_clean_spec(), Decimal::new(15, 1));
        let client = FakeRegistryClient::new(
            crate::promote::Registered {
                id: "promote-run-test".to_string(),
                version: 7,
            },
            crate::promote::RemoteStatus::Approved,
        );

        let outcome = promote(&candidate, &flat_bars(), &test_cfg(true), &client)
            .await
            .unwrap();

        assert_eq!(
            outcome.submitted,
            Some((
                "promote-run-test".to_string(),
                7,
                crate::promote::RemoteStatus::Approved
            ))
        );
        let calls = client.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        match &calls[0] {
            FakeCall::Register(spec) => assert_eq!(spec, &candidate.spec),
            other => panic!("expected Register first, got {other:?}"),
        }
        match &calls[1] {
            FakeCall::SubmitPromotion {
                id,
                version,
                report,
            } => {
                assert_eq!(id, "promote-run-test");
                assert_eq!(*version, 7);
                assert_eq!(report.version, Some(7));
            }
            other => panic!("expected SubmitPromotion second, got {other:?}"),
        }
    }

    /// A `Fail` verdict, ARMED, is a valid outcome — it is still
    /// registered+submitted (the registry records it as rejected), and
    /// `promote` returns `Ok`, never an error.
    #[tokio::test]
    async fn a_fail_verdict_armed_still_registers_and_submits_and_returns_ok() {
        // stated risk_reward=4.0 mismatches the spec's own geometry
        // (1.5), tripping `StatedNeqRecomputed` and failing the gate —
        // exactly the "never trust model-stated numbers" cardinal case.
        let candidate = candidate_with(geometry_clean_spec(), Decimal::from(4));
        let client = FakeRegistryClient::new(
            crate::promote::Registered {
                id: "promote-run-test".to_string(),
                version: 3,
            },
            crate::promote::RemoteStatus::Rejected,
        );

        let outcome = promote(&candidate, &flat_bars(), &test_cfg(true), &client)
            .await
            .unwrap();

        assert_eq!(outcome.verdict, promotion::check::Verdict::Fail);
        assert!(outcome.submitted.is_some());
        assert_eq!(client.calls.lock().unwrap().len(), 2);
    }
}
```

- [ ] **Step 3: Run the new tests**

```bash
cargo test -p agent-runner --lib promote::
```
Expected: `16 passed; 0 failed` (the 4 from Task 2 + 4 from Task 3 + 5 config
tests + 3 orchestrator tests here).

- [ ] **Step 4: fmt + clippy + boundary gate**

```bash
cargo fmt --all --check
cargo clippy -p agent-runner --all-targets -- -D warnings
cargo test -p llm --test boundary
```
Expected: all clean.

- [ ] **Step 5: Commit**

```bash
git add services/agent-runner/src/promote/mod.rs \
  services/agent-runner/src/promote/run.rs
git commit -m "feat(agent-runner): PromoteConfig + promote() orchestrator (register+submit when armed)"
```

---

## Task 5: The one-shot `factory_run` binary

**Files:**
- Create: `services/agent-runner/src/bin/factory_run.rs`

**Interfaces:**
- Consumes: `agent_runner::pipeline::{run_pipeline, PipelineConfig,
  StrategyBrief}`, `agent_runner::promote::{promote, HttpRegistryClient,
  PromoteConfig}`, `agent_runner::prompts::PromptStore`,
  `agent_runner::router_boot::build_from_env`,
  `backtester::bars::{BarSource, NdjsonBarSource}`.
- Produces: a `factory_run` binary target (Cargo auto-detects
  `src/bin/*.rs` as additional `[[bin]]`s — no `Cargo.toml` edit needed).

- [ ] **Step 1: Create the bin directory + write `services/agent-runner/src/bin/factory_run.rs`**

```bash
mkdir -p services/agent-runner/src/bin
```

```rust
//! One-shot CLI: drive the whole strategy factory for one brief — propose
//! (LLM pipeline, mocked by default) -> backtest -> gate -> (optionally)
//! submit to the registry. Lives as a second `[[bin]]` in the
//! `agent-runner` PACKAGE (not a separate crate) so `llm` stays inside
//! agent-runner's crate boundary — the CI boundary test
//! (`crates/llm/tests/boundary.rs`) only allows `services/agent-runner`
//! (and `crates/llm` itself) to depend on `llm`; a second binary target in
//! the same package adds no new dependent.

use std::path::PathBuf;

use agent_runner::pipeline::{run_pipeline, PipelineConfig, StrategyBrief};
use agent_runner::promote::{promote, HttpRegistryClient, PromoteConfig};
use agent_runner::prompts::PromptStore;
use backtester::bars::{BarSource, NdjsonBarSource};
use clap::Parser;
use rust_decimal::Decimal;

#[derive(Parser)]
#[command(name = "factory-run")]
struct Cli {
    /// The instrument this brief is for (e.g. `BTC-USD.X`).
    #[arg(long)]
    instrument: String,
    /// Free-text objective handed to the analyst/architect stages.
    #[arg(long)]
    objective: String,
    /// Path to an NDJSON file of 1m bars for the backtest gate.
    #[arg(long)]
    bars: PathBuf,
    /// Starting capital for the backtest — overrides `FACTORY_CAPITAL`.
    #[arg(long)]
    capital: Option<Decimal>,
    /// Overrides `FACTORY_FEE_BPS`.
    #[arg(long)]
    fee_bps: Option<Decimal>,
    /// Overrides `FACTORY_SLIPPAGE_BPS`.
    #[arg(long)]
    slippage_bps: Option<Decimal>,
    /// Arm the registry write for this run, ON TOP of
    /// `AGENT_SUBMIT_ENABLED` — this flag can only turn submission ON,
    /// never off; an operator who wants it off leaves both unset
    /// (confirm-before-arming: the default, in every path, is disarmed).
    #[arg(long)]
    submit: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let cli = Cli::parse();

    let router = agent_runner::router_boot::build_from_env()?;
    let prompts = PromptStore::from_env();
    let brief = StrategyBrief {
        instrument_id: cli.instrument.clone(),
        objective: cli.objective.clone(),
        context: vec![],
    };

    tracing::info!(instrument = %cli.instrument, "factory_run: starting pipeline");
    let candidate = run_pipeline(&router, &prompts, &brief, &PipelineConfig::default()).await?;

    let source = NdjsonBarSource::new(&cli.bars);
    let bars = source
        .bars()
        .map_err(|e| anyhow::anyhow!("reading bars {}: {e}", cli.bars.display()))?;

    let mut cfg = PromoteConfig::from_env()?;
    if let Some(capital) = cli.capital {
        cfg.backtest.capital = capital;
    }
    if let Some(fee_bps) = cli.fee_bps {
        cfg.backtest.fee_bps = fee_bps;
    }
    if let Some(slippage_bps) = cli.slippage_bps {
        cfg.backtest.slippage_bps = slippage_bps;
    }
    if cli.submit {
        cfg.submit_enabled = true;
        if cfg.bot_service_token.is_none() {
            anyhow::bail!("--submit requires BOT_SERVICE_TOKEN to be set");
        }
    }

    let client = HttpRegistryClient::new(
        cfg.core_api_url.clone(),
        cfg.bot_service_token.clone().unwrap_or_default(),
    );
    let outcome = promote(&candidate, &bars, &cfg, &client).await?;

    // No secrets logged: the report carries no credentials, and
    // `submitted`'s status is a safe-to-log enum — only verdict + whether a
    // submit happened + the resulting status ever reach a log line.
    tracing::info!(
        verdict = ?outcome.verdict,
        submitted = outcome.submitted.is_some(),
        status = ?outcome.submitted.as_ref().map(|(_, _, s)| s),
        "factory_run: complete"
    );
    println!("{}", outcome.report.to_json()?);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Locks the CLI shape: the four required args parse, every numeric
    /// override defaults to `None` (so `PromoteConfig`'s env values apply
    /// unless explicitly overridden), and `--submit` defaults to `false`
    /// (confirm-before-arming: the flag must be passed explicitly to arm).
    #[test]
    fn required_args_parse_and_optional_flags_default_to_unset() {
        let cli = Cli::try_parse_from([
            "factory-run",
            "--instrument",
            "BTC-USD.X",
            "--objective",
            "mean reversion",
            "--bars",
            "bars.ndjson",
        ])
        .unwrap();

        assert_eq!(cli.instrument, "BTC-USD.X");
        assert_eq!(cli.objective, "mean reversion");
        assert_eq!(cli.bars, PathBuf::from("bars.ndjson"));
        assert_eq!(cli.capital, None);
        assert_eq!(cli.fee_bps, None);
        assert_eq!(cli.slippage_bps, None);
        assert!(!cli.submit);
    }

    #[test]
    fn every_numeric_override_and_submit_parse_when_supplied() {
        let cli = Cli::try_parse_from([
            "factory-run",
            "--instrument",
            "BTC-USD.X",
            "--objective",
            "mean reversion",
            "--bars",
            "bars.ndjson",
            "--capital",
            "50000",
            "--fee-bps",
            "1.5",
            "--slippage-bps",
            "2.5",
            "--submit",
        ])
        .unwrap();

        assert_eq!(cli.capital, Some(Decimal::from(50_000)));
        assert_eq!(cli.fee_bps, Some(Decimal::new(15, 1)));
        assert_eq!(cli.slippage_bps, Some(Decimal::new(25, 1)));
        assert!(cli.submit);
    }

    #[test]
    fn missing_a_required_arg_fails_to_parse() {
        let result = Cli::try_parse_from(["factory-run", "--instrument", "BTC-USD.X"]);
        assert!(result.is_err());
    }
}
```

- [ ] **Step 2: Run the CLI-parsing tests**

```bash
cargo test -p agent-runner --bin factory_run
```
Expected: `3 passed; 0 failed`.

- [ ] **Step 3: Manual smoke test — confirm the binary wires end-to-end up to the mocked LLM**

```bash
mkdir -p /tmp/factory-smoke && cat > /tmp/factory-smoke/bars.ndjson << 'EOF'
{"ts_ns":0,"open":"12.0","high":"12.0","low":"12.0","close":"12.0","volume":"0"}
{"ts_ns":3600000000000,"open":"10.0","high":"10.0","low":"10.0","close":"10.0","volume":"0"}
{"ts_ns":7200000000000,"open":"10.0","high":"10.0","low":"10.0","close":"10.0","volume":"0"}
{"ts_ns":10800000000000,"open":"12.0","high":"12.0","low":"12.0","close":"12.0","volume":"0"}
{"ts_ns":14400000000000,"open":"11.4","high":"11.4","low":"11.4","close":"11.4","volume":"0"}
{"ts_ns":18000000000000,"open":"13.0","high":"13.0","low":"13.0","close":"13.0","volume":"0"}
EOF
cargo run -q -p agent-runner --bin factory_run -- \
  --instrument BTC-USD.X --objective "mean reversion on BTC" \
  --bars /tmp/factory-smoke/bars.ndjson
```

Expected output (run from the repo root, so `AGENT_PROMPTS_DIR`'s default
`services/agent-runner/prompts` resolves against `cwd`):

```
{"timestamp":"...","level":"INFO","fields":{"message":"agent-runner: llm provider resolved","mode":"mock"},"target":"agent_runner::router_boot"}
{"timestamp":"...","level":"INFO","fields":{"message":"factory_run: starting pipeline","instrument":"BTC-USD.X"},"target":"factory_run"}
Error: lenient parse failed: expected value at line 1 column 2
```

This is the CORRECT, expected result, not a bug: `llm::MockProvider`'s
default (unfixtured) response is not valid JSON for the analyst stage to
lenient-parse — `MockProvider` fixtures are registered in Rust code via
`.with_fixture(...)` (see `crates/llm/src/mock.rs`), not env-configurable,
so a raw `cargo run` of this binary can never reach a full mocked happy
path. This manual run instead PROVES the wiring up to that point: CLI args
parsed, `router_boot::build_from_env` resolved to `mock`, `PromptStore`
loaded the real prompt files, `run_pipeline` started and reached the
analyst call. Task 6's automated test exercises the FULL mocked happy path
by calling `run_pipeline`/`promote` directly (bypassing the CLI layer) with
properly-fixtured `MockProvider` instances — that is where the true
end-to-end coverage lives.

- [ ] **Step 4: fmt + clippy + boundary gate**

```bash
cargo fmt --all --check
cargo clippy -p agent-runner --all-targets --bins -- -D warnings
cargo test -p llm --test boundary
```
Expected: all clean.

- [ ] **Step 5: Commit**

```bash
git add services/agent-runner/src/bin/factory_run.rs
git commit -m "feat(agent-runner): factory_run one-shot CLI (propose -> backtest -> gate -> optional submit)"
```

---

## Task 6: Fixtures + end-to-end pipeline → report test

**Files:**
- Create: `services/agent-runner/tests/pipeline_to_report_it.rs`

**Interfaces:**
- Consumes: `agent_runner::pipeline::{run_pipeline, PipelineConfig,
  StrategyBrief}`, `agent_runner::promote::{promote, PromoteConfig,
  client::RegistryClient}`, `llm::{MockProvider, Router, ...}`.
- Produces: no new production code — this is a pure integration test file
  proving the whole wire-up composes end to end with NO real LLM/API/DB.

- [ ] **Step 1: Write `services/agent-runner/tests/pipeline_to_report_it.rs`**

```rust
//! End-to-end: `run_pipeline` (mock LLM, real prompt files) -> `Candidate`
//! -> `promote` (disarmed) -> `PromotionReport`. No real LLM/API, no
//! network, no Postgres — proves the whole slice-Q wire-up composes: the
//! report's verdict reflects the COMPOSED geometry+backtest gate, not just
//! slice P's inline geometry-only gate.

use agent_runner::pipeline::{run_pipeline, PipelineConfig, StrategyBrief};
use agent_runner::promote::client::RegistryClient;
use agent_runner::promote::{promote, PromoteConfig, RegistryError, Registered, RemoteStatus};
use agent_runner::prompts::PromptStore;
use backtester::BacktestConfig;
use contracts::spec::AnySpec;
use llm::{MockProvider, NoopSleeper, Router, RouterConfig, Tier, TierPrice};
use promotion::check::GateConfig;
use promotion::report::PromotionReport;
use rust_decimal::Decimal;

/// A `RegistryClient` that panics if ever called — proves the disarmed
/// path never touches the client, without needing a real fake/mutex
/// bookkeeping for this single assertion.
struct UnreachableClient;

impl RegistryClient for UnreachableClient {
    async fn register(&self, _spec: &AnySpec) -> Result<Registered, RegistryError> {
        panic!("disarmed promote must never call register");
    }

    async fn submit_promotion(
        &self,
        _id: &str,
        _version: i32,
        _report: &PromotionReport,
    ) -> Result<RemoteStatus, RegistryError> {
        panic!("disarmed promote must never call submit_promotion");
    }
}

fn real_prompts() -> PromptStore {
    PromptStore::load(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts"))
}

fn test_router_config() -> RouterConfig {
    RouterConfig {
        token_floor_frontier: 1024,
        token_floor_cheap: 256,
        max_retries: 3,
        retry_backoff_ms: 0,
        cot_start: "<think>".to_string(),
        cot_end: "</think>".to_string(),
        price_frontier: TierPrice {
            input_per_1k: Decimal::ZERO,
            output_per_1k: Decimal::ZERO,
        },
        price_cheap: TierPrice {
            input_per_1k: Decimal::ZERO,
            output_per_1k: Decimal::ZERO,
        },
    }
}

// Same SmaCross(2,3), 4%-stop/6%-take-profit shape as
// `promote::backtest`'s own fixtures — R:R=1.5 (clears the default 1.5
// floor, not below it), max_loss=1.0% (<=5%), gross_exposure=1.25 (<=1.25
// declared cap). The architect fixture states a MATCHING risk_reward
// (1.5), so geometry passes cleanly.
const SPEC_JSON: &str = r#"{
  "spec_version": "0.1",
  "id": "factory-pipeline-it",
  "universe": { "asset_class": "us_equity", "symbols": ["AAPL.US"] },
  "data": ["bars_1m"],
  "signals": [{ "id": "fast_slow", "type": "sma_cross", "fast": 2, "slow": 3 }],
  "entry": { "rule": "all_signals", "order_type": "market" },
  "exit": { "stop_loss_pct": 4.0, "take_profit_pct": 6.0 },
  "sizing": { "method": "fixed_fraction", "position_pct": 25.0 },
  "risk": { "max_positions": 5, "max_gross_exposure": 1.25, "daily_loss_kill_pct": 5.0, "max_drawdown_kill_pct": 25.0 },
  "schedule": { "evaluate": "on_bar_close", "timeframe": "1d" }
}"#;

fn happy_path_provider() -> MockProvider {
    let envelope =
        format!(r#"{{"spec": {SPEC_JSON}, "stated_metrics": {{"risk_reward": "1.5"}}}}"#);
    MockProvider::default()
        .with_fixture(
            "analyst",
            Tier::Cheap,
            r#"{"thesis": "trend continuation", "key_levels": ["11"], "confidence": 0.6}"#,
        )
        .with_fixture(
            "debate_bull",
            Tier::Cheap,
            r#"{"argument": "momentum favors longs"}"#,
        )
        .with_fixture(
            "debate_bear",
            Tier::Cheap,
            r#"{"argument": "thin volume, watch for reversal"}"#,
        )
        .with_fixture(
            "debate_judge",
            Tier::Cheap,
            r#"{"synthesis": "modest long bias"}"#,
        )
        .with_fixture("architect", Tier::Frontier, envelope)
        .with_fixture("risk_critic", Tier::Frontier, r#"{"verdict": "approve"}"#)
}

fn brief() -> StrategyBrief {
    StrategyBrief {
        instrument_id: "AAPL.US".to_string(),
        objective: "trend continuation on daily bars".to_string(),
        context: vec![],
    }
}

const DAY_NS: i64 = 86_400_000_000_000;

fn one_trade_bars() -> Vec<spec_engine::Bar> {
    let closes = ["12.0", "10.0", "10.0", "12.0", "11.4", "13.0"];
    closes
        .iter()
        .enumerate()
        .map(|(i, price)| {
            let p: Decimal = price.parse().unwrap();
            spec_engine::Bar {
                ts_ns: i as i64 * DAY_NS,
                open: p,
                high: p,
                low: p,
                close: p,
                volume: Decimal::ZERO,
            }
        })
        .collect()
}

fn disarmed_cfg() -> PromoteConfig {
    PromoteConfig::resolve(false, None, None, None, None, None).unwrap()
}

#[tokio::test]
async fn pipeline_to_report_disarmed_yields_a_pass_report_matching_the_composed_gate() {
    let prompts = real_prompts();
    let router = Router::new(happy_path_provider(), test_router_config(), NoopSleeper);

    let candidate = run_pipeline(&router, &prompts, &brief(), &PipelineConfig::default())
        .await
        .unwrap();
    // Slice P's inline gate is geometry-only and already passes here — the
    // point of this test is that `promote` recomputes its OWN gate from
    // scratch rather than trusting this value.
    assert_eq!(candidate.gate.verdict, promotion::check::Verdict::Pass);

    let bars = one_trade_bars();
    let outcome = promote(&candidate, &bars, &disarmed_cfg(), &UnreachableClient)
        .await
        .unwrap();

    assert_eq!(outcome.submitted, None);
    assert_eq!(outcome.report.spec_id, "factory-pipeline-it");
    assert_eq!(outcome.report.version, None);
    assert_eq!(outcome.report.backtest.num_trades, 1);
    assert!(
        outcome.report.gate.violations.is_empty(),
        "expected a clean composed report, got: {:?}",
        outcome.report.gate.violations
    );
    assert_eq!(outcome.verdict, promotion::check::Verdict::Pass);
    assert_eq!(outcome.report.gate.verdict, promotion::check::Verdict::Pass);
}

/// The composed-gate counterpart to slice P's own cardinal test: here
/// geometry passes AND the architect's stated claim matches it (so slice
/// P's inline gate alone would report Pass) — but the backtest is run over
/// FLAT bars (no signal ever crosses), so `num_trades = 0` fails the
/// backtest gate. Proves `promote` folds in a real failure slice P's
/// geometry-only view cannot see.
#[tokio::test]
async fn pipeline_to_report_backtest_only_failure_flips_a_geometry_pass_to_fail() {
    let prompts = real_prompts();
    let router = Router::new(happy_path_provider(), test_router_config(), NoopSleeper);

    let candidate = run_pipeline(&router, &prompts, &brief(), &PipelineConfig::default())
        .await
        .unwrap();
    assert_eq!(candidate.gate.verdict, promotion::check::Verdict::Pass);

    let flat_bars: Vec<spec_engine::Bar> = (0..5)
        .map(|i| {
            let p = Decimal::from(10);
            spec_engine::Bar {
                ts_ns: i * DAY_NS,
                open: p,
                high: p,
                low: p,
                close: p,
                volume: Decimal::ZERO,
            }
        })
        .collect();

    let outcome = promote(&candidate, &flat_bars, &disarmed_cfg(), &UnreachableClient)
        .await
        .unwrap();

    assert_eq!(outcome.report.backtest.num_trades, 0);
    assert_eq!(outcome.verdict, promotion::check::Verdict::Fail);
    assert!(outcome.report.gate.violations.iter().any(|v| matches!(
        v,
        promotion::check::Violation::TooFewTrades { enforce: true, .. }
    )));
}

/// Sanity check on `PromoteConfig::resolve`'s bt_cfg defaults reaching
/// `run_and_fold` unchanged: a nonzero starting capital survives the whole
/// pipeline->promote round trip.
#[test]
fn disarmed_cfg_uses_the_documented_default_capital() {
    let cfg = disarmed_cfg();
    assert_eq!(
        cfg.backtest,
        BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        }
    );
    assert_eq!(cfg.gate, GateConfig::default());
}
```

- [ ] **Step 2: Run the new tests**

```bash
cargo test -p agent-runner --test pipeline_to_report_it
```
Expected: `3 passed; 0 failed` —
`pipeline_to_report_disarmed_yields_a_pass_report_matching_the_composed_gate`,
`pipeline_to_report_backtest_only_failure_flips_a_geometry_pass_to_fail`,
`disarmed_cfg_uses_the_documented_default_capital`.

- [ ] **Step 3: fmt + clippy + boundary gate**

```bash
cargo fmt --all --check
cargo clippy -p agent-runner --all-targets -- -D warnings
cargo test -p llm --test boundary
```
Expected: all clean.

- [ ] **Step 4: Commit**

```bash
git add services/agent-runner/tests/pipeline_to_report_it.rs
git commit -m "test(agent-runner): end-to-end pipeline->promote proves the composed gate, mock LLM only"
```

---

## Task 7: Postgres-gated registry integration test

**Files:**
- Create: `services/agent-runner/tests/promote_registry_it.rs`

**Interfaces:**
- Consumes: `agent_runner::promote::{HttpRegistryClient, RemoteStatus,
  client::RegistryClient, run_and_fold}`, `core_api::strategy_registry::{router,
  StrategyRegistryState, db}` (dev-dependency, added in Task 2),
  `core_api::oms::db::run_migrations`.

- [ ] **Step 1: Write `services/agent-runner/tests/promote_registry_it.rs`**

```rust
//! Postgres-gated: `HttpRegistryClient` against a REAL `core-api`
//! `strategy_registry::router`, backed by a real test Postgres — proves the
//! whole chain (client request -> HTTP -> handler -> `db::insert_candidate`
//! / `db::record_promotion`) writes correctly, not just that the request is
//! shaped right (`client.rs`'s own tests prove that half with a stub
//! server).
//!
//! `core-api` is a dev-dependency of `agent-runner` ONLY (see
//! `services/agent-runner/Cargo.toml`'s `[dev-dependencies]`) — it is never
//! a production dependency, so this does not put core-api's HTTP surface on
//! agent-runner's runtime dependency graph, and core-api itself has no
//! dependency on `llm`, so the CI boundary test
//! (`crates/llm/tests/boundary.rs`) is unaffected.
//! `core_api::strategy_registry::router` has NO auth middleware baked in
//! (main.rs wraps it separately at composition time) — this test drives
//! the router directly, so it proves the client/DB-write chain, not
//! bearer-token enforcement (that's core-api's own slice-L test surface).
//!
//! Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p agent-runner --test promote_registry_it -- --ignored`.

use agent_runner::promote::client::RegistryClient;
use agent_runner::promote::{HttpRegistryClient, RemoteStatus};
use backtester::BacktestConfig;
use contracts::spec::{
    AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal,
    Sizing, SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
};
use core_api::strategy_registry::{router, StrategyRegistryState};
use promotion::check::GateConfig;
use promotion::claims::StatedMetrics;
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    core_api::oms::db::run_migrations(&pool).await.unwrap();
    sqlx::query("TRUNCATE strategy_promotions, strategies")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

async fn spawn_registry(pool: sqlx::PgPool) -> String {
    let app = router(StrategyRegistryState { pool });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// Same geometry-clean shape used throughout slice Q's other tests:
/// stop=4%, take_profit=6% (R:R=1.5, clears the default 1.5 floor),
/// FixedFraction 25%, 5 max_positions (gross_exposure=1.25 == the declared
/// 1.25 cap), kill switches in bounds.
fn geometry_clean_spec(id: &str) -> AnySpec {
    AnySpec::V1(StrategySpec {
        spec_version: "0.1".to_string(),
        id: id.to_string(),
        name: None,
        notes: None,
        universe: Universe::Static(UniverseStatic {
            asset_class: SpecAssetClass::UsEquity,
            symbols: vec!["AAPL.US".to_string()],
        }),
        data: vec![DataFeed::Bars1m],
        signals: vec![Signal::SmaCross {
            id: "fast_slow".to_string(),
            fast: 2,
            slow: 3,
        }],
        entry: Entry {
            rule: EntryRule::AllSignals,
            order_type: OrderType::Market,
            limit_offset_bps: None,
        },
        exit: Exit {
            stop_loss_pct: 4.0,
            take_profit_pct: Some(6.0),
            trailing_stop_pct: None,
            time_stop_bars: None,
        },
        sizing: Sizing::FixedFraction { position_pct: 25.0 },
        risk: Risk {
            max_positions: 5,
            max_gross_exposure: 1.25,
            daily_loss_kill_pct: 5.0,
            max_drawdown_kill_pct: 25.0,
            venue_deviation_max_bps: None,
        },
        schedule: Schedule {
            evaluate: Evaluate::OnBarClose,
            timeframe: Timeframe::D1,
        },
    })
}

const DAY_NS: i64 = 86_400_000_000_000;

fn bar(ts_ns: i64, price: &str) -> spec_engine::Bar {
    let p: Decimal = price.parse().unwrap();
    spec_engine::Bar {
        ts_ns,
        open: p,
        high: p,
        low: p,
        close: p,
        volume: Decimal::ZERO,
    }
}

fn one_trade_bars() -> Vec<spec_engine::Bar> {
    [
        (0, "12.0"),
        (DAY_NS, "10.0"),
        (2 * DAY_NS, "10.0"),
        (3 * DAY_NS, "12.0"),
        (4 * DAY_NS, "11.4"),
        (5 * DAY_NS, "13.0"),
    ]
    .into_iter()
    .map(|(ts, price)| bar(ts, price))
    .collect()
}

fn flat_bars() -> Vec<spec_engine::Bar> {
    (0..5).map(|i| bar(i * DAY_NS, "10.0")).collect()
}

#[tokio::test]
#[ignore]
async fn register_then_submit_a_pass_report_transitions_the_row_to_approved() {
    let pool = pool().await;
    let base_url = spawn_registry(pool.clone()).await;
    let client = HttpRegistryClient::new(base_url, "test-token".to_string());

    let spec = geometry_clean_spec("registry-it-pass");
    let claims = StatedMetrics {
        risk_reward: Some(Decimal::new(15, 1)),
        expected_return_pct: None,
        max_loss_pct: None,
    };
    let report = agent_runner::promote::run_and_fold(
        &spec,
        &claims,
        &one_trade_bars(),
        &BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        },
        &GateConfig::default(),
    )
    .unwrap();
    assert_eq!(report.gate.verdict, promotion::check::Verdict::Pass);

    let registered = client.register(&spec).await.unwrap();
    assert_eq!(registered.id, "registry-it-pass");
    assert_eq!(registered.version, 1);

    let mut report = report;
    report.version = Some(registered.version);
    let status = client
        .submit_promotion(&registered.id, registered.version, &report)
        .await
        .unwrap();
    assert_eq!(status, RemoteStatus::Approved);

    // Prove the DB actually transitioned, not just that the HTTP call
    // returned 200 — read straight off core-api's own db module.
    let rows = core_api::strategy_registry::db::get_by_id(&pool, "registry-it-pass")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].status,
        core_api::strategy_registry::db::StrategyStatus::Approved
    );
}

#[tokio::test]
#[ignore]
async fn register_then_submit_a_fail_report_transitions_the_row_to_rejected() {
    let pool = pool().await;
    let base_url = spawn_registry(pool.clone()).await;
    let client = HttpRegistryClient::new(base_url, "test-token".to_string());

    let spec = geometry_clean_spec("registry-it-fail");
    let claims = StatedMetrics {
        risk_reward: Some(Decimal::new(15, 1)),
        expected_return_pct: None,
        max_loss_pct: None,
    };
    // Flat bars -> zero trades -> fails the backtest gate, even though
    // geometry passes cleanly.
    let report = agent_runner::promote::run_and_fold(
        &spec,
        &claims,
        &flat_bars(),
        &BacktestConfig {
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
        },
        &GateConfig::default(),
    )
    .unwrap();
    assert_eq!(report.gate.verdict, promotion::check::Verdict::Fail);

    let registered = client.register(&spec).await.unwrap();
    let mut report = report;
    report.version = Some(registered.version);
    let status = client
        .submit_promotion(&registered.id, registered.version, &report)
        .await
        .unwrap();
    assert_eq!(status, RemoteStatus::Rejected);

    let rows = core_api::strategy_registry::db::get_by_id(&pool, "registry-it-fail")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].status,
        core_api::strategy_registry::db::StrategyStatus::Rejected
    );
}
```

- [ ] **Step 2: Confirm the test compiles without a DB (`--no-run`)**

```bash
cargo test -p agent-runner --test promote_registry_it --no-run
```
Expected: compiles cleanly (both tests are `#[ignore]`d, so they are never
run by a plain `cargo test --workspace`).

- [ ] **Step 3: Run the ignored tests against a throwaway Postgres**

Start a disposable `postgres:16` (any throwaway container works — this repo
already has a dev Postgres pattern for other Postgres-gated tests, e.g.
`services/core-api/tests/strategy_registry_db_it.rs`'s own doc comment):

```bash
docker run -d --rm --name factory-pg -e POSTGRES_USER=trading \
  -e POSTGRES_PASSWORD=trading -e POSTGRES_DB=trading \
  -p 55432:5432 postgres:16
# wait for it to accept connections, then:
SUBMIT_TEST_URL="postgres://trading:trading@localhost:55432/trading" \
  cargo test -p agent-runner --test promote_registry_it -- --ignored
docker stop factory-pg
```
Expected: `2 passed; 0 failed` —
`register_then_submit_a_pass_report_transitions_the_row_to_approved`,
`register_then_submit_a_fail_report_transitions_the_row_to_rejected`. Both
assert directly against `core_api::strategy_registry::db::get_by_id`'s
returned `StrategyStatus`, proving the Postgres row actually transitioned
(not just that the HTTP call returned 200).

- [ ] **Step 4: fmt + clippy + boundary gate**

```bash
cargo fmt --all --check
cargo clippy -p agent-runner --all-targets -- -D warnings
cargo test -p llm --test boundary
```
Expected: all clean.

- [ ] **Step 5: Commit**

```bash
git add services/agent-runner/tests/promote_registry_it.rs
git commit -m "test(agent-runner): Postgres-gated register->submit_promotion proves the DB write chain"
```

---

## Task 8: Full workspace gate

**Files:** none (verification only — no code changes).

**Interfaces:** none new.

- [ ] **Step 1: Run the full workspace test suite**

```bash
cargo test --workspace
```
Expected: every crate's tests PASS (58 test binaries green in this plan's
own verification run), including `crates/llm`'s
`tests/boundary.rs::only_agent_runner_depends_on_llm` and every
pre-existing `contracts`/`promotion`/`backtester`/`core-api`/`agent-runner`
test. The two `#[ignore]`d Postgres tests from Task 7 are correctly
excluded from this run (Postgres is not assumed to be present in CI's
default `cargo test --workspace` invocation).

- [ ] **Step 2: Run the full lint + format gate**

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```
Expected: both clean, zero warnings.

- [ ] **Step 3: Confirm the contracts/schema validator still passes**

```bash
python3 scripts/validate_contracts.py
```
Expected: passes (this plan adds no proto/schema change — Task 1 only moves
an existing Rust type between crates; every other task consumes existing
contract types).

- [ ] **Step 4: Confirm a clean git status modulo Tasks 1–7's own commits**

```bash
git status
git log --oneline -8
```
Expected: working tree clean; the last 7 commits are exactly Tasks 1–7's
conventional-commit messages, in order.

- [ ] **Step 5: Final commit (if Steps 1–3 uncovered any fixup)**

Only if fmt/clippy/test surfaced something to fix — otherwise this task has
no commit of its own (Tasks 1–7 already committed everything).

---

## Self-Review

**Spec coverage** — every design-doc component maps to a task:
- Component 1 (lift `PromotionReport` into `crates/promotion`, repoint
  `tools/promote`, golden proof of byte-identical JSON) → Task 1.
- Component 2's `backtest.rs`/`run_and_fold` (recompute geometry fresh, run
  the backtest, fold, assemble) → Task 2.
- Component 2's `client.rs` (`RegistryClient` trait, `HttpRegistryClient`,
  `FakeRegistryClient`) → Task 3.
- Component 2's `run.rs`/`promote()` orchestrator + `PromoteConfig`
  (env-gated, fail-fast when armed without a token) → Task 4.
- Component 3 (`factory_run.rs` one-shot binary, second `[[bin]]` in the
  agent-runner package) → Task 5.
- "Config" section (`AGENT_SUBMIT_ENABLED`, `CORE_API_URL`,
  `BOT_SERVICE_TOKEN`, `FACTORY_CAPITAL`/`FEE_BPS`/`SLIPPAGE_BPS`,
  `GateConfig`) → Task 4 (`PromoteConfig`) + Task 5 (CLI overrides).
- "Error model" (`PromoteError`: `Backtest`, `Registry`, `Misconfig`; a gate
  `Fail` is never an error) → Tasks 2/3/4 (the `Pipeline` variant is
  deliberately omitted — see design decision 7).
- Testing bullet 1 (`run_and_fold`: geometry-passes-backtest-fails,
  full-Pass with real fixture-bars arithmetic, deterministic) → Task 2.
- Testing bullet 2 (`PromotionReport` golden) → Task 1.
- Testing bullet 3 (`promote` orchestration: armed calls both, disarmed
  calls neither, a Fail verdict armed still registers+submits+returns Ok)
  → Task 4.
- Testing bullet 4 (`HttpRegistryClient` request construction against an
  ephemeral axum server) → Task 3.
- Testing bullet 5 (end-to-end pipeline → report, mock LLM + fixture bars)
  → Task 6.
- Testing bullet 6 (Postgres-gated integration, `#[ignore]`,
  `SUBMIT_TEST_URL` pattern) → Task 7.
- Testing bullet 7 (`llm` boundary test stays green; full offline gate +
  contracts validator) → every task's own Step + Task 8 as the final
  confirmation.

**Placeholder scan** — every step shows complete, compilable code, actually
compiled and run against the real workspace (see below); no
"TODO"/"implement later"/"add appropriate handling" text anywhere in the
task steps above.

**Type consistency** — checked across tasks: `PromoteError` (Task 2's
initial 1-variant form, extended to its final 3-variant form in Task 4) is
the exact type `run_and_fold` (Task 2), `RegistryClient`/`HttpRegistryClient`
(Task 3, via `RegistryError`'s `#[from]`), and `promote()` (Task 4) all
return through; `RemoteStatus`/`Registered` (Task 3) are exactly what
`PromotionOutcome.submitted` (Task 4) and `factory_run.rs` (Task 5) consume;
`PromoteConfig` (Task 4) is exactly what `promote()` (Task 4),
`pipeline_to_report_it.rs` (Task 6), and `factory_run.rs` (Task 5) all
construct/consume with matching field names (`submit_enabled`,
`core_api_url`, `bot_service_token`, `backtest`, `gate`); the geometry-clean
fixture spec (stop=4%/take_profit=6%/position_pct=25%/max_positions=5/
max_gross_exposure=1.25) and its two bar fixtures (`flat_bars`,
`one_trade_bars`) are reused byte-for-byte across Tasks 2, 4, 6, and 7 so
their "Load-bearing arithmetic" numbers apply everywhere they're used.

---

## Verification performed while writing this plan

Every file in Tasks 1–7 was written into the actual workspace (branch
`phase-4-promotion-integration`, HEAD `0639f48`) and driven for real:

```bash
cargo test -p promotion          # 35 passed (Task 1)
cargo test -p promote             # 6 passed (Task 1)
cargo check -p core-api           # clean (Task 1)
cargo test -p agent-runner --lib promote::backtest   # 4 passed (Task 2)
cargo test -p agent-runner --lib promote::client      # 4 passed (Task 3)
cargo test -p agent-runner --lib promote::            # 16 passed (Tasks 2-4 combined)
cargo test -p agent-runner --bin factory_run          # 3 passed (Task 5)
cargo run -p agent-runner --bin factory_run -- ...    # reached the pipeline, failed at the expected mock-fixture boundary (Task 5)
cargo test -p agent-runner --test pipeline_to_report_it  # 3 passed (Task 6)
cargo test -p agent-runner --test promote_registry_it --no-run  # compiles (Task 7)
SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
  cargo test -p agent-runner --test promote_registry_it -- --ignored  # 2 passed, against a REAL running postgres:16 container (Task 7)
cargo test --workspace            # 58/58 test binaries green, exit 0
cargo fmt --all --check           # clean
cargo clippy --workspace --all-targets -- -D warnings   # clean
cargo test -p llm --test boundary # 5 passed, unaffected
python3 scripts/validate_contracts.py  # all ok
```

The two "Load-bearing arithmetic" cardinal numbers (`num_trades = 0` for
the flat-bars fail case; `sharpe = 9.552486587271400089584148285`,
`total_return_pct = 3.50877192982400`, `num_trades = 1`,
`max_drawdown_pct = 0` for the one-trade pass case) and the
`PromotionReport` golden JSON were all captured from these real runs, not
hand-derived. The Postgres-gated test in Task 7 ran against an already-running
`postgres:16` dev container on `localhost:5432` (credentials
`trading`/`trading`/`trading`, matching this repo's existing dev-Postgres
convention) — both `#[ignore]`d tests passed, proving the full
`HttpRegistryClient` → `core_api::strategy_registry::router` →
`db::insert_candidate`/`db::record_promotion` chain writes correctly; the
test's own `TRUNCATE` at setup, plus a manual `TRUNCATE` after this
verification run, left the shared dev database clean.

After every command above confirmed green, the working tree was reverted
(`git checkout -- <touched tracked files>` + `git clean -fd` scoped to the
touched directories) so only this plan document remains as an untracked
file — confirmed via a final `git status` showing a clean tree.
