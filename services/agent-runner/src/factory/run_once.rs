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
    // Read the lineage's own history before authoring against it. A failure
    // here yields an empty list rather than an error: a blind cycle is the
    // cycle this platform ran every hour until now, and it is a better outcome
    // than losing the brief.
    let lineage = crate::pipeline::lineage::lineage_id(
        &brief.instrument_id,
        &brief.objective,
        brief.strategy_id.as_deref(),
    );
    let prior_rejection_reasons = client.prior_rejection_reasons(&lineage).await;
    if !prior_rejection_reasons.is_empty() {
        tracing::info!(
            lineage,
            reasons = prior_rejection_reasons.len(),
            "factory: authoring against the previous version's rejection reasons"
        );
    }
    let config = PipelineConfig {
        prior_rejection_reasons,
        ..PipelineConfig::default()
    };
    let candidate = run_pipeline(router, prompts, brief, &config).await?;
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
            strategy_id: None,
            context: vec![],
            long_only: false,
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

    #[tokio::test]
    async fn run_one_brief_disarmed_returns_the_composed_pass_outcome_with_no_registry_call() {
        let prompts = real_prompts();
        let router = Router::new(happy_path_provider(), test_router_config(), NoopSleeper);
        let cfg = PromoteConfig::resolve(false, None, None, None, None, None, None).unwrap();
        let client = FakeRegistryClient::new(
            Registered {
                id: "should-not-be-used".to_string(),
                version: 1,
            },
            RemoteStatus::Approved,
        );

        let outcome = run_one_brief(
            &router,
            &prompts,
            &brief(),
            &one_trade_bars(),
            &cfg,
            &client,
        )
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
        let cfg = PromoteConfig::resolve(false, None, None, None, None, None, None).unwrap();
        let client = FakeRegistryClient::new(
            Registered {
                id: "unused".to_string(),
                version: 1,
            },
            RemoteStatus::Approved,
        );

        let err = run_one_brief(
            &router,
            &prompts,
            &brief(),
            &one_trade_bars(),
            &cfg,
            &client,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, FactoryError::Pipeline(_)));
    }
}
