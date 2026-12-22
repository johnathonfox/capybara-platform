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

use contracts::factory_run::{FactoryOutcome, FactoryRun, MAX_ERROR_CHARS};
use llm::{BudgetedProvider, Provider, Router, Sleeper};

use crate::factory::bars::fetch_gate_window;
use crate::factory::brief_schedule::ScheduledBrief;
use crate::factory::due::LastRuns;
use crate::factory::metrics;
use crate::factory::run_once::run_one_brief;
use crate::pipeline::lineage::lineage_id;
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
            // Defaults to the window core-api judges on, NOT a number of its
            // own. `PromoteConfig::resolve` already borrows core-api's fee and
            // slippage keys for the reason it states — "an advisory gate on
            // different terms is worse than none" — and the window was the one
            // term still set independently, at 30 days against the registry's
            // 1095.
            //
            // The gap is not theoretical. `soxl-long-only` v7 was recorded at 4
            // trades and Sharpe +3.53; the gate's own recompute on that same
            // spec gives 151 trades and Sharpe -0.63. Thirty days of hourly
            // bars is ~130 buckets, so a 5/20 cross barely fires — every hourly
            // spec's `TooFewTrades` was measured over a month while the stored
            // report read as three years.
            lookback: Duration::from_secs(lookback_secs.unwrap_or(Self::default_lookback_secs())),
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

    /// The bar window to fall back on: core-api's own
    /// `PROMOTION_BACKTEST_LOOKBACK_NS`, so one setting moves both gates.
    ///
    /// The last-resort 30 days matches `VerifyConfig::default().lookback_ns`,
    /// which is what core-api falls back to under the same absence — the two
    /// agree even when neither is configured.
    pub fn default_lookback_secs() -> u64 {
        Self::gate_lookback_secs(
            std::env::var("PROMOTION_BACKTEST_LOOKBACK_NS")
                .ok()
                .as_deref(),
        )
    }

    /// The pure half, so the rule is testable without mutating real `std::env`
    /// — this module's whole seam exists to keep tests off the process
    /// environment, and a test that sets a var races every other test in the
    /// binary.
    ///
    /// A missing, unparseable or non-positive value falls back to 30 days,
    /// matching `VerifyConfig::default().lookback_ns`. Zero would otherwise
    /// mean a zero-length window: no bars, every brief skipped, silently.
    fn gate_lookback_secs(raw: Option<&str>) -> u64 {
        const THIRTY_DAYS: u64 = 30 * 86_400;
        raw.and_then(|v| v.parse::<i64>().ok())
            .filter(|ns| *ns > 0)
            .map(|ns| (ns / 1_000_000_000) as u64)
            .unwrap_or(THIRTY_DAYS)
    }
}

pub struct FactoryDeps<P: Provider, S: Sleeper, C: RegistryClient> {
    /// Capped per brief (`FACTORY_RUN_CAP_USD`).
    pub router: Router<BudgetedProvider<P>, S>,
    pub prompts: PromptStore,
    pub pool: sqlx::PgPool,
    pub client: C,
    pub promote_cfg: PromoteConfig,
    pub schedule: Vec<ScheduledBrief>,
    pub cfg: FactoryScheduleConfig,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CycleStats {
    /// The registry recorded `approved`. The only field that means a strategy
    /// actually passed.
    pub approved: u32,
    /// The registry recorded anything else (`rejected`, `candidate`,
    /// `retired`) — it was submitted and not approved.
    pub rejected: u32,
    /// Submission is disarmed, so no registry answer exists. Never folded into
    /// `approved`: a dry run has not passed anything.
    pub dry_run: u32,
    pub error: u32,
    pub skipped: u32,
}

/// The per-instrument outcome of resolving bars for a scheduled brief —
/// the SINGLE source of truth `run_cycle_with_bars` counts from, so a
/// `fetch_bars` failure (`Failed`) and "fetched fine, nothing came back"
/// (`Empty`) are distinguishable and each scheduled brief lands in exactly
/// one of pass/fail/error/skipped.
#[derive(Debug, Clone)]
pub enum BarsFetch {
    /// Bars were fetched successfully and are non-empty; run the brief.
    Bars(Vec<spec_engine::Bar>),
    /// Fetched successfully but no bars came back; counts as `skipped`.
    Empty,
    /// The fetch itself failed; counts as `error`, distinct from `skipped`.
    Failed,
}

/// The deterministic core: runs every scheduled brief against bars ALREADY
/// resolved in `bars_by_instrument` — never touches the database, so
/// pass/fail/error/skipped counting and one-bad-brief resilience are
/// unit-testable with no live Postgres. This is the ONLY place cycle stats
/// are counted: each scheduled brief contributes to exactly one of
/// pass/fail/error/skipped, never two.
pub async fn run_cycle_with_bars<P, S, C>(
    deps: &FactoryDeps<P, S, C>,
    bars_by_instrument: &HashMap<String, BarsFetch>,
) -> CycleStats
where
    P: Provider,
    S: Sleeper,
    C: RegistryClient,
{
    let mut stats = CycleStats::default();

    for scheduled in &deps.schedule {
        let started_at_ns = common::time::now_unix_ns();
        // Before the bars are looked at: a brief that never reaches a model
        // records no cost and no agents.
        deps.router.provider().reset();
        let bars = match bars_by_instrument.get(&scheduled.instrument_id) {
            Some(BarsFetch::Bars(bars)) if !bars.is_empty() => bars,
            Some(BarsFetch::Bars(_)) | Some(BarsFetch::Empty) => {
                tracing::info!(
                    instrument_id = %scheduled.instrument_id,
                    "factory: no bars available this cycle; skipping"
                );
                stats.skipped += 1;
                record(
                    deps,
                    scheduled,
                    started_at_ns,
                    FactoryOutcome::NoBars,
                    None,
                    None,
                )
                .await;
                continue;
            }
            Some(BarsFetch::Failed) | None => {
                tracing::error!(
                    instrument_id = %scheduled.instrument_id,
                    "factory: bars fetch failed this cycle; counting as error"
                );
                stats.error += 1;
                let error = Some("the bars could not be fetched".to_string());
                record(
                    deps,
                    scheduled,
                    started_at_ns,
                    FactoryOutcome::Error,
                    None,
                    error,
                )
                .await;
                continue;
            }
        };

        let brief = StrategyBrief {
            instrument_id: scheduled.instrument_id.clone(),
            objective: scheduled.objective.clone(),
            strategy_id: scheduled.strategy_id.clone(),
            long_only: scheduled.long_only,
            context: vec![],
        };

        let run = run_one_brief(
            &deps.router,
            &deps.prompts,
            &brief,
            bars,
            &deps.promote_cfg,
            &deps.client,
        )
        .await;
        let spent = deps.router.provider().snapshot();
        tracing::info!(
            instrument_id = %scheduled.instrument_id,
            cost_usd = %spent.spent,
            calls = spent.calls,
            "factory: brief run finished"
        );
        match run {
            // Count what the REGISTRY decided, not what our advisory pre-gate
            // thought. core-api re-runs everything and its answer is the only
            // authoritative one; counting `outcome.verdict` reported
            // `pass: 2` on a cycle that approved nothing (2026-08-14), because
            // the local gate ran on different terms. When submission is
            // disarmed there is no registry answer, so the local verdict is
            // all there is — counted separately rather than folded in, so a
            // dry-run cycle can never look like approvals.
            Ok(outcome) => {
                let (what, version) = match outcome.submitted {
                    Some((_, v, crate::promote::client::RemoteStatus::Approved)) => {
                        stats.approved += 1;
                        (FactoryOutcome::Approved, Some(v))
                    }
                    Some((_, v, _)) => {
                        stats.rejected += 1;
                        (FactoryOutcome::Rejected, Some(v))
                    }
                    None => {
                        stats.dry_run += 1;
                        (FactoryOutcome::DryRun, None)
                    }
                };
                record(deps, scheduled, started_at_ns, what, version, None).await;
            }
            Err(error) => {
                tracing::error!(
                    instrument_id = %scheduled.instrument_id,
                    %error,
                    "factory: run_one_brief failed; continuing with the rest of the cycle"
                );
                stats.error += 1;
                let error = Some(error.to_string());
                record(
                    deps,
                    scheduled,
                    started_at_ns,
                    FactoryOutcome::Error,
                    None,
                    error,
                )
                .await;
            }
        }
    }

    stats
}

/// Tell core-api what one brief's run did, with the provider's ledger and
/// fingerprint as they stand. Best effort: the run is over and its version
/// registered, so a record that cannot be stored is logged in full instead.
async fn record<P, S, C>(
    deps: &FactoryDeps<P, S, C>,
    brief: &ScheduledBrief,
    started_at_ns: i64,
    outcome: FactoryOutcome,
    version: Option<i32>,
    error: Option<String>,
) where
    P: Provider,
    S: Sleeper,
    C: RegistryClient,
{
    let provider = deps.router.provider();
    let spent = provider.snapshot();
    let run = FactoryRun {
        strategy_id: lineage_id(
            &brief.instrument_id,
            &brief.objective,
            brief.strategy_id.as_deref(),
        ),
        instrument_id: brief.instrument_id.clone(),
        objective: brief.objective.clone(),
        started_at_ns,
        finished_at_ns: common::time::now_unix_ns().max(started_at_ns),
        outcome,
        version,
        error: error.map(|e| e.chars().take(MAX_ERROR_CHARS).collect()),
        cost_usd: spent.spent,
        calls: spent.calls,
        fingerprint: provider.fingerprint(),
    };
    if let Err(e) = deps.client.record_run(&run).await {
        tracing::warn!(error = %e, ?run, "factory: the run's record was not stored");
    }
}

/// The IO wrapper: fetches each scheduled brief's bars from Timescale over
/// `[now_ns - lookback, now_ns)`, classifies each fetch outcome into a
/// `BarsFetch` (`Bars`/`Empty` on success, `Failed` on error), and delegates
/// ALL counting to `run_cycle_with_bars` — this function does no counting
/// of its own, so a `fetch_bars` failure lands in `error` exactly once,
/// never also in `skipped`. A failure for one instrument does not stop the
/// rest of the schedule from fetching/running. Emits telemetry once per
/// cycle — the single call site for `metrics::record_cycle`.
pub async fn run_cycle<P, S, C>(deps: &FactoryDeps<P, S, C>, now_ns: i64) -> CycleStats
where
    P: Provider,
    S: Sleeper,
    C: RegistryClient,
{
    let mut bars_by_instrument = HashMap::new();
    for scheduled in &deps.schedule {
        let outcome = match fetch_gate_window(
            &deps.pool,
            &scheduled.instrument_id,
            &deps.cfg.span,
            None,
            deps.cfg.lookback,
            now_ns,
        )
        .await
        {
            Ok(bars) if bars.is_empty() => BarsFetch::Empty,
            Ok(bars) => BarsFetch::Bars(bars),
            Err(error) => {
                tracing::error!(
                    instrument_id = %scheduled.instrument_id,
                    %error,
                    "factory: fetch_bars failed; will be counted as error"
                );
                BarsFetch::Failed
            }
        };
        bars_by_instrument.insert(scheduled.instrument_id.clone(), outcome);
    }

    let stats = run_cycle_with_bars(deps, &bars_by_instrument).await;
    metrics::record_cycle(&stats);
    stats
}

/// The production loop: run the briefs that are due, then sleep until the
/// next one is — never dies on a failed cycle (there is no `Result` to fail on here; `run_cycle` already
/// swallows every per-brief and per-fetch error internally). Mirrors
/// `reconcile::sweep::run`'s exact shape. `now_ns` (wall clock) is read
/// only at this edge so `run_cycle`/`run_cycle_with_bars` stay
/// deterministic and directly testable.
pub async fn run<P, S, C>(
    mut deps: FactoryDeps<P, S, C>,
    health: std::sync::Arc<crate::factory::FactoryHealth>,
) where
    P: Provider,
    S: Sleeper,
    C: RegistryClient,
{
    metrics::describe();
    let schedule = std::mem::take(&mut deps.schedule);
    let interval = deps.cfg.interval;
    // Disarmed, a run registers nothing, so there is nothing to read back.
    let mut last = if deps.promote_cfg.submit_enabled {
        LastRuns::read(&deps.client, &schedule, common::time::now_unix_ns()).await
    } else {
        LastRuns::default()
    };
    loop {
        let now_ns = common::time::now_unix_ns();
        deps.schedule = last.due(&schedule, interval, now_ns);
        if deps.schedule.is_empty() && !schedule.is_empty() {
            let wait = last.next_wait(&schedule, interval, now_ns);
            tracing::info!(
                wait_secs = wait.as_secs(),
                "factory: every brief ran within the interval; waiting for the next one due"
            );
            tokio::time::sleep(wait).await;
            continue;
        }
        let stats = run_cycle(&deps, now_ns).await;
        tracing::info!(?stats, "factory: scheduler cycle complete");
        // Fold the outcome into the staleness signal BEFORE sleeping, so a
        // cycle that produced nothing is visible for the whole gap rather than
        // only after the next one.
        health.record_cycle(&stats, now_ns / 1_000_000_000);
        let done_ns = common::time::now_unix_ns();
        for b in &deps.schedule {
            last.ran(b, done_ns);
        }
        tokio::time::sleep(last.next_wait(&schedule, interval, done_ns)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{
        CompletionRequest, CompletionResponse, LlmError, MockProvider, NoopSleeper, RouterConfig,
        Tier, TierPrice,
    };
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
            price_frontier: TierPrice::new(Decimal::ZERO, Decimal::ZERO),
            price_cheap: TierPrice::new(Decimal::ZERO, Decimal::ZERO),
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
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            let hits_marker = req
                .messages
                .iter()
                .any(|m| m.content.contains(self.fail_marker));
            if hits_marker {
                return Err(LlmError::Status(
                    500,
                    "synthetic failure for test".to_string(),
                ));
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
                    // Non-zero: a zero-volume bar is now "nothing traded" and
                    // fills nothing (backtester's volume gate).
                    volume: Decimal::ONE,
                }
            })
            .collect()
    }

    /// The factory must judge on the window core-api judges on. When these
    /// disagreed — 30 days here against 1095 in the registry — the factory's
    /// numbers were the ones that got STORED (core-api only overwrites
    /// `backtest` when it runs its own), so a report read as three years while
    /// having been measured over a month.
    #[test]
    fn the_bar_window_follows_the_gates_lookback() {
        assert_eq!(
            FactoryScheduleConfig::gate_lookback_secs(Some("94608000000000000")),
            1095 * 86_400
        );
        assert_eq!(
            FactoryScheduleConfig::gate_lookback_secs(Some("31536000000000000")),
            365 * 86_400
        );
    }

    /// With nothing configured, both sides fall back to the SAME 30 days
    /// (`VerifyConfig::default().lookback_ns`) — agreeing by default, not only
    /// when someone remembers to set two variables.
    #[test]
    fn with_no_gate_lookback_both_sides_fall_back_to_thirty_days() {
        assert_eq!(FactoryScheduleConfig::gate_lookback_secs(None), 30 * 86_400);
    }

    /// A garbage or non-positive value must not become a zero-length window,
    /// which would fetch no bars and skip every brief — an outage that looks
    /// exactly like a quiet day.
    #[test]
    fn a_bad_gate_lookback_falls_back_rather_than_yielding_nothing() {
        for bad in ["not-a-number", "0", "-5", ""] {
            assert_eq!(
                FactoryScheduleConfig::gate_lookback_secs(Some(bad)),
                30 * 86_400,
                "{bad:?}"
            );
        }
    }

    /// An explicit `FACTORY_BARS_LOOKBACK_SECS` still wins — the gate value is
    /// a default, not an override.
    #[test]
    fn an_explicit_factory_lookback_still_wins() {
        let cfg = FactoryScheduleConfig::resolve(true, None, Some(600), None, None).unwrap();
        assert_eq!(cfg.lookback, Duration::from_secs(600));
    }

    fn scheduled(instrument_id: &str, objective: &str) -> ScheduledBrief {
        ScheduledBrief {
            instrument_id: instrument_id.to_string(),
            objective: objective.to_string(),
            strategy_id: None,
            long_only: false,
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
        test_deps_with(schedule, provider, false, RemoteStatus::Approved)
    }

    /// `armed` and the registry's answer are parameters because the whole
    /// point of the counting change is that those two, not the local verdict,
    /// decide what a cycle reports.
    fn test_deps_with<P: Provider>(
        schedule: Vec<ScheduledBrief>,
        provider: P,
        armed: bool,
        status: RemoteStatus,
    ) -> FactoryDeps<P, NoopSleeper, FakeRegistryClient> {
        let token = armed.then(|| "test-token".to_string());
        FactoryDeps {
            router: Router::new(
                crate::router_boot::uncapped(provider),
                test_router_config(),
                NoopSleeper,
            ),
            prompts: real_prompts(),
            pool: unreachable_pool(),
            client: FakeRegistryClient::new(
                Registered {
                    id: "unused".to_string(),
                    version: 1,
                },
                status,
            ),
            promote_cfg: PromoteConfig::resolve(armed, token, None, None, None, None, None)
                .unwrap(),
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
        assert_eq!(
            cfg.schedule_path,
            "services/agent-runner/factory_schedule.yaml"
        );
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
        bars_by_instrument.insert("AAPL.US".to_string(), BarsFetch::Bars(one_trade_bars()));
        bars_by_instrument.insert("MSFT.US".to_string(), BarsFetch::Empty);

        let stats = run_cycle_with_bars(&deps, &bars_by_instrument).await;

        assert_eq!(
            stats,
            CycleStats {
                approved: 0,
                rejected: 0,
                dry_run: 1,
                error: 0,
                skipped: 1
            }
        );
    }

    /// The defect this counting change exists to fix. The pipeline's happy
    /// path makes the factory's ADVISORY pre-gate pass, while the registry
    /// answers `Rejected` — which is exactly what happened live on 2026-08-14,
    /// when the factory ran a frictionless gate and core-api charged 25bps.
    /// The cycle must report the registry's answer; reporting `pass` there
    /// told an operator a strategy had been approved when none had.
    #[tokio::test]
    async fn a_registry_rejection_is_counted_even_when_our_own_gate_passed() {
        let schedule = vec![scheduled("AAPL.US", "trend continuation on daily bars")];
        let deps = test_deps_with(
            schedule,
            happy_path_provider(),
            true,
            RemoteStatus::Rejected,
        );
        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), BarsFetch::Bars(one_trade_bars()));

        let stats = run_cycle_with_bars(&deps, &bars_by_instrument).await;

        assert_eq!(
            stats,
            CycleStats {
                approved: 0,
                rejected: 1,
                dry_run: 0,
                error: 0,
                skipped: 0
            },
            "a rejection by the registry must not be reported as a pass"
        );
    }

    #[tokio::test]
    async fn run_cycle_with_bars_skips_a_brief_whose_bars_are_present_but_empty() {
        let schedule = vec![scheduled("AAPL.US", "trend continuation on daily bars")];
        let deps = test_deps(schedule, happy_path_provider());
        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), BarsFetch::Empty);

        let stats = run_cycle_with_bars(&deps, &bars_by_instrument).await;

        assert_eq!(
            stats,
            CycleStats {
                approved: 0,
                rejected: 0,
                dry_run: 0,
                error: 0,
                skipped: 1
            }
        );
    }

    /// The regression guard for the double-count bug: a `fetch_bars`
    /// failure (`BarsFetch::Failed`) must land in `error` ONLY — never
    /// also in `skipped` — and every scheduled brief must contribute to
    /// exactly one of pass/fail/error/skipped, whatever its outcome.
    #[tokio::test]
    async fn a_failed_fetch_counts_as_error_only_and_every_brief_is_counted_exactly_once() {
        let schedule = vec![
            scheduled("AAPL.US", "trend continuation on daily bars"),
            scheduled("MSFT.US", "fetch failed for this one"),
            scheduled("GOOG.US", "fetched fine but nothing came back"),
        ];
        let deps = test_deps(schedule.clone(), happy_path_provider());

        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), BarsFetch::Bars(one_trade_bars()));
        bars_by_instrument.insert("MSFT.US".to_string(), BarsFetch::Failed);
        bars_by_instrument.insert("GOOG.US".to_string(), BarsFetch::Empty);

        let stats = run_cycle_with_bars(&deps, &bars_by_instrument).await;

        assert_eq!(
            stats,
            CycleStats {
                approved: 0,
                rejected: 0,
                dry_run: 1,
                error: 1,
                skipped: 1
            }
        );
        assert_eq!(
            (stats.approved + stats.rejected + stats.dry_run + stats.error + stats.skipped)
                as usize,
            schedule.len()
        );
    }

    #[tokio::test]
    async fn one_bad_brief_errors_but_the_rest_of_the_cycle_still_runs() {
        const FAIL_MARKER: &str = "TRIGGER_SYNTHETIC_PIPELINE_FAILURE";
        let schedule = vec![
            scheduled("AAPL.US", "trend continuation on daily bars"),
            scheduled("AAPL.US", &format!("objective containing {FAIL_MARKER}")),
            scheduled("AAPL.US", "mean reversion on daily bars"),
        ];
        let provider = FlakyProvider {
            inner: happy_path_provider(),
            fail_marker: FAIL_MARKER,
        };
        let deps = test_deps(schedule, provider);

        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), BarsFetch::Bars(one_trade_bars()));

        let stats = run_cycle_with_bars(&deps, &bars_by_instrument).await;

        assert_eq!(
            stats,
            CycleStats {
                approved: 0,
                rejected: 0,
                dry_run: 2,
                error: 1,
                skipped: 0
            }
        );
    }

    #[tokio::test]
    async fn run_cycle_with_bars_is_deterministic_given_identical_inputs() {
        let schedule = vec![scheduled("AAPL.US", "trend continuation on daily bars")];
        let mut bars_by_instrument = HashMap::new();
        bars_by_instrument.insert("AAPL.US".to_string(), BarsFetch::Bars(one_trade_bars()));

        let deps_a = test_deps(schedule.clone(), happy_path_provider());
        let deps_b = test_deps(schedule, happy_path_provider());

        let stats_a = run_cycle_with_bars(&deps_a, &bars_by_instrument).await;
        let stats_b = run_cycle_with_bars(&deps_b, &bars_by_instrument).await;

        assert_eq!(stats_a, stats_b);
    }

    /// The cap is per brief: one that runs away is stopped and counted as an
    /// error, and the next starts with the whole cap again.
    #[tokio::test]
    async fn a_brief_over_its_cap_is_stopped_and_the_next_starts_fresh() {
        let price = TierPrice::new(Decimal::ONE, Decimal::ONE);
        let capped = |run_cap| {
            BudgetedProvider::new(
                happy_path_provider(),
                llm::BudgetConfig {
                    run_cap,
                    price_frontier: price,
                    price_cheap: price,
                    allow_zero_prices: false,
                },
            )
            .unwrap()
        };
        let mut bars = HashMap::new();
        bars.insert("AAPL.US".to_string(), BarsFetch::Bars(one_trade_bars()));
        let two = || vec![scheduled("AAPL.US", "one"), scheduled("AAPL.US", "two")];

        let mut deps = test_deps(two(), happy_path_provider());
        deps.router = Router::new(
            capped(Decimal::new(1, 3)),
            test_router_config(),
            NoopSleeper,
        );
        let stats = run_cycle_with_bars(&deps, &bars).await;
        assert_eq!((stats.error, stats.dry_run), (2, 0));

        let mut deps = test_deps(two(), happy_path_provider());
        deps.router = Router::new(
            capped(Decimal::from(1000)),
            test_router_config(),
            NoopSleeper,
        );
        let stats = run_cycle_with_bars(&deps, &bars).await;
        assert_eq!((stats.error, stats.dry_run), (0, 2));
        let last = deps.router.provider().snapshot();
        assert!(last.spent > Decimal::ZERO);
        assert_eq!(last.calls, 6, "the second brief's calls alone");
    }

    /// Every run leaves a record: the version and agents of one that
    /// registered, why one failed, and one that never reached a model.
    #[tokio::test]
    async fn each_run_is_recorded_with_what_wrote_it() {
        const FAIL_MARKER: &str = "TRIGGER_SYNTHETIC_PIPELINE_FAILURE";
        let schedule = vec![
            scheduled("AAPL.US", "trend continuation on daily bars"),
            scheduled("AAPL.US", &format!("objective containing {FAIL_MARKER}")),
            scheduled("MSFT.US", "no bars for this one"),
            scheduled("NVDA.US", "its bars fail to fetch"),
        ];
        let provider = FlakyProvider {
            inner: happy_path_provider(),
            fail_marker: FAIL_MARKER,
        };
        let deps = test_deps_with(schedule.clone(), provider, true, RemoteStatus::Rejected);
        let bars = HashMap::from([
            ("AAPL.US".to_string(), BarsFetch::Bars(one_trade_bars())),
            ("MSFT.US".to_string(), BarsFetch::Empty),
            ("NVDA.US".to_string(), BarsFetch::Failed),
        ]);
        run_cycle_with_bars(&deps, &bars).await;

        let runs = deps.client.runs.lock().unwrap().clone();
        let outcomes: Vec<_> = runs.iter().map(|r| r.outcome).collect();
        use FactoryOutcome as O;
        assert_eq!(outcomes, [O::Rejected, O::Error, O::NoBars, O::Error]);
        assert_eq!((runs[0].version, &runs[0].error), (Some(1), &None));
        assert_eq!(runs[0].calls, 6);
        let roles = &runs[0].fingerprint.as_ref().unwrap().roles;
        assert!(roles.iter().any(|r| r.role == "architect"), "{roles:?}");
        assert!(runs[1].error.as_ref().unwrap().contains("pipeline"));
        for idle in &runs[2..] {
            assert_eq!((idle.calls, &idle.fingerprint), (0, &None), "{idle:?}");
        }
        for (run, brief) in runs.iter().zip(&schedule) {
            let id = lineage_id(&brief.instrument_id, &brief.objective, None);
            assert_eq!(run.strategy_id, id);
        }
    }
}
