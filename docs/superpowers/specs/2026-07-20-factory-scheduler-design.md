# Phase 4 Slice R — factory scheduler + telemetry + Timescale bars — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-4-factory-scheduler` (stacked on `main` — slices N–Q are merged).
**Depends on:** slice P (`pipeline::run_pipeline`), slice Q (`promote::run::promote`,
`factory_run` bin, `PromoteConfig`, `RegistryClient`/`HttpRegistryClient`), the
consolidator's `md_bars_1m` hypertable, `crates/common` (config/telemetry/run).
**The LAST slice of Phase 4** — completes the strategy factory and the
build-through-phase-4 mandate.

## Goal

Run the LLM strategy factory **on a schedule**: a gated periodic loop that, each
tick, runs the pipeline → backtest → gate → (optionally) registry-submit for every
configured brief, using **real bars from Timescale**, and emits **telemetry** through
the Prometheus exporter the service already serves. Everything stays mocked/paper
and disarmed by default; going live remains a separate values-file promotion.

## Non-negotiable constraints (inherited)

- **LLMs propose, deterministic systems execute (#1).** Unchanged — the scheduler
  just drives the existing `run_pipeline → promote` chain; `promote`'s deterministic
  gate still decides.
- **Gated OFF by default, layered.** The scheduler is off unless
  `FACTORY_SCHEDULE_ENABLED=true` (health-only boot otherwise, as today). Even when
  the scheduler is ON, the registry **write** stays independently gated by
  `AGENT_SUBMIT_ENABLED` (default off), and the LLM stays mocked
  (`LLM_LIVE_ENABLED` off). Confirm-before-live still holds — no path spends or
  writes live under default config.
- **LLM only from agent-runner; mocked; no real spend; no real API in non-ignored
  tests.** The scheduler lives in the agent-runner package. Every unit test uses
  `MockProvider` + injected bars + a `FakeRegistryClient`.
- **Money is Decimal; no proto/contract/schema change.** Bars parse to `Decimal` at
  the DB boundary. `md_bars_1m` is read-only here (consolidator owns writes); no
  migration, no contract change.
- **Never dies on error.** A single brief's failure (pipeline/backtest/DB) is logged
  + metered and the cycle continues — mirrors `reconcile::sweep::run`.

## Data flow

```
factory_schedule.yaml ── FactorySchedule::load ──► Vec<ScheduledBrief>
                                                     │  (per tick, per brief)
   md_bars_1m (Timescale) ── fetch_bars(instrument, span, window) ──► Vec<Bar>
                                                     ▼
   run_one_brief: StrategyBrief ─► run_pipeline (mock) ─► Candidate
                                     ─► promote(candidate, bars, cfg, client)
                                                     ▼
                        PromotionOutcome (dry-run unless AGENT_SUBMIT_ENABLED)
                                                     ▼
                     metrics: factory_briefs_total{outcome}, cycle gauges
```

## Component 1 — the reusable single cycle (`factory/run_once.rs`)

Factor the inline logic out of `factory_run.rs::main` into one function both the CLI
and the scheduler call:

```rust
pub async fn run_one_brief<P: Provider, S: Sleeper>(
    router: &Router<P, S>, prompts: &PromptStore,
    brief: &StrategyBrief, bars: &[spec_engine::Bar],
    promote_cfg: &PromoteConfig, client: &impl RegistryClient,
) -> Result<PromotionOutcome, FactoryError>
```
`run_pipeline(router, prompts, brief, &PipelineConfig::default())` → `promote(&candidate,
bars, promote_cfg, client)`. Bars are supplied by the caller (CLI: NDJSON via
`NdjsonBarSource`; scheduler: Timescale) — `promote` already takes `&[Bar]`, so no
`BarSource` trait is involved. `factory_run.rs` is refactored to call this (its
observable behavior/output unchanged; a test asserts the CLI still works).

## Component 2 — Timescale bar fetch (`factory/bars.rs`)

The deferred-from-Q "Timescale-backed bars", done as an **async fetch** (not the
backtester's *sync* `BarSource` trait — that would force a block-on):

```rust
pub async fn fetch_bars(pool: &sqlx::PgPool, instrument_id: &str, span: &str,
    from_ns: i64, to_ns: i64) -> Result<Vec<spec_engine::Bar>, FactoryError>
```
```sql
SELECT ts_open_ns, open, high, low, close, volume FROM md_bars_1m
WHERE instrument_id = $1 AND span = $2 AND ts_open_ns >= $3 AND ts_open_ns < $4
ORDER BY ts_open_ns
```
maps each row → `spec_engine::Bar { ts_ns, open, high, low, close, volume }` (all
`Decimal`, `NUMERIC` columns; `volume` NULL→0). `span = "1m"` (only 1m is stored;
`run_backtest` rolls up to the spec's timeframe internally). An instrument with no
rows → `Ok(vec![])`; the scheduler **skips** it (logs + meters `skipped`), never
crashes. `PgConfig::from_env()` mirrors the consolidator's `db.rs` (`PGHOST/…`).

## Component 3 — the scheduler (`factory/schedule.rs`)

```rust
pub struct FactoryScheduleConfig { pub interval: Duration, pub lookback: Duration,
    pub span: String, pub schedule_path: String }
impl FactoryScheduleConfig {
    pub fn from_env() -> Option<Self>   // None unless FACTORY_SCHEDULE_ENABLED=true
}
pub struct FactoryDeps<P: Provider, S: Sleeper, C: RegistryClient> {
    pub router: Router<P, S>, pub prompts: PromptStore, pub pool: sqlx::PgPool,
    pub client: C, pub promote_cfg: PromoteConfig, pub schedule: Vec<ScheduledBrief>,
    pub cfg: FactoryScheduleConfig,
}
pub struct CycleStats { pub pass: u32, pub fail: u32, pub error: u32, pub skipped: u32 }
pub async fn run_cycle(deps: &FactoryDeps<..>, now_ns: i64) -> CycleStats  // ONE tick — the testable unit
pub async fn run(deps: FactoryDeps<..>)                                    // loop { run_cycle(now); sleep(interval) }
```
- `FactoryScheduleConfig::from_env()` reads `FACTORY_SCHEDULE_ENABLED` (default
  false → `None`), `FACTORY_SCHEDULE_INTERVAL_SECS` (default 3600),
  `FACTORY_BARS_LOOKBACK_SECS` (default e.g. 30 days), `FACTORY_BARS_SPAN`
  (default `1m`), `FACTORY_SCHEDULE_PATH` (default
  `services/agent-runner/factory_schedule.yaml`).
- `run_cycle` is the deterministic, testable unit: takes `now_ns` explicitly (no
  internal clock) → for each `ScheduledBrief`: `fetch_bars(pool, instrument, span,
  now-lookback, now)` → empty ⇒ `skipped++`; else `run_one_brief` → `Ok` ⇒
  `pass++`/`fail++` by `outcome.verdict`; `Err` ⇒ `error++` (logged, cycle
  continues). Emits per-brief + cycle metrics.
- `run` is the thin production loop: `loop { run_cycle(&deps, now_ns()).await; sleep(interval).await; }` — `now_ns()` (wall clock) only at this edge, so `run_cycle` stays deterministic for tests.

## Component 4 — the schedule data file (`factory_schedule.yaml`)

A new DATA file (operator-authored, like prompts) listing briefs:
```yaml
briefs:
  - instrument_id: BTC-USD.X
    objective: "mean-reversion on the 1h timeframe, tight risk"
  - instrument_id: ETH-USD.X
    objective: "trend-following breakout, conservative sizing"
```
`ScheduledBrief { instrument_id: String, objective: String }` (serde-yaml);
`FactorySchedule::load(path) -> Result<Vec<ScheduledBrief>, FactoryError>`. Each maps
to a `StrategyBrief { instrument_id, objective, context: vec![] }` (untrusted
`context` stays empty here — news/social ingestion is a later concern; if added, it
routes through `guardrail::neutralize` per slice O). Instrument ids should exist in
`contracts/registry/instruments.yaml` (validated-warned, not hard-failed).

## Component 5 — telemetry (`factory/metrics.rs` or inline)

Through the Prometheus exporter `common::run` already serves at `/metrics`; repo
convention = `describe_counter!`/`describe_gauge!` once + `counter!`/`gauge!`
(NO histograms — none exist in the repo):
- `factory_cycles_total` (counter) — cycles run.
- `factory_briefs_total{outcome}` (counter) — `outcome` ∈ pass|fail|error|skipped.
- `factory_last_cycle_briefs` (gauge) — briefs processed last cycle.
Alongside slice-N's existing `llm_cost_micros_total`, this gives cost + throughput +
verdict visibility for free once the scheduler runs.

## Component 6 — wiring (`main.rs`)

```rust
// after building router + prompts:
match FactoryScheduleConfig::from_env() {
    Some(cfg) => { let deps = build_factory_deps(cfg, router, prompts)?;   // pool, client, schedule load
                   tokio::spawn(async move { factory::schedule::run(deps).await }); }
    None => tracing::info!("factory scheduler disabled (FACTORY_SCHEDULE_ENABLED unset)"),
}
common::run("agent-runner").await   // health + /metrics, as today
```
Default config → the `None` arm → today's health-only boot, unchanged. `agent-runner`
`Cargo.toml` gains `sqlx` + `serde_yaml` as real deps (both already in the workspace;
`sqlx` was dev-only from Q — promote it). The `llm` boundary test stays green.

## Error model

`FactoryError` (`thiserror`): `Pipeline(#[from] PipelineError)`, `Promote(#[from]
PromoteError)`, `Bars(String)` (sqlx/db), `Schedule(String)` (yaml/config). Per-brief
errors are caught inside `run_cycle` (logged + `error++`), never propagated out of a
cycle — the loop is unkillable by one bad brief.

## Testing

- **`FactorySchedule::load`:** a YAML fixture → the expected `Vec<ScheduledBrief>`;
  malformed YAML → `Schedule` error; empty/missing file handled.
- **`fetch_bars` (Postgres-gated `#[ignore]`, seeds `md_bars_1m`):** seeded rows for
  an instrument → returned in `ts_open_ns` order with correct `Decimal` OHLCV;
  unknown instrument → empty; span filter respected.
- **`run_one_brief` (mock LLM + fixture bars + FakeRegistryClient):** yields a
  `PromotionOutcome` matching the composed gate; disarmed ⇒ no registry call
  (reuses slice-Q coverage; this proves the refactor preserves behavior).
- **`run_cycle` (the core unit — mock LLM, injected/seeded bars, fake client,
  fixed `now_ns`):** a schedule of N briefs → correct `CycleStats`
  (pass/fail/error/skipped); a brief whose `fetch_bars` is empty ⇒ `skipped`, not a
  crash; a brief whose pipeline errors ⇒ `error++` **and the other briefs still
  run** (one bad brief can't abort the cycle); determinism (same inputs ⇒ same
  stats). Metrics emitted (assert on `CycleStats`, the observable summary).
- **`factory_run` CLI unchanged:** the refactor keeps its existing behavior/output
  (its slice-Q tests stay green).
- **Postgres-gated end-to-end (`#[ignore]`):** seed `md_bars_1m` + spin the real
  registry router (slice-Q pattern) → `run_cycle` with `AGENT_SUBMIT_ENABLED` armed
  → assert a `strategies` row registered + promoted. Verified against a live Postgres.
- **`main.rs` default boot:** `FACTORY_SCHEDULE_ENABLED` unset → scheduler not
  spawned (health-only), no DB connection attempted.
- Full offline gate (fmt + clippy `-D warnings` + `cargo test --workspace`) + `llm`
  boundary test + contracts validator.

## File structure

```
services/agent-runner/
  Cargo.toml                    # sqlx dev→real; + serde_yaml
  factory_schedule.yaml         # NEW — operator-authored brief list (DATA)
  src/
    lib.rs                      # + pub mod factory
    main.rs                     # + conditional scheduler spawn
    bin/factory_run.rs          # refactored to call factory::run_one_brief
    factory/
      mod.rs                    # FactoryError, re-exports
      schedule.rs               # FactoryScheduleConfig, FactoryDeps, CycleStats, run_cycle, run
      run_once.rs               # run_one_brief
      bars.rs                   # fetch_bars (Timescale), PgConfig
      brief_schedule.rs         # ScheduledBrief, FactorySchedule::load (yaml)
      metrics.rs                # describe + emit helpers
    tests/factory_schedule_it.rs  # Postgres-gated end-to-end (#[ignore])
```

## Out of scope (YAGNI / post-phase-4)

- **News/social context in scheduled briefs** — `context` stays empty; when added it
  routes through `guardrail::neutralize` (slice O). 
- **Per-brief cadence / cron expressions** — one global interval for all briefs v1.
- **Backfilling `md_bars_1m`** / running the data spine — the scheduler reads
  whatever bars exist and skips instruments with none.
- **Graceful shutdown / SIGTERM** — no service in the repo does this yet; not
  introduced here.
- **Going live** (real LLM, live Alpaca, prod deploy) — separate values-file
  promotion; confirm-before-live stands.
- **A factory UI** — separate scope.
