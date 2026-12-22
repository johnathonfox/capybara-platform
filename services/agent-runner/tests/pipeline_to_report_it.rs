//! End-to-end: `run_pipeline` (mock LLM, real prompt files) -> `Candidate`
//! -> `promote` (disarmed) -> `PromotionReport`. No real LLM/API, no
//! network, no Postgres — proves the whole slice-Q wire-up composes: the
//! report's verdict reflects the COMPOSED geometry+backtest gate, not just
//! slice P's inline geometry-only gate.

use agent_runner::pipeline::{run_pipeline, PipelineConfig, StrategyBrief};
use agent_runner::promote::client::RegistryClient;
use agent_runner::promote::{promote, PromoteConfig, Registered, RegistryError, RemoteStatus};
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

    /// NOT a panic, unlike the two above: reading prior rejections is a READ,
    /// and a disarmed run is still allowed to learn from history. Empty
    /// because this client has none.
    async fn prior_rejection_reasons(&self, _id: &str) -> Vec<String> {
        Vec::new()
    }

    async fn last_version_at_ns(&self, _id: &str) -> Result<Option<i64>, RegistryError> {
        Ok(None)
    }

    async fn record_run(
        &self,
        _run: &contracts::factory_run::FactoryRun,
    ) -> Result<(), RegistryError> {
        panic!("only the scheduler records a run");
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
        price_frontier: TierPrice::new(Decimal::ZERO, Decimal::ZERO),
        price_cheap: TierPrice::new(Decimal::ZERO, Decimal::ZERO),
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
        strategy_id: None,
        context: vec![],
        long_only: false,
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
                // Non-zero: a zero-volume bar is now "nothing traded" and
                // fills nothing (backtester's volume gate).
                volume: Decimal::ONE,
            }
        })
        .collect()
}

fn disarmed_cfg() -> PromoteConfig {
    PromoteConfig::resolve(false, None, None, None, None, None, None).unwrap()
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
    // Derived from the BRIEF, not from the fixture spec's own
    // `factory-pipeline-it` id — the registry key is ours now
    // (`pipeline::lineage`), and this assertion follows the id all the way
    // through `promote` into the report the registry would receive.
    assert_eq!(outcome.report.spec_id, "aapl-us-1da5");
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
                // Non-zero: a zero-volume bar is now "nothing traded" and
                // fills nothing (backtester's volume gate).
                volume: Decimal::ONE,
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
            // The extended figure defaults NON-zero on purpose: it is only
            // ever charged to a spec that asked for extended sessions, and a
            // zero default there would flatter exactly the strategies whose
            // fills are least defensible.
            extended_slippage_bps: Decimal::from(25),
            // Set, not None: US equities are commission-free at Alpaca, and
            // charging them the crypto rate halted a roughly break-even spec on
            // `max_drawdown_kill` seven months into a three-year window
            // (2026-08-18). The factory reads core-api's OWN keys for these, so
            // the two gates cannot judge on different friction.
            equity_fee_bps: Some(Decimal::ZERO),
            equity_slippage_bps: Some(Decimal::from(2)),
        }
    );
    assert_eq!(cfg.gate, GateConfig::default());
}
