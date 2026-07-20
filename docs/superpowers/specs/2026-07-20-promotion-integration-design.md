# Phase 4 Slice Q — promotion-pipeline integration (agent Candidate → registry) — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-4-promotion-integration` (stacked on `phase-4-agent-pipeline`).
**Depends on:** slice P (`agent-runner` `run_pipeline` → `Candidate`), Phase-3
`crates/promotion` (`geometry`/`check`/`fold_backtest_gates`), `tools/backtester`
(`run_backtest`, `NdjsonBarSource`), `services/core-api` strategy_registry
(`POST /strategies`, `POST /strategies/{id}/versions/{v}/promotion`, service-bearer
auth). Slice Q of Phase 4.

## Goal

Close the loop: take the agent's `Candidate` (a proposed spec + geometry-only
gate), run the **backtest**, fold the backtest gates in, assemble the
`PromotionReport`, and **submit it to the registry** end-to-end — register the
spec, then record the promotion with the verdict (Pass→Approved, Fail→Rejected).
`agent-runner` submits directly. A one-shot binary runs the whole factory for one
brief. LLM stays mocked (no spend); the registry **write** is gated OFF by default.

## The gap this fills

Slice P's `Candidate.gate` comes from `check::check(recompute(&spec),
Some(claims), &GateConfig::default())` — **geometry only**, no backtest
(`run.rs:159-164`). Slice Q adds the backtest run + `check::fold_backtest_gates`
+ the registry submission that slice P deliberately deferred.

## Non-negotiable constraints (inherited)

- **LLMs propose, deterministic systems execute (#1).** The backtest + the folded
  gate are the decision; no LLM number is trusted. `PromotionReport.gate.verdict`
  drives the registry status transition.
- **LLM only from agent-runner; mocked by default; no real spend.** The one-shot
  binary lives in the `agent-runner` package (keeps `llm` within its boundary —
  the CI boundary test still passes). Every test uses `MockProvider`.
- **Registry write is gated OFF by default.** `AGENT_SUBMIT_ENABLED` (default
  `false`, via `common::config::env_parse`) mirrors `SUBMIT_ENABLED` /
  `LLM_LIVE_ENABLED`: the pipeline + backtest + report all run, but the registry
  POSTs happen only when armed. Off → a dry-run that logs the report + verdict and
  makes **no** HTTP call. Confirm-before-arming stands.
- **Money is Decimal; no proto/contract/schema change.** `PromotionReport` /
  `BacktestSummary` fields are `Decimal`/integers. Registry endpoints + migration
  `0005` are unchanged (this slice only *calls* them).
- **Service-token auth reuse.** Registry writes present
  `Authorization: Bearer <BOT_SERVICE_TOKEN>` — the exact path core-api's
  `require_auth` already accepts for `role: service` (no new auth).

## Component 1 — lift `PromotionReport` into `crates/promotion` (shared wire contract)

`PromotionReport` + `BacktestSummary` currently live in `tools/promote/src/report.rs`.
They are the wire contract between *any* promoter and the registry, and slice Q
needs the same type from `agent-runner`. Move them into a new
`crates/promotion/src/report.rs` (no new deps — `BacktestSummary` is plain
`Decimal`/`u32`; `PromotionReport` `#[serde(flatten)]`s the existing `GateReport`),
re-export from `promotion`'s lib, and update `tools/promote` to import from
`promotion`. Additive/refactor: identical JSON shape, so the registry contract and
`tools/promote`'s output are byte-unchanged (a golden asserts it).

```rust
// crates/promotion/src/report.rs
pub struct BacktestSummary { pub sharpe: Decimal, pub max_drawdown_pct: Decimal,
    pub total_return_pct: Decimal, pub num_trades: u32 }
pub struct PromotionReport { pub spec_id: String, pub version: Option<i32>,
    pub backtest: BacktestSummary, #[serde(flatten)] pub gate: GateReport }
```

## Component 2 — `agent-runner/src/promote/` (the integration)

New module, three files. `agent-runner`'s `Cargo.toml` gains `reqwest`
(rustls, mirroring bot-runtime) and `backtester = { path = "../../tools/backtester" }`.

- **`backtest.rs`** — `fn run_and_fold(spec: &AnySpec, claims: &StatedMetrics,
  bars: &[spec_engine::Bar], bt_cfg: &BacktestConfig, gate_cfg: &GateConfig)
  -> Result<(PromotionReport, Verdict), PromoteError>`: `run_backtest(spec, bars,
  bt_cfg)` → map `Report.metrics` → `BacktestThresholds` → recompute geometry +
  `check::check` + `check::fold_backtest_gates` → assemble `PromotionReport`
  (spec_id from the spec, backtest summary from `Report.metrics`). This is the
  same composition `tools/promote::run` does, but from in-memory inputs. (The
  `Candidate.gate` from slice P is recomputed here with the *same* geometry so the
  folded report is self-consistent — or, equivalently, `fold_backtest_gates` is
  applied to `candidate.gate` directly; the plan picks one and tests it.)
- **`client.rs`** — `RegistryClient` trait + `HttpRegistryClient` (mirrors
  bot-runtime's `HttpCoreApiClient`: `reqwest::Client`, `base_url` from
  `CORE_API_URL`, `.bearer_auth(BOT_SERVICE_TOKEN)`):
  ```rust
  #[allow(async_fn_in_trait)]
  pub trait RegistryClient {
      async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError>; // POST /strategies -> {id,version}
      async fn submit_promotion(&self, id: &str, version: i32, report: &PromotionReport)
          -> Result<StrategyStatus, RegistryError>; // POST /strategies/{id}/versions/{version}/promotion
  }
  pub struct Registered { pub id: String, pub version: i32 }
  ```
  Enum-dispatch or generic over the trait; a `FakeRegistryClient`
  (`Arc<Mutex<Vec<Call>>>`, the slice-P capturing pattern) backs the wiring tests.
- **`run.rs`** — `async fn promote(candidate: Candidate, bars: &[Bar], cfg: &PromoteConfig,
  client: &impl RegistryClient, submit_enabled: bool) -> Result<PromotionOutcome, PromoteError>`:
  run_and_fold → if `submit_enabled`: `client.register(&spec)` → set
  `report.version` → `client.submit_promotion(id, version, &report)` → return
  `PromotionOutcome { report, verdict, submitted: Some((id, version, status)) }`;
  else log the report + verdict and return `submitted: None`. A `Fail` verdict is
  a **valid, expected** outcome — still registered+recorded when armed (the
  registry stores it as `rejected` for audit), never an error.

## Component 3 — the one-shot binary `factory-run`

`services/agent-runner/src/bin/factory_run.rs` (a second `[[bin]]` in the
agent-runner package, so `llm` stays inside agent-runner). A small `clap` CLI
(mirroring `tools/promote`): `--instrument`, `--objective`, `--bars <ndjson path>`,
`--capital`, `--fee-bps`, `--slippage-bps`, and `--submit` (overrides/ANDs with
`AGENT_SUBMIT_ENABLED`). It: builds the router from env (mock default via
`router_boot::build_from_env`), loads prompts (`PromptStore::from_env`), builds a
`StrategyBrief` from the args, `run_pipeline(...)` → `Candidate`, reads bars via
`backtester::NdjsonBarSource`, `promote(...)`, logs the outcome (verdict, whether
submitted, the registry status), exits non-zero only on a real error (a `Fail`
verdict exits 0 — it's a valid result). No secrets logged (token/verdict-only).

## Config

`PromoteConfig` from env (mirrors `RouterConfig::from_env` self-contained style):
`AGENT_SUBMIT_ENABLED` (default false), `CORE_API_URL` (default
`http://core-api:8080`), `BOT_SERVICE_TOKEN` (required only when submit armed —
fail-fast `Misconfig` if armed without it), backtest knobs (`FACTORY_CAPITAL`,
`FACTORY_FEE_BPS`, `FACTORY_SLIPPAGE_BPS`) and `GateConfig` (its existing
`#[serde(default)]` env/JSON overrides). CLI args override env where both apply.

## Error model

`PromoteError` (`thiserror`): `Backtest(anyhow::Error)` (multi-symbol/screen
universe, bad bars), `Registry(RegistryError)` (HTTP/status), `Misconfig(String)`
(armed without token), `Pipeline(PipelineError)`. A gate `Fail` is **not** an error.

## Testing

- **`run_and_fold`:** a spec that passes geometry but the backtest fails a
  threshold (e.g. Sharpe below `min_sharpe`) → `Verdict::Fail` with a
  `SharpeBelowMin`/`MaxDrawdownAboveCeiling`/`TooFewTrades` violation; and a full
  Pass where geometry + backtest both clear → `Verdict::Pass`, correct
  `BacktestSummary` numbers (assert against a known fixture-bars backtest —
  arithmetic in the plan). Deterministic (no clock/RNG).
- **`PromotionReport` golden:** the lifted type serializes byte-identically to the
  old `tools/promote` output (a recorded golden JSON), proving the move is
  contract-preserving; `tools/promote`'s own goldens stay unchanged.
- **`promote` orchestration (mock LLM + FakeRegistryClient):** armed → both
  `register` and `submit_promotion` called with the spec + report + right
  id/version (assert via the capturing fake); disarmed → **no** client call, a
  dry-run outcome. A `Fail` candidate armed → still registered+submitted (recorded
  rejected), returns Ok.
- **`HttpRegistryClient`:** request construction — correct method/path/bearer/body
  — against an ephemeral local `axum` test server (or the bot-runtime client-test
  pattern), no real network.
- **End-to-end pipeline → report (mock LLM + fixture NDJSON bars):**
  `run_pipeline` → `Candidate` → `promote` (disarmed) yields a `PromotionReport`
  whose verdict matches the composed geometry+backtest gate. NO real LLM/API.
- **Postgres-gated integration (`#[ignore]`, `SUBMIT_TEST_URL` pattern like slice
  M):** drive `register` → `submit_promotion` against real core-api registry db
  functions (or a spawned core-api) → assert a `strategies` row transitions to
  approved/rejected and a `strategy_promotions` row is recorded. Proves the whole
  chain writes correctly.
- **`llm` boundary test still green** (agent-runner adds `reqwest`/`backtester`,
  neither touches `llm`); full offline gate (fmt + clippy `-D warnings` +
  `cargo test --workspace`) + contracts validator.

## File structure

```
crates/promotion/
  src/report.rs                 # NEW — PromotionReport + BacktestSummary (lifted here)
  src/lib.rs                    # re-export report
tools/promote/
  src/report.rs                 # DELETE (or re-export from promotion); main.rs imports promotion::report
services/agent-runner/
  Cargo.toml                    # + reqwest, + backtester, + clap
  src/lib.rs                    # + pub mod promote
  src/promote/
    mod.rs                      # PromoteConfig, PromoteError, re-exports
    backtest.rs                 # run_and_fold
    client.rs                   # RegistryClient + HttpRegistryClient + FakeRegistryClient(test)
    run.rs                      # promote() orchestrator + PromotionOutcome
  src/bin/factory_run.rs        # NEW — the one-shot CLI
  tests/promote_registry_it.rs  # NEW — Postgres-gated end-to-end (#[ignore])
```

## Out of scope (YAGNI / later slices)

- **Timescale-backed `BarSource`** — slice Q uses NDJSON files; DB-backed bars is a
  documented fast-follow → slice R.
- **Scheduling / batch orchestration** (periodic factory runs) → slice R.
- **Multi-symbol / screen-universe backtests** — `backtester` is v1 single-symbol;
  a candidate with such a universe errors cleanly (`PromoteError::Backtest`).
- **Any real LLM provider / real spend** — gated OFF; confirm-before-spend stands.
- **UI surfacing** of candidates/promotions — separate, out of the backend plan.
