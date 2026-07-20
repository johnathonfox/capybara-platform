//! CLI over spec-engine, driven over historical bars. Same interpreter as
//! live — that is the point. Phase 3, Slice J; Slice M lifted the pipeline
//! into `lib.rs`'s `run_backtest` so `tools/promote` can call it directly,
//! deterministically, with no subprocess — this file is now only argument
//! parsing + file IO.

use std::path::PathBuf;

use backtester::bars::{BarSource, NdjsonBarSource};
use backtester::{run_backtest, BacktestConfig};
use clap::Parser;
use rust_decimal::Decimal;

/// Drives `spec_engine::StrategyEngine` over historical bars, offline —
/// simulates fills/portfolio/equity for a strategy spec (either kind) and
/// writes a JSON report. Never touches the broker order path.
#[derive(Parser, Debug)]
#[command(name = "backtester")]
struct Cli {
    /// Path to a validated strategy spec JSON file.
    #[arg(long)]
    spec: PathBuf,
    /// Path to an NDJSON file of 1m bars (one JSON object per line).
    #[arg(long)]
    bars: PathBuf,
    /// Starting capital, e.g. `100000`.
    #[arg(long)]
    capital: Decimal,
    /// Fee, in basis points of fill notional, charged on every fill.
    #[arg(long, default_value = "0")]
    fee_bps: Decimal,
    /// Slippage, in basis points, applied adversely to every fill.
    #[arg(long, default_value = "0")]
    slippage_bps: Decimal,
    /// Where to write the JSON report; stdout if omitted.
    #[arg(long)]
    out: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let spec_json = std::fs::read_to_string(&cli.spec)
        .map_err(|e| anyhow::anyhow!("reading spec {}: {e}", cli.spec.display()))?;
    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;

    let source = NdjsonBarSource::new(&cli.bars);
    let raw_bars = source
        .bars()
        .map_err(|e| anyhow::anyhow!("reading bars {}: {e}", cli.bars.display()))?;

    let report = run_backtest(
        &any_spec,
        &raw_bars,
        &BacktestConfig {
            capital: cli.capital,
            fee_bps: cli.fee_bps,
            slippage_bps: cli.slippage_bps,
        },
    )?;
    let json = report
        .to_json()
        .map_err(|e| anyhow::anyhow!("serializing report: {e}"))?;

    match cli.out {
        Some(path) => std::fs::write(&path, json)
            .map_err(|e| anyhow::anyhow!("writing report {}: {e}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}
