# Phase 4 Slice R — Factory Scheduler + Telemetry + Timescale Bars Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run the LLM strategy factory **on a schedule**: a gated periodic
loop that, each tick, runs the existing pipeline → backtest → gate →
(optionally) registry-submit chain for every operator-configured brief,
using **real bars fetched from Timescale**, and emits **Prometheus
telemetry**. This is **the LAST slice of Phase 4** — it completes the
strategy factory and the build-through-phase-4 mandate. Everything stays
mocked/paper and disarmed by default.

**Architecture:** A new `services/agent-runner/src/factory/` module tree.
`factory::run_once::run_one_brief` is `bin/factory_run.rs`'s inline
propose→backtest→gate→submit logic, lifted out so both the CLI and the new
scheduler call the identical function (its own tests, plus
`factory_run.rs`'s existing slice-Q CLI tests staying green, prove the
refactor is behavior-preserving). `factory::bars::fetch_bars` is a plain
**async** query against `md_bars_1m` (not the backtester's *sync*
`BarSource` trait — that would force a `block_on` inside async scheduler
code). `factory::brief_schedule::FactorySchedule::load` parses a new
operator-authored `factory_schedule.yaml` DATA file into
`Vec<ScheduledBrief>`. `factory::schedule` is the scheduler core: a pure,
Postgres-free `run_cycle_with_bars` (bars already resolved, so
pass/fail/error/skipped counting and "one bad brief can't abort a cycle"
are unit-testable with zero I/O — mirrors this same crate's
`PromoteConfig::resolve`-vs-`from_env` pure-core/thin-IO-wrapper split) is
wrapped by `run_cycle` (fetches bars from Timescale, then calls the core)
and `run` (the `loop { run_cycle; sleep }` production entry point,
mirroring `services/core-api/src/reconcile/sweep.rs::run` byte-for-byte in
shape). `factory::metrics` emits counters/gauges through the Prometheus
exporter `common::run` already serves at `/metrics`. `main.rs` spawns
`factory::run` only when `FactoryScheduleConfig::from_env()` resolves to
`Some` (i.e. `FACTORY_SCHEDULE_ENABLED=true`); unset, boot is unchanged
health-only, exactly like every slice before this one.

**Tech Stack:** Rust workspace; `sqlx` (Postgres, promoted from dev- to a
real dependency of `agent-runner`); `serde_yaml` (new dependency, already
pinned in `[workspace.dependencies]`); the existing `llm` router/mock,
`agent-runner::pipeline::run_pipeline`, `agent-runner::promote::promote`,
`agent-runner::promote::client::{RegistryClient, HttpRegistryClient}`;
`contracts::registry::Registry` (instrument-id existence warn-check);
`metrics`/`metrics-exporter-prometheus` (counters + gauges only — no
histograms exist anywhere in this repo); `core-api` (dev-dependency only,
for the Postgres-gated end-to-end test, exactly as slice Q's
`promote_registry_it.rs` already does).

## Global Constraints

- **LLMs propose, deterministic systems execute (#1).** The scheduler only
  drives the existing `run_pipeline → promote` chain; `promote`'s
  deterministic gate (recompute-from-geometry, `stated ≠ recomputed`) still
  decides every verdict. Nothing in this plan adds a new decision point.
- **Gated OFF by default, layered independently.** The scheduler itself is
  off unless `FACTORY_SCHEDULE_ENABLED=true` (health-only boot otherwise —
  exactly today's behavior). Even when the scheduler is ON, the registry
  **write** stays independently gated by `AGENT_SUBMIT_ENABLED` (default
  `false`, unchanged from slice Q), and the LLM stays mocked
  (`LLM_LIVE_ENABLED` off, unchanged from slice N). No path spends or
  writes live under default config.
- **LLM only from `agent-runner`; mocked; no real spend; no real API in
  non-`#[ignore]`d tests.** Every non-Postgres-gated test in this plan uses
  `llm::MockProvider` + a `FakeRegistryClient`/`HttpRegistryClient` against
  a local axum stub. `crates/llm/tests/boundary.rs`'s
  `only_agent_runner_depends_on_llm` must stay green — adding `sqlx`
  (already a dep, just promoted) and `serde_yaml` to `agent-runner`'s
  `Cargo.toml` does not touch `llm`'s dependency edge.
- **Money is `Decimal`; no proto/contract/schema change.** Bars parse to
  `rust_decimal::Decimal` at the DB boundary (`fetch_bars`). `md_bars_1m` is
  READ-ONLY here — the consolidator owns writes
  (`services/consolidator/migrations/0001_market_hypertables.sql`); this
  plan adds no migration and touches no `.proto`/schema file.
- **Never dies on error.** A single scheduled brief's failure (bars fetch,
  pipeline, or promote) is logged + metered and the cycle continues —
  mirrors `services/core-api/src/reconcile/sweep.rs::run`'s
  `loop { match ... { Ok/Err } ; sleep }` shape exactly.
- **No histograms.** This repo has zero histogram metrics anywhere
  (verified: only `counter!`/`gauge!` + matching `describe_counter!`/
  `describe_gauge!` calls exist, e.g.
  `services/core-api/src/oms/consume.rs`, `crates/llm/src/router.rs`). This
  plan emits counters + one gauge only.
- **Postgres-gated tests are `#[ignore]`d and use `SUBMIT_TEST_URL`** — the
  exact env var slice Q's `services/agent-runner/tests/promote_registry_it.rs`
  already uses. Cleanup is always scoped to the test's own id/instrument —
  **never** a table-wide `TRUNCATE` (slice Q hit a truncate-race under
  concurrent `#[ignore]`d test execution; this plan does not repeat it).
  Any `CREATE TABLE IF NOT EXISTS` this plan issues against the shared
  `md_bars_1m` table (Tasks 3 and 6 each create it independently, and
  `cargo test` runs `#[ignore]`d tests in parallel by default) MUST swallow
  a `SQLSTATE 23505` (duplicate key on `pg_type`) result rather than
  `.unwrap()` it — `CREATE TABLE IF NOT EXISTS` is not safe against
  concurrent callers in Postgres (verified empirically while writing this
  plan; see the Task 3/Task 6 code and the "Verification performed" section
  at the end).
- Errors: `thiserror` for `FactoryError` (library-internal); `anyhow` only
  at `main.rs`/`bin/factory_run.rs` binary edges.
- Conventional commits; stage explicit paths — **never** `git add -A`;
  stage `Cargo.lock` alongside the `Cargo.toml` dependency change.
- Every task's final step runs `cargo fmt --all --check` **and**
  `cargo clippy --workspace --all-targets -- -D warnings` (the CI gate)
  plus a scoped `cargo test` command for that task's crate(s).

---

## Load-bearing fixtures (verified against the real workspace — do not re-derive)

The exact `SPEC_JSON` + `MockProvider` fixture set below is copied verbatim
from `services/agent-runner/tests/pipeline_to_report_it.rs` (slice Q,
already green in the repo) and reused across Tasks 2, 4, and 6 for
consistency and because its backtest arithmetic is already proven:

```json
{
  "spec_version": "0.1",
  "id": "<varies per test>",
  "universe": { "asset_class": "us_equity", "symbols": ["AAPL.US"] },
  "data": ["bars_1m"],
  "signals": [{ "id": "fast_slow", "type": "sma_cross", "fast": 2, "slow": 3 }],
  "entry": { "rule": "all_signals", "order_type": "market" },
  "exit": { "stop_loss_pct": 4.0, "take_profit_pct": 6.0 },
  "sizing": { "method": "fixed_fraction", "position_pct": 25.0 },
  "risk": { "max_positions": 5, "max_gross_exposure": 1.25, "daily_loss_kill_pct": 5.0, "max_drawdown_kill_pct": 25.0 },
  "schedule": { "evaluate": "on_bar_close", "timeframe": "1d" }
}
```

R:R = 6.0/4.0 = 1.5 (clears the default 1.5 floor); the architect fixture's
stated `risk_reward` is `"1.5"` (matches, so geometry never trips
`StatedNeqRecomputed`). The 6-bar `one_trade_bars()` fixture (closes
`12,10,10,12,11.4,13`, D1-spaced) produces exactly ONE completed,
profitable round trip against this spec (`num_trades = 1`), which clears
every backtest gate too — `Verdict::Pass` end to end. This is the same
fixture `pipeline_to_report_it.rs` measured and asserted on already; this
plan does not re-derive the backtest arithmetic, only reuses it.

---

## Task 1: `FactoryError` + the schedule data file (`factory_schedule.yaml`) + loader

**Files:**
- Modify: `services/agent-runner/Cargo.toml`
- Modify: `services/agent-runner/src/lib.rs`
- Create: `services/agent-runner/src/factory/mod.rs`
- Create: `services/agent-runner/src/factory/brief_schedule.rs`
- Create: `services/agent-runner/factory_schedule.yaml`

**Interfaces:**
- Produces: `agent_runner::factory::FactoryError` (`thiserror`, variants
  `Pipeline(#[from] PipelineError)`, `Promote(#[from] PromoteError)`,
  `Bars(String)`, `Schedule(String)`); `agent_runner::factory::ScheduledBrief
  { pub instrument_id: String, pub objective: String }` (derives `Debug,
  Clone, PartialEq, Eq, Deserialize`); `agent_runner::factory::FactorySchedule::load(path)
  -> Result<Vec<ScheduledBrief>, FactoryError>`.
- Consumes: `crate::pipeline::error::PipelineError`, `crate::promote::PromoteError`
  (both already exist), `contracts::registry::Registry::load_default()` /
  `.get(id) -> Option<&Instrument>` (already exists).

- [ ] **Step 1: Move `sqlx` to a real dependency, add `serde_yaml`**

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
serde_yaml = { workspace = true }
clap = { workspace = true }
reqwest = { workspace = true }
sqlx = { workspace = true }
metrics = { workspace = true }
common = { path = "../../crates/common" }
llm = { path = "../../crates/llm" }
contracts = { path = "../../crates/contracts" }
promotion = { path = "../../crates/promotion" }
backtester = { path = "../../tools/backtester" }
spec-engine = { path = "../../crates/spec-engine" }

[dev-dependencies]
axum = { workspace = true }
core-api = { path = "../core-api" }
```

(`serde_yaml = "0.9"`, the `sqlx` feature set, and `metrics = "0.24"` are
all already pinned in the workspace root `Cargo.toml`'s
`[workspace.dependencies]` — confirmed by reading it; no workspace-level
change needed. `metrics` is needed starting Task 4 (`factory::metrics`
emits through it) — it is added here, alongside the other two, so Task 1's
`Cargo.toml` edit is the only one in this plan.)

- [ ] **Step 2: Run a build to confirm the manifest is valid and the lockfile updates**

Run: `cargo check -p agent-runner`
Expected: compiles (nothing yet uses `sqlx`/`serde_yaml` directly, but an
unused-in-this-crate-so-far dependency is not a compile error).

- [ ] **Step 3: Write the failing test for `FactorySchedule::load` + `FactoryError`**

Create `services/agent-runner/src/factory/brief_schedule.rs`:

```rust
//! The schedule data file (design doc Component 4): an operator-authored
//! list of briefs the scheduler runs once per tick — DATA, like prompts,
//! never a Rust literal. `context` is intentionally NOT part of this
//! shape: untrusted news/social context is out of scope for the scheduler
//! (see the slice-R design doc's "Out of scope") — every scheduled
//! `StrategyBrief` gets an empty `context`.

use std::path::Path;

use serde::Deserialize;

use crate::factory::FactoryError;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScheduledBrief {
    pub instrument_id: String,
    pub objective: String,
}

#[derive(Debug, Deserialize)]
struct ScheduleFile {
    #[serde(default)]
    briefs: Vec<ScheduledBrief>,
}

pub struct FactorySchedule;

impl FactorySchedule {
    /// Parses `path` as YAML into a `Vec<ScheduledBrief>`. A missing file
    /// or malformed YAML is a `FactoryError::Schedule`, never a panic. A
    /// file with no `briefs` key parses to an empty schedule. Warns (never
    /// fails) for any `instrument_id` absent from the instrument registry
    /// — an operator typo shouldn't crash the process, but should be loud
    /// in the logs.
    pub fn load(path: impl AsRef<Path>) -> Result<Vec<ScheduledBrief>, FactoryError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|error| {
            FactoryError::Schedule(format!("reading {}: {error}", path.display()))
        })?;
        let file: ScheduleFile = serde_yaml::from_str(&text).map_err(|error| {
            FactoryError::Schedule(format!("parsing {}: {error}", path.display()))
        })?;
        warn_on_unknown_instruments(&file.briefs);
        Ok(file.briefs)
    }
}

fn warn_on_unknown_instruments(briefs: &[ScheduledBrief]) {
    match contracts::registry::Registry::load_default() {
        Ok(registry) => {
            for brief in briefs {
                if registry.get(&brief.instrument_id).is_none() {
                    tracing::warn!(
                        instrument_id = %brief.instrument_id,
                        "factory_schedule.yaml references an instrument id not in the registry"
                    );
                }
            }
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "factory_schedule: could not load the instrument registry to validate instrument ids"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_yaml_path(contents: &str) -> std::path::PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "agent-runner-factory-schedule-test-{}-{n}.yaml",
            std::process::id()
        ));
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn load_parses_a_yaml_fixture_into_scheduled_briefs() {
        let path = temp_yaml_path(
            "briefs:\n  - instrument_id: BTC-USD.X\n    objective: \"mean reversion\"\n  - instrument_id: ETH-USD.X\n    objective: \"breakout\"\n",
        );

        let briefs = FactorySchedule::load(&path).unwrap();

        assert_eq!(
            briefs,
            vec![
                ScheduledBrief {
                    instrument_id: "BTC-USD.X".to_string(),
                    objective: "mean reversion".to_string(),
                },
                ScheduledBrief {
                    instrument_id: "ETH-USD.X".to_string(),
                    objective: "breakout".to_string(),
                },
            ]
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn load_returns_a_schedule_error_for_malformed_yaml() {
        let path = temp_yaml_path("briefs: [this is not valid: - yaml structure");

        let err = FactorySchedule::load(&path).unwrap_err();

        assert!(matches!(err, FactoryError::Schedule(_)));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn load_returns_a_schedule_error_for_a_missing_file() {
        let err = FactorySchedule::load("/nonexistent/path/does-not-exist.yaml").unwrap_err();
        assert!(matches!(err, FactoryError::Schedule(_)));
    }

    #[test]
    fn load_returns_an_empty_schedule_for_a_file_with_no_briefs_key() {
        // An operator scaffold with nothing configured yet — an empty YAML
        // mapping, not an error.
        let path = temp_yaml_path("{}\n");

        let briefs = FactorySchedule::load(&path).unwrap();

        assert_eq!(briefs, vec![]);
        std::fs::remove_file(&path).ok();
    }
}
```

Create `services/agent-runner/src/factory/mod.rs`:

```rust
//! Phase 4 slice R — the LAST slice of Phase 4: the factory scheduler. Runs
//! `factory::run_one_brief` (Component 1) on a schedule, fetching bars from
//! Timescale (Component 2, `bars.rs`) instead of an NDJSON file, over an
//! operator-authored list of briefs (Component 4, `factory_schedule.yaml` /
//! `brief_schedule.rs`), emitting telemetry (Component 5, `metrics.rs`).
//! Gated OFF by default (`FACTORY_SCHEDULE_ENABLED`); even armed, the
//! registry WRITE stays independently gated by `AGENT_SUBMIT_ENABLED` (the
//! same gate slice Q already enforces) and the LLM stays mocked
//! (`LLM_LIVE_ENABLED`). See
//! docs/superpowers/specs/2026-07-20-factory-scheduler-design.md.

pub mod brief_schedule;

pub use brief_schedule::{FactorySchedule, ScheduledBrief};

/// Every error `factory::` code can produce. Per-brief errors are caught
/// inside `schedule::run_cycle`/`run_cycle_with_bars` (logged + counted)
/// and never propagate out of a cycle.
#[derive(Debug, thiserror::Error)]
pub enum FactoryError {
    #[error("pipeline: {0}")]
    Pipeline(#[from] crate::pipeline::error::PipelineError),
    #[error("promote: {0}")]
    Promote(#[from] crate::promote::PromoteError),
    #[error("bars: {0}")]
    Bars(String),
    #[error("schedule: {0}")]
    Schedule(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_error_converts_via_from() {
        let err: FactoryError =
            crate::pipeline::error::PipelineError::MissingPrompt("architect".to_string()).into();
        assert_eq!(err.to_string(), "pipeline: missing prompt for role 'architect'");
    }

    #[test]
    fn bars_and_schedule_variants_display_their_message() {
        assert_eq!(
            FactoryError::Bars("connection refused".to_string()).to_string(),
            "bars: connection refused"
        );
        assert_eq!(
            FactoryError::Schedule("missing briefs key".to_string()).to_string(),
            "schedule: missing briefs key"
        );
    }
}
```

Modify `services/agent-runner/src/lib.rs` (add `pub mod factory;` and
extend the doc comment) — replace the whole file:

```rust
//! The strategy factory: analyst/debate/architect/critic roles via the LLM
//! router. Prompts are hot-reloaded data files in prompts/ (`prompts`
//! module). Untrusted external text (news/social) reaches a model ONLY via
//! `guardrail::neutralize` — length-cap + strip-control + paraphrase-
//! through-the-router with an untrusted-data framing; never spliced
//! directly into a prompt. Intermediate agent JSON uses
//! `lenient::parse_lenient` (unknown keys ignored); the final strategy spec
//! stays strict via `contracts::spec::parse_any` (ADR-15). Phase 4.
//!
//! Slice N: `router_boot` builds the router from env (mock by default).
//! Slice O: `prompts`, `guardrail`, `lenient` — the building blocks above.
//! Slice P: `pipeline` — the multi-agent factory. `pipeline::run_pipeline`
//! runs analyst → debate → architect → risk-critic against the router, then
//! hands the proposed spec to the deterministic promotion gate
//! (`promotion::check` — recompute-from-geometry, `stated ≠ recomputed`) for
//! the verdict: LLMs propose, the deterministic gate decides. The result is
//! a `pipeline::Candidate` carrying the spec, claims, `GateReport`, and
//! transcript.
//! Slice Q: `promote` — backtest + fold + (gated) registry submit.
//! Slice R (THE LAST slice of Phase 4): `factory` — runs `promote`'s chain
//! (via `factory::run_one_brief`) on a schedule, over real Timescale bars,
//! gated OFF by default (`FACTORY_SCHEDULE_ENABLED`).

pub mod factory;
pub mod guardrail;
pub mod lenient;
pub mod pipeline;
pub mod promote;
pub mod prompts;
pub mod router_boot;
```

- [ ] **Step 4: Run the new tests**

Run: `cargo test -p agent-runner --lib factory::`
Expected: `factory::brief_schedule::tests::*` (4 tests) and
`factory::tests::*` (2 tests) all PASS.

- [ ] **Step 5: Create the operator-authored data file**

Create `services/agent-runner/factory_schedule.yaml`:

```yaml
# Operator-authored strategy factory schedule (Phase 4 slice R). Each entry
# becomes a StrategyBrief the scheduler runs through the pipeline -> gate ->
# (optionally) registry-submit chain once per FACTORY_SCHEDULE_INTERVAL_SECS
# tick. `context` is intentionally not configurable here — untrusted
# news/social context stays out of scope for the scheduler (see the slice-R
# design doc's "Out of scope").
briefs:
  - instrument_id: BTC-USD.X
    objective: "mean-reversion on the 1h timeframe, tight risk"
  - instrument_id: ETH-USD.X
    objective: "trend-following breakout, conservative sizing"
```

- [ ] **Step 6: Prove the real data file loads**

Run: `cargo test -p agent-runner --lib factory:: -- --nocapture` and
separately confirm with a one-off check:

```bash
cargo run -p agent-runner --bin factory_run -- --help >/dev/null 2>&1; \
cat > /tmp/load_check.rs <<'EOF'
EOF
```

(Simpler: add a throwaway `#[test]` is unnecessary — Task 5's `main.rs`
wiring will load this file for real via `FactorySchedule::load`, and Task 6
proves the loader against real content. For this step, just visually
confirm the YAML parses by running:)

Run: `python3 -c "import yaml; print(yaml.safe_load(open('services/agent-runner/factory_schedule.yaml')))"`
Expected: prints a dict with a `briefs` list of 2 entries — confirms valid YAML syntax.

- [ ] **Step 7: fmt + clippy + full crate test**

Run: `cargo fmt --all --check`
Run: `cargo clippy -p agent-runner --all-targets -- -D warnings`
Run: `cargo test -p agent-runner --lib`
Expected: all PASS (fmt clean, zero clippy warnings, all existing +
6 new tests green).

- [ ] **Step 8: Commit**

```bash
git add services/agent-runner/Cargo.toml Cargo.lock \
  services/agent-runner/src/lib.rs \
  services/agent-runner/src/factory/mod.rs \
  services/agent-runner/src/factory/brief_schedule.rs \
  services/agent-runner/factory_schedule.yaml
git commit -m "feat(agent-runner): factory schedule data file + loader (slice R task 1)"
```

---

## Task 2: `run_one_brief` refactor + `factory_run` CLI repoint

**Files:**
- Create: `services/agent-runner/src/factory/run_once.rs`
- Modify: `services/agent-runner/src/factory/mod.rs`
- Modify: `services/agent-runner/src/bin/factory_run.rs`

**Interfaces:**
- Consumes: `crate::pipeline::{run_pipeline, PipelineConfig, StrategyBrief}`,
  `crate::promote::{promote, PromoteConfig, PromotionOutcome}`,
  `crate::promote::client::RegistryClient`, `crate::prompts::PromptStore`,
  `llm::{Provider, Router, Sleeper}` (all pre-existing), `factory::FactoryError`
  (Task 1).
- Produces: `agent_runner::factory::run_one_brief::<P: Provider, S: Sleeper>(
  router: &Router<P, S>, prompts: &PromptStore, brief: &StrategyBrief,
  bars: &[spec_engine::Bar], promote_cfg: &PromoteConfig, client: &impl RegistryClient)
  -> Result<PromotionOutcome, FactoryError>` — the single call both the CLI
  and (Task 4) the scheduler drive.

- [ ] **Step 1: Write the failing test**

Create `services/agent-runner/src/factory/run_once.rs`:

```rust
//! `run_one_brief` (design doc Component 1): the single reusable call both
//! the CLI (`bin/factory_run.rs`) and the scheduler (`factory::schedule`,
//! Task 4) drive — `run_pipeline` then `promote`, bars supplied by the
//! caller. `promote` already takes `&[Bar]`, so no `BarSource` trait is
//! involved here.

use llm::{Provider, Router, Sleeper};

use crate::factory::FactoryError;
use crate::pipeline::{run_pipeline, PipelineConfig, StrategyBrief};
use crate::promote::client::RegistryClient;
use crate::promote::{promote, PromoteConfig, PromotionOutcome};
use crate::prompts::PromptStore;

pub async fn run_one_brief<P: Provider, S: Sleeper>(
    router: &Router<P, S>,
    prompts: &PromptStore,
    brief: &StrategyBrief,
    bars: &[spec_engine::Bar],
    promote_cfg: &PromoteConfig,
    client: &impl RegistryClient,
) -> Result<PromotionOutcome, FactoryError> {
    let candidate = run_pipeline(router, prompts, brief, &PipelineConfig::default()).await?;
    let outcome = promote(&candidate, bars, promote_cfg, client).await?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{MockProvider, NoopSleeper, RouterConfig, Tier, TierPrice};
    use rust_decimal::Decimal;

    use crate::promote::client::FakeRegistryClient;
    use crate::promote::{Registered, RemoteStatus};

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

    // Verbatim from `tests/pipeline_to_report_it.rs` (slice Q) — see the
    // plan's "Load-bearing fixtures" section.
    const SPEC_JSON: &str = r#"{
  "spec_version": "0.1",
  "id": "factory-run-once-test",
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
        ["12.0", "10.0", "10.0", "12.0", "11.4", "13.0"]
            .into_iter()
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

    #[tokio::test]
    async fn run_one_brief_disarmed_returns_the_composed_pass_outcome_with_no_registry_call() {
        let prompts = real_prompts();
        let router = Router::new(happy_path_provider(), test_router_config(), NoopSleeper);
        let cfg = PromoteConfig::resolve(false, None, None, None, None, None).unwrap();
        let client = FakeRegistryClient::new(
            Registered {
                id: "should-not-be-used".to_string(),
                version: 1,
            },
            RemoteStatus::Approved,
        );

        let outcome = run_one_brief(&router, &prompts, &brief(), &one_trade_bars(), &cfg, &client)
            .await
            .unwrap();

        assert_eq!(outcome.verdict, promotion::check::Verdict::Pass);
        assert_eq!(outcome.submitted, None);
        assert!(client.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn run_one_brief_propagates_a_pipeline_error_as_a_factory_error() {
        let prompts = real_prompts();
        // No fixture registered anywhere -> MockProvider echoes non-JSON
        // text for the analyst call -> lenient parse fails.
        let router = Router::new(MockProvider::default(), test_router_config(), NoopSleeper);
        let cfg = PromoteConfig::resolve(false, None, None, None, None, None).unwrap();
        let client = FakeRegistryClient::new(
            Registered {
                id: "unused".to_string(),
                version: 1,
            },
            RemoteStatus::Approved,
        );

        let err = run_one_brief(&router, &prompts, &brief(), &one_trade_bars(), &cfg, &client)
            .await
            .unwrap_err();

        assert!(matches!(err, FactoryError::Pipeline(_)));
    }
}
```

Modify `services/agent-runner/src/factory/mod.rs` — add the new module and
re-export (edit only the top of the file, everything else unchanged):

```rust
pub mod brief_schedule;
pub mod run_once;

pub use brief_schedule::{FactorySchedule, ScheduledBrief};
pub use run_once::run_one_brief;
```

- [ ] **Step 2: Run the tests to confirm they fail first (compile error before the impl existed is the "RED" here — since the file above already contains the implementation inline, instead run them once to prove they pass, then verify the DELETION of `run_one_brief` would make them fail, confirming the test truly exercises it)**

Run: `cargo test -p agent-runner --lib factory::run_once::`
Expected: both new tests PASS on the first run (the implementation is
written in the same step as the test, matching this plan's file-level
granularity). To confirm the tests are load-bearing, temporarily comment
out the body of `run_one_brief` (replace with `todo!()`) and re-run —
Expected: both tests now PANIC — then restore the real body.

- [ ] **Step 3: Refactor `factory_run.rs` to call `run_one_brief`**

Replace the whole file `services/agent-runner/src/bin/factory_run.rs`
(only the imports and the body of `main` change; the `Cli` struct and its
tests are untouched):

```rust
//! One-shot CLI: drive the whole strategy factory for one brief — propose
//! (LLM pipeline, mocked by default) -> backtest -> gate -> (optionally)
//! submit to the registry. Lives as a second `[[bin]]` in the
//! `agent-runner` PACKAGE (not a separate crate) so `llm` stays inside
//! agent-runner's crate boundary — the CI boundary test
//! (`crates/llm/tests/boundary.rs`) only allows `services/agent-runner`
//! (and `crates/llm` itself) to depend on `llm`; a second binary target in
//! the same package adds no new dependent.
//!
//! Slice R: the propose->backtest->gate->submit logic itself now lives in
//! `agent_runner::factory::run_one_brief`, shared with the scheduler — this
//! binary just assembles its inputs (CLI args, an NDJSON bar file) and
//! calls it. Observable behavior/output is unchanged from slice Q.

use std::path::PathBuf;

use agent_runner::factory::run_one_brief;
use agent_runner::pipeline::StrategyBrief;
use agent_runner::promote::{HttpRegistryClient, PromoteConfig};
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

    tracing::info!(instrument = %cli.instrument, "factory_run: starting pipeline");
    let outcome = run_one_brief(&router, &prompts, &brief, &bars, &cfg, &client).await?;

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

- [ ] **Step 4: Run the CLI's own tests to prove the refactor preserves behavior**

Run: `cargo test -p agent-runner --bin factory_run`
Expected: all 3 existing tests PASS unchanged (proves the CLI's observable
argument-parsing behavior is untouched by the refactor).

- [ ] **Step 5: fmt + clippy + full crate test**

Run: `cargo fmt --all --check`
Run: `cargo clippy -p agent-runner --all-targets -- -D warnings`
Run: `cargo test -p agent-runner`
Expected: all PASS.

- [ ] **Step 6: Commit**

```bash
git add services/agent-runner/src/factory/mod.rs \
  services/agent-runner/src/factory/run_once.rs \
  services/agent-runner/src/bin/factory_run.rs
git commit -m "refactor(agent-runner): lift run_one_brief out of factory_run for scheduler reuse (slice R task 2)"
```

---

## Task 3: `fetch_bars` (async Timescale fetch) + Postgres-gated bars tests

**Files:**
- Create: `services/agent-runner/src/factory/bars.rs`
- Modify: `services/agent-runner/src/factory/mod.rs`

**Interfaces:**
- Produces: `agent_runner::factory::bars::PgConfig { host, port, user,
  password, database }` + `PgConfig::from_env()`; `build_options(&PgConfig)
  -> sqlx::postgres::PgConnectOptions`; `connect(&PgConfig) ->
  Result<sqlx::PgPool, sqlx::Error>`; `fetch_bars(pool: &sqlx::PgPool,
  instrument_id: &str, span: &str, from_ns: i64, to_ns: i64) ->
  Result<Vec<spec_engine::Bar>, FactoryError>`.
- Consumes: `factory::FactoryError` (Task 1), `sqlx` (now a real
  dependency, Task 1).

- [ ] **Step 1: Write the failing (compile-only, no DB) test for `build_options`**

Create `services/agent-runner/src/factory/bars.rs`:

```rust
//! Async Timescale-backed bar fetch (design doc Component 2): NOT the
//! backtester's *sync* `BarSource` trait (that would force a `block_on`
//! inside async scheduler code) — a plain async fn the scheduler awaits
//! directly. `md_bars_1m` is read-only here; the consolidator owns writes
//! (`services/consolidator/src/db.rs`,
//! `services/consolidator/migrations/0001_market_hypertables.sql`).
//! `PgConfig` mirrors that same file's shape (discrete env vars, never a
//! baked-in password DSN) — duplicated rather than shared because
//! `consolidator`'s `db.rs` is private to that service.

use rust_decimal::Decimal;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::Row;

use crate::factory::FactoryError;

pub struct PgConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

impl PgConfig {
    pub fn from_env() -> Self {
        Self {
            host: common::config::env_or("PGHOST", "localhost"),
            port: common::config::env_parse("PGPORT", 5432),
            user: common::config::env_or("PGUSER", "trading"),
            password: common::config::env_or("PGPASSWORD", "trading"),
            database: common::config::env_or("PGDATABASE", "trading"),
        }
    }
}

pub fn build_options(cfg: &PgConfig) -> PgConnectOptions {
    PgConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(&cfg.user)
        .password(&cfg.password)
        .database(&cfg.database)
}

pub async fn connect(cfg: &PgConfig) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(common::config::env_parse("PG_POOL_MAX_CONNECTIONS", 8u32))
        .connect_with(build_options(cfg))
        .await
}

/// Fetches 1m bars for `instrument_id`/`span` in `[from_ns, to_ns)`,
/// ordered by `ts_open_ns`. No rows -> `Ok(vec![])` — the scheduler treats
/// that as "skip this brief this cycle", never a crash.
pub async fn fetch_bars(
    pool: &PgPool,
    instrument_id: &str,
    span: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<spec_engine::Bar>, FactoryError> {
    let rows = sqlx::query(
        "SELECT ts_open_ns, open, high, low, close, volume FROM md_bars_1m \
         WHERE instrument_id = $1 AND span = $2 AND ts_open_ns >= $3 AND ts_open_ns < $4 \
         ORDER BY ts_open_ns",
    )
    .bind(instrument_id)
    .bind(span)
    .bind(from_ns)
    .bind(to_ns)
    .fetch_all(pool)
    .await
    .map_err(|error| FactoryError::Bars(error.to_string()))?;

    let mut bars = Vec::with_capacity(rows.len());
    for row in &rows {
        let ts_ns: i64 = row
            .try_get("ts_open_ns")
            .map_err(|error| FactoryError::Bars(error.to_string()))?;
        let open: Decimal = row
            .try_get("open")
            .map_err(|error| FactoryError::Bars(error.to_string()))?;
        let high: Decimal = row
            .try_get("high")
            .map_err(|error| FactoryError::Bars(error.to_string()))?;
        let low: Decimal = row
            .try_get("low")
            .map_err(|error| FactoryError::Bars(error.to_string()))?;
        let close: Decimal = row
            .try_get("close")
            .map_err(|error| FactoryError::Bars(error.to_string()))?;
        let volume: Option<Decimal> = row
            .try_get("volume")
            .map_err(|error| FactoryError::Bars(error.to_string()))?;
        bars.push(spec_engine::Bar {
            ts_ns,
            open,
            high,
            low,
            close,
            volume: volume.unwrap_or(Decimal::ZERO),
        });
    }
    Ok(bars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_options_maps_every_part() {
        let cfg = PgConfig {
            host: "db.internal".to_string(),
            port: 6000,
            user: "someone".to_string(),
            password: "secret".to_string(),
            database: "ticks".to_string(),
        };
        let opts = build_options(&cfg);
        assert_eq!(opts.get_host(), "db.internal");
        assert_eq!(opts.get_port(), 6000);
        assert_eq!(opts.get_username(), "someone");
        assert_eq!(opts.get_database(), Some("ticks"));
    }
}

/// Postgres-gated (`#[ignore]`): a REAL `md_bars_1m` table, created as a
/// PLAIN table (not a hypertable) — the throwaway test Postgres is plain
/// `postgres:16`, and `fetch_bars` only issues a plain `SELECT`, so a plain
/// table is sufficient and correct. Run with:
/// `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
///   cargo test -p agent-runner --lib factory::bars -- --ignored`
#[cfg(test)]
mod postgres_tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;
    use sqlx::types::chrono::{DateTime, Utc};

    async fn pool() -> PgPool {
        let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
        let pool = PgPoolOptions::new().connect(&url).await.unwrap();
        ensure_md_bars_1m_table(&pool).await;
        pool
    }

    /// `CREATE TABLE IF NOT EXISTS` is NOT safe against concurrent callers
    /// in Postgres — two sessions can both pass the existence check before
    /// either commits, and the loser gets a duplicate-key error on
    /// `pg_type` (SQLSTATE `23505`) instead of a clean no-op. `cargo test`
    /// runs `#[ignore]`d tests in parallel by default, and other test
    /// files (`tests/factory_schedule_it.rs`) create this same table, so
    /// swallow exactly that race outcome — it means a concurrent caller won
    /// the create, which is an equally valid "table now exists" result.
    async fn ensure_md_bars_1m_table(pool: &PgPool) {
        let result = sqlx::query(
            "CREATE TABLE IF NOT EXISTS md_bars_1m ( \
                ts_open timestamptz NOT NULL, \
                instrument_id text NOT NULL, \
                span text NOT NULL, \
                source smallint NOT NULL, \
                ts_open_ns bigint NOT NULL, \
                open numeric NOT NULL, \
                high numeric NOT NULL, \
                low numeric NOT NULL, \
                close numeric NOT NULL, \
                volume numeric NOT NULL, \
                trade_count bigint NOT NULL, \
                UNIQUE (ts_open, instrument_id, span, source) \
            )",
        )
        .execute(pool)
        .await;
        if let Err(sqlx::Error::Database(db_error)) = &result {
            if db_error.code().as_deref() == Some("23505") {
                return;
            }
        }
        result.unwrap();
    }

    async fn cleanup(pool: &PgPool, instrument_id: &str) {
        sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
            .bind(instrument_id)
            .execute(pool)
            .await
            .unwrap();
    }

    fn to_timestamptz(ts_ns: i64) -> DateTime<Utc> {
        let secs = ts_ns.div_euclid(1_000_000_000);
        let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
        DateTime::<Utc>::from_timestamp(secs, nsecs).unwrap()
    }

    async fn seed_bar(pool: &PgPool, instrument_id: &str, span: &str, ts_open_ns: i64, price: &str) {
        let p: Decimal = price.parse().unwrap();
        sqlx::query(
            "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) \
             VALUES ($1, $2, $3, 0, $4, $5, $5, $5, $5, 0, 1) \
             ON CONFLICT (ts_open, instrument_id, span, source) DO NOTHING",
        )
        .bind(to_timestamptz(ts_open_ns))
        .bind(instrument_id)
        .bind(span)
        .bind(ts_open_ns)
        .bind(p)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_returns_seeded_rows_in_ts_open_ns_order_with_decimal_ohlcv() {
        let pool = pool().await;
        let instrument_id = "FACTORY-BARS-IT-ORDER.X";
        cleanup(&pool, instrument_id).await;
        seed_bar(&pool, instrument_id, "1m", 2_000, "11.0").await;
        seed_bar(&pool, instrument_id, "1m", 1_000, "10.0").await;
        seed_bar(&pool, instrument_id, "1m", 3_000, "12.0").await;

        let bars = fetch_bars(&pool, instrument_id, "1m", 0, 10_000)
            .await
            .unwrap();

        assert_eq!(bars.len(), 3);
        assert_eq!(bars[0].ts_ns, 1_000);
        assert_eq!(bars[1].ts_ns, 2_000);
        assert_eq!(bars[2].ts_ns, 3_000);
        assert_eq!(bars[0].close, "10.0".parse::<Decimal>().unwrap());
        assert_eq!(bars[1].close, "11.0".parse::<Decimal>().unwrap());
        assert_eq!(bars[2].close, "12.0".parse::<Decimal>().unwrap());

        cleanup(&pool, instrument_id).await;
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_returns_empty_for_an_unknown_instrument() {
        let pool = pool().await;

        let bars = fetch_bars(&pool, "FACTORY-BARS-IT-UNKNOWN.X", "1m", 0, 10_000)
            .await
            .unwrap();

        assert!(bars.is_empty());
    }

    #[tokio::test]
    #[ignore]
    async fn fetch_bars_respects_the_span_filter() {
        let pool = pool().await;
        let instrument_id = "FACTORY-BARS-IT-SPAN.X";
        cleanup(&pool, instrument_id).await;
        seed_bar(&pool, instrument_id, "1m", 1_000, "10.0").await;
        seed_bar(&pool, instrument_id, "5m", 1_000, "999.0").await;

        let bars = fetch_bars(&pool, instrument_id, "1m", 0, 10_000)
            .await
            .unwrap();

        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].close, "10.0".parse::<Decimal>().unwrap());

        cleanup(&pool, instrument_id).await;
    }
}
```

Modify `services/agent-runner/src/factory/mod.rs` — add `pub mod bars;`
under the existing `pub mod` lines (no other change).

- [ ] **Step 2: Run the non-Postgres test**

Run: `cargo test -p agent-runner --lib factory::bars::tests::`
Expected: `build_options_maps_every_part` PASSES (pure, no DB).

- [ ] **Step 3: Run the Postgres-gated tests against the real throwaway Postgres**

Run:
```bash
SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
  cargo test -p agent-runner --lib factory::bars::postgres_tests -- --ignored
```
Expected: all 3 tests PASS (proves `fetch_bars` against a real, plain
`md_bars_1m` table: order, unknown instrument, span filter).

- [ ] **Step 4: fmt + clippy + full crate test (default set, Postgres tests still `#[ignore]`d)**

Run: `cargo fmt --all --check`
Run: `cargo clippy -p agent-runner --all-targets -- -D warnings`
Run: `cargo test -p agent-runner`
Expected: all PASS; the 3 `#[ignore]`d Postgres tests are skipped by default
(not run, not failed).

- [ ] **Step 5: Commit**

```bash
git add services/agent-runner/src/factory/mod.rs \
  services/agent-runner/src/factory/bars.rs
git commit -m "feat(agent-runner): async Timescale bar fetch for the factory scheduler (slice R task 3)"
```

---

## Task 4: `FactoryScheduleConfig` + `FactoryDeps` + `CycleStats` + `run_cycle`/`run_cycle_with_bars` + metrics

**Files:**
- Create: `services/agent-runner/src/factory/metrics.rs`
- Create: `services/agent-runner/src/factory/schedule.rs`
- Modify: `services/agent-runner/src/factory/mod.rs`

**Interfaces:**
- Consumes: `factory::bars::fetch_bars` (Task 3), `factory::run_once::run_one_brief`
  (Task 2), `factory::brief_schedule::ScheduledBrief` (Task 1),
  `crate::promote::{PromoteConfig, client::RegistryClient}`,
  `crate::pipeline::StrategyBrief`, `llm::{Provider, Router, Sleeper}`.
- Produces: `FactoryScheduleConfig { interval, lookback, span,
  schedule_path }` with `resolve(enabled, interval_secs, lookback_secs,
  span, schedule_path) -> Option<Self>` (pure) and `from_env() ->
  Option<Self>` (thin env wrapper — mirrors `PromoteConfig::resolve` vs
  `from_env`); `FactoryDeps<P: Provider, S: Sleeper, C: RegistryClient> {
  router, prompts, pool, client, promote_cfg, schedule, cfg }`;
  `CycleStats { pass: u32, fail: u32, error: u32, skipped: u32 }` (derives
  `Debug, Default, Clone, Copy, PartialEq, Eq`); `run_cycle_with_bars(&deps,
  &HashMap<String, Vec<Bar>>) -> CycleStats` (the pure, Postgres-free core);
  `run_cycle(&deps, now_ns: i64) -> CycleStats` (fetches from Timescale,
  then calls the core, then emits metrics).

**Note on this task's `run_cycle`/`run_cycle_with_bars` split:** the design
doc names one function, `run_cycle`, as "the deterministic testable unit."
Reading `fetch_bars` (Task 3), that function genuinely requires a live
`sqlx::PgPool` — there is no way to unit-test bars fetching without
Postgres. To keep `run_cycle`'s pass/fail/error/skipped counting and its
load-bearing "one bad brief can't abort the cycle" property covered by the
DEFAULT (non-`#[ignore]`, no-Postgres-needed) test gate, this plan splits
the design's one function into two: `run_cycle_with_bars` (pure — takes
already-resolved bars, no `sqlx::PgPool` touch) and `run_cycle` (the thin
IO wrapper that fetches then delegates). This exactly mirrors an
established pattern already in this same crate — `PromoteConfig::resolve`
(pure, unit-tested with zero env mutation) vs `PromoteConfig::from_env`
(thin, reads real `std::env`). `run_cycle`'s own signature and behavior
match the design doc precisely; only its internals are decomposed for
testability. Task 6's Postgres-gated end-to-end test exercises the full
`run_cycle` (fetch + core) against a real database, closing the gap.

- [ ] **Step 1: Write `metrics.rs`**

Create `services/agent-runner/src/factory/metrics.rs`:

```rust
//! Telemetry (design doc Component 5): counters for cycle/brief throughput
//! plus a last-cycle gauge, through the Prometheus exporter `common::run`
//! already serves at `/metrics`. Mirrors
//! `services/core-api/src/oms/consume.rs`'s pattern: `describe_*!` once,
//! `counter!`/`gauge!` emit inline elsewhere. No histograms — none exist
//! anywhere in this repo.

use crate::factory::schedule::CycleStats;

pub fn describe() {
    metrics::describe_counter!(
        "factory_cycles_total",
        "Number of factory scheduler cycles run"
    );
    metrics::describe_counter!(
        "factory_briefs_total",
        "Number of scheduled briefs processed, labeled by outcome (pass|fail|error|skipped)"
    );
    metrics::describe_gauge!(
        "factory_last_cycle_briefs",
        "Number of briefs processed in the most recently completed cycle"
    );
}

pub fn record_cycle(stats: &CycleStats) {
    metrics::counter!("factory_cycles_total").increment(1);
    metrics::counter!("factory_briefs_total", "outcome" => "pass").increment(stats.pass as u64);
    metrics::counter!("factory_briefs_total", "outcome" => "fail").increment(stats.fail as u64);
    metrics::counter!("factory_briefs_total", "outcome" => "error").increment(stats.error as u64);
    metrics::counter!("factory_briefs_total", "outcome" => "skipped")
        .increment(stats.skipped as u64);
    let total = stats.pass + stats.fail + stats.error + stats.skipped;
    metrics::gauge!("factory_last_cycle_briefs").set(total as f64);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not an assertion on exported metric VALUES (this repo has no
    /// existing pattern for reading back the Prometheus registry in a unit
    /// test — callers assert on the returned `CycleStats` instead, see
    /// `schedule.rs`'s tests) — this just proves `describe`/`record_cycle`
    /// never panic for any `CycleStats` shape, including all-zero.
    #[test]
    fn describe_and_record_cycle_never_panic() {
        describe();
        record_cycle(&CycleStats::default());
        record_cycle(&CycleStats {
            pass: 2,
            fail: 1,
            error: 1,
            skipped: 3,
        });
    }
}
```

This won't compile yet (`crate::factory::schedule::CycleStats` doesn't
exist) — that is Step 2's job; the two files are written together because
they're mutually referential (`metrics` needs `CycleStats`,
`schedule::run_cycle` needs `metrics::record_cycle`).

- [ ] **Step 2: Write `schedule.rs` (config, deps, stats, both run_cycle variants) with its tests**

Create `services/agent-runner/src/factory/schedule.rs`:

```rust
//! The scheduler core (design doc Component 3): `run_cycle_with_bars` is
//! the deterministic, testable core (bars already resolved, no database
//! touch); `run_cycle` is the thin IO wrapper that fetches bars from
//! Timescale then delegates to it (see this plan's Task 4 note on this
//! split); `run` (Task 5) is the production `loop { run_cycle; sleep }`,
//! mirroring `services/core-api/src/reconcile/sweep.rs::run`. A single
//! brief's failure — fetch, pipeline, or promote — is logged + metered and
//! the cycle continues; one bad brief can never abort a cycle.

use std::collections::HashMap;
use std::time::Duration;

use llm::{Provider, Router, Sleeper};

use crate::factory::bars::fetch_bars;
use crate::factory::brief_schedule::ScheduledBrief;
use crate::factory::metrics;
use crate::factory::run_once::run_one_brief;
use crate::pipeline::StrategyBrief;
use crate::promote::client::RegistryClient;
use crate::promote::PromoteConfig;
use crate::prompts::PromptStore;

#[derive(Debug, Clone, PartialEq)]
pub struct FactoryScheduleConfig {
    pub interval: Duration,
    pub lookback: Duration,
    pub span: String,
    pub schedule_path: String,
}

impl FactoryScheduleConfig {
    /// Pure resolution given each var's already-read value — mirrors
    /// `PromoteConfig::resolve`'s hermetic seam, so tests never race on
    /// real `std::env` mutation.
    pub fn resolve(
        enabled: bool,
        interval_secs: Option<u64>,
        lookback_secs: Option<u64>,
        span: Option<String>,
        schedule_path: Option<String>,
    ) -> Option<Self> {
        if !enabled {
            return None;
        }
        Some(Self {
            interval: Duration::from_secs(interval_secs.unwrap_or(3600)),
            lookback: Duration::from_secs(lookback_secs.unwrap_or(30 * 86_400)),
            span: span.unwrap_or_else(|| "1m".to_string()),
            schedule_path: schedule_path
                .unwrap_or_else(|| "services/agent-runner/factory_schedule.yaml".to_string()),
        })
    }

    /// The only function that reads the real environment — a thin wrapper
    /// over `resolve` (mirrors `PromoteConfig::from_env` /
    /// `llm::gate::provider_from_env`). `None` unless
    /// `FACTORY_SCHEDULE_ENABLED=true`.
    pub fn from_env() -> Option<Self> {
        Self::resolve(
            common::config::env_parse("FACTORY_SCHEDULE_ENABLED", false),
            std::env::var("FACTORY_SCHEDULE_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok()),
            std::env::var("FACTORY_BARS_LOOKBACK_SECS")
                .ok()
                .and_then(|v| v.parse().ok()),
            std::env::var("FACTORY_BARS_SPAN").ok(),
            std::env::var("FACTORY_SCHEDULE_PATH").ok(),
        )
    }
}

pub struct FactoryDeps<P: Provider, S: Sleeper, C: RegistryClient> {
    pub router: Router<P, S>,
    pub prompts: PromptStore,
    pub pool: sqlx::PgPool,
    pub client: C,
    pub promote_cfg: PromoteConfig,
    pub schedule: Vec<ScheduledBrief>,
    pub cfg: FactoryScheduleConfig,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CycleStats {
    pub pass: u32,
    pub fail: u32,
    pub error: u32,
    pub skipped: u32,
}

/// The deterministic core: runs every scheduled brief against bars ALREADY
/// resolved in `bars_by_instrument` — never touches the database, so
/// pass/fail/error/skipped counting and one-bad-brief resilience are
/// unit-testable with no live Postgres.
pub async fn run_cycle_with_bars<P, S, C>(
    deps: &FactoryDeps<P, S, C>,
    bars_by_instrument: &HashMap<String, Vec<spec_engine::Bar>>,
) -> CycleStats
where
    P: Provider,
    S: Sleeper,
    C: RegistryClient,
{
    let mut stats = CycleStats::default();

    for scheduled in &deps.schedule {
        let bars = match bars_by_instrument.get(&scheduled.instrument_id) {
            Some(bars) if !bars.is_empty() => bars,
            _ => {
                tracing::info!(
                    instrument_id = %scheduled.instrument_id,
                    "factory: no bars available this cycle; skipping"
                );
                stats.skipped += 1;
                continue;
            }
        };

        let brief = StrategyBrief {
            instrument_id: scheduled.instrument_id.clone(),
            objective: scheduled.objective.clone(),
            context: vec![],
        };

        match run_one_brief(
            &deps.router,
            &deps.prompts,
            &brief,
            bars,
            &deps.promote_cfg,
            &deps.client,
        )
        .await
        {
            Ok(outcome) => match outcome.verdict {
                promotion::check::Verdict::Pass => stats.pass += 1,
                promotion::check::Verdict::Fail => stats.fail += 1,
            },
            Err(error) => {
                tracing::error!(
                    instrument_id = %scheduled.instrument_id,
                    %error,
                    "factory: run_one_brief failed; continuing with the rest of the cycle"
                );
                stats.error += 1;
            }
        }
    }

    stats
}

/// The IO wrapper: fetches each scheduled brief's bars from Timescale over
/// `[now_ns - lookback, now_ns)` THEN runs the deterministic core above. A
/// `fetch_bars` failure for one instrument is logged + counted as `error`
/// (distinct from "no bars", which is `skipped`) and does not stop the
/// rest of the schedule from fetching/running. Emits telemetry once per
/// cycle — the single call site for `metrics::record_cycle`.
pub async fn run_cycle<P, S, C>(deps: &FactoryDeps<P, S, C>, now_ns: i64) -> CycleStats
where
    P: Provider,
    S: Sleeper,
    C: RegistryClient,
{
    let from_ns = now_ns - deps.cfg.lookback.as_nanos() as i64;
    let mut bars_by_instrument = HashMap::new();
    let mut fetch_errors = 0u32;

    for scheduled in &deps.schedule {
        match fetch_bars(
            &deps.pool,
            &scheduled.instrument_id,
            &deps.cfg.span,
            from_ns,
            now_ns,
        )
        .await
        {
            Ok(bars) => {
                bars_by_instrument.insert(scheduled.instrument_id.clone(), bars);
            }
            Err(error) => {
                fetch_errors += 1;
                tracing::error!(
                    instrument_id = %scheduled.instrument_id,
                    %error,
                    "factory: fetch_bars failed; treating this instrument as having no bars this cycle"
                );
            }
        }
    }

    let mut stats = run_cycle_with_bars(deps, &bars_by_instrument).await;
    stats.error += fetch_errors;
    metrics::record_cycle(&stats);
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{CompletionRequest, CompletionResponse, LlmError, MockProvider, NoopSleeper, RouterConfig, Tier, TierPrice};
    use rust_decimal::Decimal;

    use crate::promote::client::FakeRegistryClient;
    use crate::promote::{Registered, RemoteStatus};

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

    const SPEC_JSON: &str = r#"{
  "spec_version": "0.1",
  "id": "factory-schedule-test",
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

    /// Fails the analyst call whenever the request carries `fail_marker` —
    /// lets a test make exactly ONE scheduled brief's pipeline error while
    /// the rest use `inner`'s normal fixtures, proving the cycle survives a
    /// single bad brief.
    struct FlakyProvider<P: Provider> {
        inner: P,
        fail_marker: &'static str,
    }

    impl<P: Provider> Provider for FlakyProvider<P> {
        async fn complete(
            &self,
            req: &CompletionRequest,
        ) -> Result<CompletionResponse, LlmError> {
            let hits_marker = req
                .messages
                .iter()
                .any(|m| m.content.contains(self.fail_marker));
            if hits_marker {
                return Err(LlmError::Status(500, "synthetic failure for test".to_string()));
            }
            self.inner.complete(req).await
        }
    }

    const DAY_NS: i64 = 86_400_000_000_000;

    fn one_trade_bars() -> Vec<spec_engine::Bar> {
        ["12.0", "10.0", "10.0", "12.0", "11.4", "13.0"]
            .into_iter()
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

    fn scheduled(instrument_id: &str, objective: &str) -> ScheduledBrief {
        ScheduledBrief {
            instrument_id: instrument_id.to_string(),
            objective: objective.to_string(),
        }
    }

    /// A lazily-connecting pool that never actually dials anything —
    /// correct for these tests because `run_cycle_with_bars` never touches
    /// `deps.pool`.
    fn unreachable_pool() -> sqlx::PgPool {
        use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
        let options = PgConnectOptions::new()
            .host("unused-in-hermetic-tests.invalid")
            .port(5432)
            .username("unused")
            .password("unused")
            .database("unused");
        PgPoolOptions::new().connect_lazy_with(options)
    }

    fn test_deps<P: Provider>(
        schedule: Vec<ScheduledBrief>,
        provider: P,
    ) -> FactoryDeps<P, NoopSleeper, FakeRegistryClient> {
        FactoryDeps {
            router: Router::new(provider, test_router_config(), NoopSleeper),
            prompts: real_prompts(),
            pool: unreachable_pool(),
            client: FakeRegistryClient::new(
                Registered {
                    id: "unused".to_string(),
                    version: 1,
                },
                RemoteStatus::Approved,
            ),
            promote_cfg: PromoteConfig::resolve(false, None, None, None, None, None).unwrap(),
            schedule,
            cfg: FactoryScheduleConfig {
                interval: Duration::from_secs(3600),
                lookback: Duration::from_secs(30 * 86_400),
                span: "1m".to_string(),
                schedule_path: "unused-in-tests".to_string(),
            },
        }
    }

    #[test]
    fn resolve_returns_none_when_disabled() {
        assert!(FactoryScheduleConfig::resolve(false, None, None, None, None).is_none());
    }

    #[test]
    fn resolve_applies_defaults_when_enabled_with_nothing_else_set() {
        let cfg = FactoryScheduleConfig::resolve(true, None, None, None, None).unwrap();
        assert_eq!(cfg.interval, Duration::from_secs(3600));
        assert_eq!(cfg.lookback, Duration::from_secs(30 * 86_400));
        assert_eq!(cfg.span, "1m");
        assert_eq!(cfg.schedule_path, "services/agent-runner/factory_schedule.yaml");
    }

    #[test]
    fn resolve_applies_every_override_when_enabled() {
        let cfg = FactoryScheduleConfig::resolve(
            true,
            Some(60),
            Some(3600),
            Some("5m".to_string()),
            Some("custom/schedule.yaml".to_string()),
        )
        .unwrap();
        assert_eq!(cfg.interval, Duration::from_secs(60));
        assert_eq!(cfg.lookback, Duration::from_secs(3600));
        assert_eq!(cfg.span, "5m");
        assert_eq!(cfg.schedule_path, "custom/schedule.yaml");
    }

    #[tokio::test]
    async fn run_cycle_with_bars_counts_pass_and_skipped_correctly() {
        let schedule = vec![
            scheduled("AAPL.US", "trend continuation on daily bars"),
            scheduled("MSFT.US", "no bars available for this one"),
        ];
        let deps = test_deps(schedule, happy_path_provider());

        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), one_trade_bars());
        // "MSFT.US" intentionally absent -> skipped.

        let stats = run_cycle_with_bars(&deps, &bars_by_instrument).await;

        assert_eq!(
            stats,
            CycleStats {
                pass: 1,
                fail: 0,
                error: 0,
                skipped: 1
            }
        );
    }

    #[tokio::test]
    async fn run_cycle_with_bars_skips_a_brief_whose_bars_are_present_but_empty() {
        let schedule = vec![scheduled("AAPL.US", "trend continuation on daily bars")];
        let deps = test_deps(schedule, happy_path_provider());
        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), Vec::<spec_engine::Bar>::new());

        let stats = run_cycle_with_bars(&deps, &bars_by_instrument).await;

        assert_eq!(
            stats,
            CycleStats {
                pass: 0,
                fail: 0,
                error: 0,
                skipped: 1
            }
        );
    }

    #[tokio::test]
    async fn one_bad_brief_errors_but_the_rest_of_the_cycle_still_runs() {
        const FAIL_MARKER: &str = "TRIGGER_SYNTHETIC_PIPELINE_FAILURE";
        let schedule = vec![
            scheduled("AAPL.US", "trend continuation on daily bars"),
            scheduled("MSFT.US", &format!("objective containing {FAIL_MARKER}")),
            scheduled("GOOG.US", "trend continuation on daily bars"),
        ];
        let provider = FlakyProvider {
            inner: happy_path_provider(),
            fail_marker: FAIL_MARKER,
        };
        let deps = test_deps(schedule, provider);

        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), one_trade_bars());
        bars_by_instrument.insert("MSFT.US".to_string(), one_trade_bars());
        bars_by_instrument.insert("GOOG.US".to_string(), one_trade_bars());

        let stats = run_cycle_with_bars(&deps, &bars_by_instrument).await;

        assert_eq!(
            stats,
            CycleStats {
                pass: 2,
                fail: 0,
                error: 1,
                skipped: 0
            }
        );
    }

    #[tokio::test]
    async fn run_cycle_with_bars_is_deterministic_given_identical_inputs() {
        let schedule = vec![scheduled("AAPL.US", "trend continuation on daily bars")];
        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), one_trade_bars());

        let deps_a = test_deps(schedule.clone(), happy_path_provider());
        let deps_b = test_deps(schedule, happy_path_provider());

        let stats_a = run_cycle_with_bars(&deps_a, &bars_by_instrument).await;
        let stats_b = run_cycle_with_bars(&deps_b, &bars_by_instrument).await;

        assert_eq!(stats_a, stats_b);
    }
}
```

Modify `services/agent-runner/src/factory/mod.rs` — add `pub mod metrics;`
and `pub mod schedule;`, and extend the re-export line:

```rust
pub mod bars;
pub mod brief_schedule;
pub mod metrics;
pub mod run_once;
pub mod schedule;

pub use brief_schedule::{FactorySchedule, ScheduledBrief};
pub use run_once::run_one_brief;
pub use schedule::{run_cycle, run_cycle_with_bars, CycleStats, FactoryDeps, FactoryScheduleConfig};
```

- [ ] **Step 3: Run the new tests**

Run: `cargo test -p agent-runner --lib factory::schedule:: factory::metrics::`
Expected: all PASS — in particular
`one_bad_brief_errors_but_the_rest_of_the_cycle_still_runs` asserting
`CycleStats { pass: 2, fail: 0, error: 1, skipped: 0 }` (proving resilience:
3 scheduled briefs, 1 synthetic failure, the other 2 still complete).

- [ ] **Step 4: fmt + clippy + full crate test**

Run: `cargo fmt --all --check`
Run: `cargo clippy -p agent-runner --all-targets -- -D warnings`
Run: `cargo test -p agent-runner`
Expected: all PASS.

- [ ] **Step 5: Commit**

```bash
git add services/agent-runner/src/factory/mod.rs \
  services/agent-runner/src/factory/metrics.rs \
  services/agent-runner/src/factory/schedule.rs
git commit -m "feat(agent-runner): scheduler core — run_cycle, CycleStats, telemetry (slice R task 4)"
```

---

## Task 5: `run()` production loop + `main.rs` wiring + disabled-path test

**Files:**
- Modify: `services/agent-runner/src/factory/schedule.rs`
- Modify: `services/agent-runner/src/factory/mod.rs`
- Modify: `services/agent-runner/src/main.rs`

**Interfaces:**
- Produces: `factory::schedule::run(deps: FactoryDeps<P, S, C>)` (loops
  forever: `run_cycle` then `sleep(interval)`); re-exported as
  `agent_runner::factory::run`.
- Consumes: everything from Tasks 1–4; `common::time::now_unix_ns()`
  (already exists, used by `reconcile::sweep` for the same purpose —
  actually reconcile computes its own `after_ns` inline; the exact helper
  this plan uses is confirmed to exist at `crates/common/src/time.rs::now_unix_ns`).

- [ ] **Step 1: Add `run` to `schedule.rs`, append to the end of the file (after the existing `run_cycle` function, before the `#[cfg(test)] mod tests` block)**

Insert into `services/agent-runner/src/factory/schedule.rs`, directly above
the existing `#[cfg(test)] mod tests {` line:

```rust
/// The production loop: run a cycle, then sleep — never dies on a failed
/// cycle (there is no `Result` to fail on here; `run_cycle` already
/// swallows every per-brief and per-fetch error internally). Mirrors
/// `reconcile::sweep::run`'s exact shape. `now_ns` (wall clock) is read
/// only at this edge so `run_cycle`/`run_cycle_with_bars` stay
/// deterministic and directly testable.
pub async fn run<P, S, C>(deps: FactoryDeps<P, S, C>)
where
    P: Provider,
    S: Sleeper,
    C: RegistryClient,
{
    metrics::describe();
    loop {
        let now_ns = common::time::now_unix_ns();
        let stats = run_cycle(&deps, now_ns).await;
        tracing::info!(?stats, "factory: scheduler cycle complete");
        tokio::time::sleep(deps.cfg.interval).await;
    }
}
```

Modify `services/agent-runner/src/factory/mod.rs`'s re-export line to
include `run`:

```rust
pub use schedule::{run, run_cycle, run_cycle_with_bars, CycleStats, FactoryDeps, FactoryScheduleConfig};
```

- [ ] **Step 2: Confirm it compiles (there is no dedicated unit test for `run` itself — it is an infinite loop; its constituent `run_cycle` is already fully tested in Task 4, and this plan's Task 6 exercises `run_cycle` end-to-end against real Postgres)**

Run: `cargo check -p agent-runner`
Expected: compiles cleanly (this is also the check that `FactoryDeps<P, S, C>`
is `Send + 'static` enough to be usable inside `tokio::spawn` in `main.rs`,
Step 3 below — a `Send`-bound violation there would be a compile error, not
a silent runtime bug).

- [ ] **Step 3: Write the failing disabled-path test in `main.rs`, then wire the scheduler spawn**

Replace the whole file `services/agent-runner/src/main.rs`:

```rust
//! The strategy factory: analyst/debate/architect/critic roles via the LLM router. Prompts are hot-reloaded data files in prompts/. Phase 4.
//!
//! Slice N: builds the router from env (mock by default; a real provider
//! requires `LLM_PROVIDER=<real>` + `LLM_LIVE_ENABLED=true` + its key — see
//! `crates/llm/src/gate.rs`). Slice R (THE LAST slice of Phase 4): when
//! `FACTORY_SCHEDULE_ENABLED=true`, also spawns the periodic factory
//! scheduler (`agent_runner::factory::run`) alongside the health/metrics
//! server; unset (the default), this is the same health-only boot every
//! slice before this one has had — no scheduler task, no Postgres
//! connection ever attempted.

use agent_runner::factory::{FactoryDeps, FactorySchedule, FactoryScheduleConfig};
use agent_runner::promote::{HttpRegistryClient, PromoteConfig};
use agent_runner::prompts::PromptStore;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let router = agent_runner::router_boot::build_from_env()?;
    tracing::info!("agent-runner: router built");

    match FactoryScheduleConfig::from_env() {
        Some(cfg) => {
            let deps = build_factory_deps(cfg, router, PromptStore::from_env()).await?;
            tokio::spawn(async move {
                agent_runner::factory::run(deps).await;
            });
            tracing::info!(
                "agent-runner: factory scheduler spawned (FACTORY_SCHEDULE_ENABLED=true)"
            );
        }
        None => {
            tracing::info!("agent-runner: factory scheduler disabled (FACTORY_SCHEDULE_ENABLED unset)");
        }
    }

    common::run("agent-runner").await
}

/// Assembles the scheduler's dependencies: loads `factory_schedule.yaml`,
/// opens the Timescale pool, and builds the registry client from
/// `PromoteConfig::from_env`. Only ever called when the scheduler is
/// enabled — the default (disabled) path never runs this, so it never
/// attempts a Postgres connection.
async fn build_factory_deps(
    cfg: FactoryScheduleConfig,
    router: llm::Router<llm::AnyProvider, llm::TokioSleeper>,
    prompts: PromptStore,
) -> anyhow::Result<FactoryDeps<llm::AnyProvider, llm::TokioSleeper, HttpRegistryClient>> {
    let schedule = FactorySchedule::load(&cfg.schedule_path)
        .map_err(|e| anyhow::anyhow!("loading {}: {e}", cfg.schedule_path))?;

    let pg_cfg = agent_runner::factory::bars::PgConfig::from_env();
    let pool = agent_runner::factory::bars::connect(&pg_cfg)
        .await
        .map_err(|e| anyhow::anyhow!("connecting to Postgres for the factory scheduler: {e}"))?;

    let promote_cfg = PromoteConfig::from_env()?;
    let client = HttpRegistryClient::new(
        promote_cfg.core_api_url.clone(),
        promote_cfg.bot_service_token.clone().unwrap_or_default(),
    );

    Ok(FactoryDeps {
        router,
        prompts,
        pool,
        client,
        promote_cfg,
        schedule,
        cfg,
    })
}

#[cfg(test)]
mod tests {
    use agent_runner::factory::FactoryScheduleConfig;

    /// `main`'s `match FactoryScheduleConfig::from_env() { Some(_) => spawn,
    /// None => log }` takes the `None` arm whenever `FACTORY_SCHEDULE_ENABLED`
    /// is unset — the scheduler (and `build_factory_deps`'s Postgres
    /// connection attempt) is never spawned by default. Mirrors
    /// `ReconcileConfig::from_env`'s own `disabled_by_default_returns_none`
    /// test in `services/core-api/src/reconcile/config.rs`.
    #[test]
    fn factory_scheduler_disabled_by_default_takes_the_none_arm() {
        std::env::remove_var("FACTORY_SCHEDULE_ENABLED");
        assert!(FactoryScheduleConfig::from_env().is_none());
    }
}
```

- [ ] **Step 4: Run the new test**

Run: `cargo test -p agent-runner --bin agent-runner`
Expected: `factory_scheduler_disabled_by_default_takes_the_none_arm` PASSES.

- [ ] **Step 5: Manually verify the disabled-path boot behavior end to end**

Run (with a short timeout so it doesn't hang the session):
```bash
timeout 3 cargo run -p agent-runner --bin agent-runner 2>&1 | head -20
```
Expected: log lines show `"agent-runner: router built"` then
`"agent-runner: factory scheduler disabled (FACTORY_SCHEDULE_ENABLED unset)"`
then `"service listening"` (from `common::run`) — no Postgres-connection
log line, no panic, and the process just serves health/metrics until the
timeout kills it (exit via `SIGTERM`/timeout is expected here, not a
failure).

- [ ] **Step 6: fmt + clippy + full crate test**

Run: `cargo fmt --all --check`
Run: `cargo clippy -p agent-runner --all-targets -- -D warnings`
Run: `cargo test -p agent-runner`
Expected: all PASS.

- [ ] **Step 7: Commit**

```bash
git add services/agent-runner/src/factory/mod.rs \
  services/agent-runner/src/factory/schedule.rs \
  services/agent-runner/src/main.rs
git commit -m "feat(agent-runner): wire the factory scheduler into main.rs, gated OFF by default (slice R task 5)"
```

---

## Task 6: Postgres-gated end-to-end scheduler test

**Files:**
- Create: `services/agent-runner/tests/factory_schedule_it.rs`

**Interfaces:**
- Consumes: `agent_runner::factory::{FactoryDeps, FactoryScheduleConfig,
  ScheduledBrief, run_cycle}`, `agent_runner::promote::{HttpRegistryClient,
  PromoteConfig}`, `agent_runner::prompts::PromptStore`,
  `core_api::strategy_registry::{router, StrategyRegistryState, db}`,
  `core_api::oms::db::run_migrations` (all pre-existing; `core-api` is
  already a dev-dependency of `agent-runner` per Task 1's `Cargo.toml`).

- [ ] **Step 1: Write the Postgres-gated end-to-end test**

Create `services/agent-runner/tests/factory_schedule_it.rs`:

```rust
//! Postgres-gated end-to-end: seeded `md_bars_1m` bars -> `run_cycle` (mock
//! LLM, `AGENT_SUBMIT_ENABLED` armed) -> a REAL registry write. Proves the
//! whole chain from Timescale bars through to a `strategies` row, not just
//! each piece in isolation (`bars.rs`'s own Postgres-gated tests prove
//! `fetch_bars` alone; `promote_registry_it.rs` proves the registry client
//! alone). Mirrors `promote_registry_it.rs`'s pool/cleanup/spawn_registry
//! pattern exactly, extended with a seeded `md_bars_1m` table.
//!
//! Run with:
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
//!   cargo test -p agent-runner --test factory_schedule_it -- --ignored`

use std::time::Duration;

use agent_runner::factory::{run_cycle, FactoryDeps, FactoryScheduleConfig, ScheduledBrief};
use agent_runner::promote::{HttpRegistryClient, PromoteConfig};
use agent_runner::prompts::PromptStore;
use core_api::strategy_registry::{router, StrategyRegistryState};
use llm::{MockProvider, NoopSleeper, Router, RouterConfig, Tier, TierPrice};
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use sqlx::types::chrono::{DateTime, Utc};

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    core_api::oms::db::run_migrations(&pool).await.unwrap();
    ensure_md_bars_1m_table(&pool).await;
    pool
}

/// `CREATE TABLE IF NOT EXISTS` is NOT safe against concurrent callers in
/// Postgres — two sessions can both pass the existence check before either
/// commits, and the loser gets a duplicate-key error on `pg_type`
/// (SQLSTATE `23505`) instead of a clean no-op. This file's tests run
/// alongside `factory::bars::postgres_tests` (which creates this same
/// table) under `cargo test -p agent-runner -- --ignored`, so swallow
/// exactly that race outcome.
async fn ensure_md_bars_1m_table(pool: &sqlx::PgPool) {
    let result = sqlx::query(
        "CREATE TABLE IF NOT EXISTS md_bars_1m ( \
            ts_open timestamptz NOT NULL, \
            instrument_id text NOT NULL, \
            span text NOT NULL, \
            source smallint NOT NULL, \
            ts_open_ns bigint NOT NULL, \
            open numeric NOT NULL, \
            high numeric NOT NULL, \
            low numeric NOT NULL, \
            close numeric NOT NULL, \
            volume numeric NOT NULL, \
            trade_count bigint NOT NULL, \
            UNIQUE (ts_open, instrument_id, span, source) \
        )",
    )
    .execute(pool)
    .await;
    if let Err(sqlx::Error::Database(db_error)) = &result {
        if db_error.code().as_deref() == Some("23505") {
            return;
        }
    }
    result.unwrap();
}

/// Per-id/per-instrument cleanup, NOT a table-wide `TRUNCATE` — see
/// `promote_registry_it.rs`'s own doc comment on why (a shared `TRUNCATE`
/// races with other concurrently-running `#[ignore]`d tests in this
/// crate). Child table first for the FK.
async fn cleanup(pool: &sqlx::PgPool, id: &str) {
    sqlx::query("DELETE FROM strategy_promotions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

fn to_timestamptz(ts_ns: i64) -> DateTime<Utc> {
    let secs = ts_ns.div_euclid(1_000_000_000);
    let nsecs = ts_ns.rem_euclid(1_000_000_000) as u32;
    DateTime::<Utc>::from_timestamp(secs, nsecs).unwrap()
}

async fn seed_bar(pool: &sqlx::PgPool, instrument_id: &str, ts_open_ns: i64, price: &str) {
    let p: Decimal = price.parse().unwrap();
    sqlx::query(
        "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) \
         VALUES ($1, $2, '1m', 0, $3, $4, $4, $4, $4, 0, 1) \
         ON CONFLICT (ts_open, instrument_id, span, source) DO NOTHING",
    )
    .bind(to_timestamptz(ts_open_ns))
    .bind(instrument_id)
    .bind(ts_open_ns)
    .bind(p)
    .execute(pool)
    .await
    .unwrap();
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

fn happy_path_provider(id: &str) -> MockProvider {
    let spec_json = format!(
        r#"{{
  "spec_version": "0.1",
  "id": "{id}",
  "universe": {{ "asset_class": "us_equity", "symbols": ["AAPL.US"] }},
  "data": ["bars_1m"],
  "signals": [{{ "id": "fast_slow", "type": "sma_cross", "fast": 2, "slow": 3 }}],
  "entry": {{ "rule": "all_signals", "order_type": "market" }},
  "exit": {{ "stop_loss_pct": 4.0, "take_profit_pct": 6.0 }},
  "sizing": {{ "method": "fixed_fraction", "position_pct": 25.0 }},
  "risk": {{ "max_positions": 5, "max_gross_exposure": 1.25, "daily_loss_kill_pct": 5.0, "max_drawdown_kill_pct": 25.0 }},
  "schedule": {{ "evaluate": "on_bar_close", "timeframe": "1d" }}
}}"#
    );
    let envelope = format!(r#"{{"spec": {spec_json}, "stated_metrics": {{"risk_reward": "1.5"}}}}"#);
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

fn real_prompts() -> PromptStore {
    PromptStore::load(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts"))
}

const DAY_NS: i64 = 86_400_000_000_000;

#[tokio::test]
#[ignore]
async fn run_cycle_armed_registers_and_promotes_a_pass_strategy_end_to_end() {
    const ID: &str = "factory-schedule-it-e2e";
    let pool = pool().await;
    cleanup(&pool, ID).await;

    // Same 6-bar SmaCross(2,3) fixture as `pipeline_to_report_it.rs` — one
    // completed, profitable round trip, num_trades = 1.
    let closes = ["12.0", "10.0", "10.0", "12.0", "11.4", "13.0"];
    for (i, price) in closes.iter().enumerate() {
        seed_bar(&pool, ID, i as i64 * DAY_NS, price).await;
    }

    let base_url = spawn_registry(pool.clone()).await;
    let client = HttpRegistryClient::new(base_url, "test-token".to_string());
    let promote_cfg =
        PromoteConfig::resolve(true, Some("test-token".to_string()), None, None, None, None)
            .unwrap();
    let router = Router::new(happy_path_provider(ID), test_router_config(), NoopSleeper);

    let deps = FactoryDeps {
        router,
        prompts: real_prompts(),
        pool: pool.clone(),
        client,
        promote_cfg,
        schedule: vec![ScheduledBrief {
            instrument_id: ID.to_string(),
            objective: "trend continuation on daily bars".to_string(),
        }],
        cfg: FactoryScheduleConfig {
            interval: Duration::from_secs(3600),
            lookback: Duration::from_secs(30 * 86_400),
            span: "1m".to_string(),
            schedule_path: "unused-in-this-test".to_string(),
        },
    };

    // now_ns just past the last seeded bar (5 * DAY_NS); the 30-day
    // lookback comfortably covers all 6 seeded bars (0..5 * DAY_NS).
    let now_ns = 10 * DAY_NS;
    let stats = run_cycle(&deps, now_ns).await;

    assert_eq!(stats.pass, 1);
    assert_eq!(stats.fail, 0);
    assert_eq!(stats.error, 0);
    assert_eq!(stats.skipped, 0);

    let rows = core_api::strategy_registry::db::get_by_id(&pool, ID)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].status,
        core_api::strategy_registry::db::StrategyStatus::Approved
    );

    cleanup(&pool, ID).await;
}
```

- [ ] **Step 2: Run the test against the real Postgres**

Run:
```bash
SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
  cargo test -p agent-runner --test factory_schedule_it -- --ignored
```
Expected: PASS — `run_cycle` returns `CycleStats { pass: 1, fail: 0,
error: 0, skipped: 0 }` and the `strategies` row's status is `Approved`.

- [ ] **Step 3: fmt + clippy (integration test files are covered by `--all-targets`)**

Run: `cargo fmt --all --check`
Run: `cargo clippy -p agent-runner --all-targets -- -D warnings`
Expected: both PASS (clippy compiles `#[ignore]`d tests too — it type-checks
everything under `--all-targets`, it just doesn't execute `#[ignore]`d test
bodies at `cargo test` time).

- [ ] **Step 4: Commit**

```bash
git add services/agent-runner/tests/factory_schedule_it.rs
git commit -m "test(agent-runner): Postgres-gated end-to-end factory scheduler test (slice R task 6)"
```

---

## Task 7: Full workspace gate

**Files:** none (verification only).

- [ ] **Step 1: Full offline gate**

Run: `just lint` (= `cargo fmt --all --check` && `cargo clippy --workspace --all-targets -- -D warnings`)
Run: `just test` (= `cargo test --workspace`)
Run: `just contracts` (= `python3 scripts/validate_contracts.py`)
Expected: all PASS — `cargo test --workspace` runs every crate's default
(non-`#[ignore]`) test suite, including all of Tasks 1–5's new tests; the
`#[ignore]`d Postgres tests from Tasks 3 and 6 are correctly skipped, not
failed.

- [ ] **Step 2: The `llm` crate-boundary guardrail**

Run: `cargo test -p llm --test boundary`
Expected: PASS — `only_agent_runner_depends_on_llm` still holds; this
plan's `Cargo.toml` change only added `sqlx` (promoted from dev) and
`serde_yaml` to `agent-runner`, neither of which is `llm`, and no other
workspace member's `Cargo.toml` changed.

- [ ] **Step 3: Live-Postgres confirmation (both `#[ignore]`d suites together, one process)**

Run:
```bash
SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
  cargo test -p agent-runner -- --ignored
```
Expected: PASS — this runs `factory::bars::postgres_tests::*` (3 tests,
lib target), `factory_schedule_it::run_cycle_armed_registers_and_promotes_a_pass_strategy_end_to_end`
(1 test, this new integration target), and slice Q's pre-existing
`promote_registry_it.rs` (2 tests) all together, proving no interference
between this plan's new Postgres-gated tests and slice Q's.

- [ ] **Step 4: No further commit needed** — Task 7 is verification-only;
if any step above surfaces a problem, fix it in the offending task's files,
re-run that task's own gate (Step in that task), then re-run this task's
steps from the top before considering the plan complete.

---

## Self-review notes (spec ambiguities resolved while writing this plan)

1. **`run_cycle` split into `run_cycle` + `run_cycle_with_bars`.** The
   design doc names one function as "the deterministic testable unit," but
   also requires its tests to use "mock LLM, injected/seeded bars" without
   Postgres — irreconcilable with `run_cycle` calling `fetch_bars(pool,
   ...)` directly (a real `sqlx::PgPool` query). Resolved by splitting into
   a pure core (`run_cycle_with_bars`, unit-tested with zero I/O) and a
   thin fetch-then-delegate wrapper (`run_cycle`, matching the design's
   exact public signature and behavior) — mirroring this same crate's
   already-established `PromoteConfig::resolve`/`from_env` pattern. Task 6's
   Postgres-gated test exercises the full `run_cycle` (fetch + core)
   end-to-end, so the design's intent (`run_cycle` as THE testable
   Timescale-integrated entry point) is still fully covered, just split
   across the default gate (core logic) and the `#[ignore]`d gate (the
   fetch wrapper).
2. **`FactoryScheduleConfig` gained a pure `resolve()` beneath `from_env()`.**
   Not in the design doc's snippet, but purely additive (the documented
   `from_env() -> Option<Self>` signature is unchanged) and directly
   mirrors `PromoteConfig::resolve`/`from_env` and `llm::gate::resolve`/
   `provider_from_env` — both already-established patterns in this exact
   crate, chosen specifically so config-resolution tests never mutate real
   `std::env` (avoiding a parallel-test race that a naive
   `std::env::set_var`-based test suite would otherwise have, since
   `cargo test` runs a crate's unit tests concurrently by default).
3. **"empty/missing file handled" (design doc, `FactorySchedule::load`
   testing bullet).** Resolved as: a missing file or malformed YAML is a
   clean `FactoryError::Schedule` (never a panic, never a crash) — "handled"
   means gracefully erroring, not silently producing an empty schedule. A
   YAML file that IS valid but has no `briefs` key (e.g. `{}` — an operator
   scaffold with nothing configured yet) parses to an empty
   `Vec<ScheduledBrief>` via `#[serde(default)]`, which is the "empty...
   handled" case distinct from "missing".
4. **`fetch_bars` failure inside `run_cycle`.** The design doc only
   explicitly states what happens when `fetch_bars` returns `Ok(vec![])`
   (empty ⇒ `skipped`). This plan treats a `fetch_bars` `Err` (e.g. the DB
   connection drops mid-cycle) as `error` — a distinct, more severe outcome
   than "no bars available" — while still never aborting the rest of the
   cycle, consistent with the design's "never dies on error" constraint.
5. **`main.rs`'s "disabled-path" test.** The design doc asks for a
   test/assert that the default boot never spawns the scheduler or touches
   Postgres. Since `main()` itself is not unit-testable (it blocks forever
   on `axum::serve`), this plan pins the CONTRACT `main()`'s `match`
   branches on — `FactoryScheduleConfig::from_env().is_none()` by default —
   exactly mirroring how `ReconcileConfig`'s own equivalent gate is tested
   in this codebase (`disabled_by_default_returns_none`), plus an actual
   manual `timeout cargo run` smoke check (Task 5, Step 5) as the
   full-integration proof the log lines and absence-of-Postgres-connection
   hold in practice.
6. **`metrics` crate as an explicit dependency.** The design doc doesn't
   call this out, but `factory::metrics` (Task 4) calls
   `metrics::counter!`/`describe_counter!`/`gauge!`/`describe_gauge!`
   directly, which requires `metrics = { workspace = true }` in
   `agent-runner`'s own `Cargo.toml` — it was previously only pulled in
   transitively (via `common`), which is not sufficient for `agent-runner`'s
   own code to invoke the `metrics::` macros. Added to Task 1's `Cargo.toml`
   edit (the only dependency edit in this plan) rather than deferred to
   Task 4, so every task after Task 1 builds cleanly standalone.
7. **`CREATE TABLE IF NOT EXISTS md_bars_1m` is not safe under concurrent
   `#[ignore]`d test execution.** Discovered empirically while verifying
   this plan (see "Verification performed" below): two of Task 3's three
   Postgres-gated tests failed with `PgDatabaseError` `23505` ("duplicate
   key value violates unique constraint pg_type_typname_nsp_index") when
   run together, because `cargo test` runs `#[ignore]`d tests in the same
   binary in parallel by default, and Postgres's `CREATE TABLE IF NOT
   EXISTS` is not atomic against a concurrent racer — both sessions can
   pass the existence check before either commits. Fixed by wrapping the
   `CREATE TABLE` in both Task 3 (`bars.rs`) and Task 6
   (`factory_schedule_it.rs`) with a check that swallows exactly SQLSTATE
   `23505` (a concurrent caller won the race — table now exists either
   way) and re-`unwrap()`s any other error. Verified stable across 3
   repeated runs of the full `#[ignore]`d suite after the fix (zero
   failures each time — see below).

---

## Verification performed while writing this plan

Every task's exact code was written into the real workspace
(`services/agent-runner/`) and driven for real — not re-derived or assumed
— before this plan was finalized, then reverted (`git checkout .` +
scoped `git clean -fd`) leaving only this plan file. Results:

- `cargo test -p agent-runner --lib factory` (Tasks 1–5's unit tests):
  **17 passed, 0 failed, 3 ignored** (the ignored 3 are Task 3's
  Postgres-gated `bars::postgres_tests`). Includes
  `one_bad_brief_errors_but_the_rest_of_the_cycle_still_runs` asserting
  `CycleStats { pass: 2, fail: 0, error: 1, skipped: 0 }` — the load-bearing
  resilience property.
- `cargo test -p agent-runner --bin factory_run` (Task 2, the CLI):
  **3 passed, 0 failed** — refactor is behavior-preserving.
- `cargo test -p agent-runner --bin agent-runner` (Task 5, `main.rs`):
  **1 passed** (`factory_scheduler_disabled_by_default_takes_the_none_arm`).
- Manual boot smoke test: `BIND_ADDR=0.0.0.0:18099 ./target/debug/agent-runner`
  with `FACTORY_SCHEDULE_ENABLED` unset logged, in order: `"llm provider
  resolved" mode=mock` → `"agent-runner: router built"` → `"agent-runner:
  factory scheduler disabled (FACTORY_SCHEDULE_ENABLED unset)"` →
  `"service listening" addr=0.0.0.0:18099` — confirming no scheduler task
  and no Postgres connection attempt on the default path.
- `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading
  cargo test -p agent-runner --lib factory::bars::postgres_tests --
  --ignored` (Task 3): **3 passed, 0 failed** (after the SQLSTATE-23505 fix
  above; failed 2/3 before it, confirming the race was real, not
  hypothetical).
- Same URL, `cargo test -p agent-runner --test factory_schedule_it --
  --ignored` (Task 6): **1 passed, 0 failed** on the first run —
  `run_cycle` returned `CycleStats { pass: 1, fail: 0, error: 0, skipped: 0
  }` and `core_api::strategy_registry::db::get_by_id` confirmed the
  `strategies` row's status was `Approved`.
- `cargo fmt --all --check` and `cargo clippy --workspace --all-targets --
  -D warnings`: clean workspace-wide (fmt needed one auto-apply pass after
  Tasks 2 and 5's multi-line calls; clippy was clean throughout, no
  warnings at any point).
- `cargo test --workspace`: **exit 0**, every one of 59 `test result: ok`
  blocks across the whole workspace, zero failures, zero unexpected
  ignores (agent-runner's lib: 90 passed, 0 failed, 3 ignored — matching
  the 17 above plus the pipeline/promote suites already in the crate).
- `cargo test -p llm --test boundary`: **5 passed, 0 failed** —
  `only_agent_runner_depends_on_llm` unaffected by this plan's `Cargo.toml`
  changes (`sqlx` promoted from dev, `serde_yaml` and `metrics` added,
  none of them `llm`).
- `python3 scripts/validate_contracts.py`: all 6 checks `ok` (unaffected —
  this plan touches no contract/schema file).
- `SUBMIT_TEST_URL=... cargo test -p agent-runner -- --ignored` (Task 7,
  Step 3 — all `#[ignore]`d tests in the package together, one process):
  **6 passed, 0 failed** (3 `bars::postgres_tests` + 1
  `factory_schedule_it` + 2 pre-existing `promote_registry_it`), repeated
  3 times with identical zero-failure results each time — confirms no
  interference between this plan's new Postgres-gated tests and slice Q's.
- After verification, `git status` was confirmed clean except for this
  plan file (untracked) — every implementation file was reverted.
