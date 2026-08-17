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
        strategy_id: None,
        context: vec![],
        // This CLI runs one ad-hoc brief; the long-only constraint belongs to a
        // scheduled brief in factory_schedule.yaml, which is where the operator
        // states it. Add a `--long-only` flag here if a manual run needs one.
        long_only: false,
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
