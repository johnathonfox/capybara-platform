//! CLI over spec-engine, driven over historical bars. Same interpreter as
//! live — that is the point. Phase 3, Slice J; Slice M lifted the pipeline
//! into `lib.rs`'s `run_backtest` so `tools/promote` can call it directly,
//! deterministically, with no subprocess — this file is now only argument
//! parsing + bar sourcing (file IO or a Timescale fetch) + IO.
//!
//! Bar source is exactly one of:
//! - `--bars <path>`: an NDJSON file (`bars::NdjsonBarSource`, sync).
//! - `--instrument <id> --from <ns> --to <ns> [--span 1m]`: a live fetch
//!   from the `md_bars_1m` Timescale hypertable (`timescale_bars::fetch_bars`,
//!   async). `--from`/`--to` are `ts_open_ns` nanosecond timestamps — the
//!   same integer the `md_bars_1m` schema stores, so no unit conversion sits
//!   between the CLI and the query. Both paths converge on the same
//!   `Vec<spec_engine::Bar>` fed to `run_backtest`, unchanged either way.
//!
//! `main` is `#[tokio::main]` only because the Timescale path is async; the
//! NDJSON path does no `.await` at all. The sync `BarSource` trait
//! (`bars.rs`) is never `block_on`'d — see `timescale_bars.rs`'s header for
//! why that would be the wrong shape.

use std::path::PathBuf;

use backtester::bars::{BarSource, NdjsonBarSource};
use backtester::{run_backtest, timescale_bars, BacktestConfig};
use clap::{ArgGroup, Parser};
use rust_decimal::Decimal;

/// Drives `spec_engine::StrategyEngine` over historical bars, offline —
/// simulates fills/portfolio/equity for a strategy spec (either kind) and
/// writes a JSON report. Never touches the broker order path.
#[derive(Parser, Debug)]
#[command(name = "backtester")]
#[command(group(
    ArgGroup::new("bar_source")
        .args(["bars", "instrument"])
        .required(true)
))]
struct Cli {
    /// Path to a validated strategy spec JSON file.
    #[arg(long)]
    spec: PathBuf,
    /// Path to an NDJSON file of 1m bars (one JSON object per line).
    /// Mutually exclusive with `--instrument`.
    #[arg(long)]
    bars: Option<PathBuf>,
    /// Instrument id to fetch bars for from the `md_bars_1m` Timescale
    /// hypertable (e.g. `AAPL.US`). Requires `--from`/`--to`; mutually
    /// exclusive with `--bars`.
    #[arg(long, requires_all = ["from", "to"])]
    instrument: Option<String>,
    /// Range start, inclusive, as `ts_open_ns` nanoseconds since epoch.
    /// Required (and only meaningful) with `--instrument`.
    #[arg(long)]
    from: Option<i64>,
    /// Range end, exclusive, as `ts_open_ns` nanoseconds since epoch.
    /// Required (and only meaningful) with `--instrument`.
    #[arg(long)]
    to: Option<i64>,
    /// Restrict fetched bars to the US equity regular session (09:30-16:00
    /// ET, weekdays). Off by default so this operator tool keeps showing
    /// everything it is asked for; core-api's promotion gate applies the same
    /// restriction automatically for equity specs, so pass this when
    /// reproducing a gate verdict for an equity.
    #[arg(long, default_value_t = false)]
    regular_hours: bool,

    /// Restrict fetched bars to the US equity EXTENDED session (04:00-20:00
    /// ET, weekdays) — pre-market and after-hours included. Pass this when
    /// reproducing a gate verdict for a spec whose `schedule.sessions` is
    /// `extended`. Takes precedence over `--regular-hours` if both are given.
    #[arg(long, default_value_t = false)]
    extended_hours: bool,

    /// Slippage in basis points charged on pre-market/after-hours bars, for a
    /// spec whose `schedule.sessions` is `extended`. Ignored for every other
    /// spec. Defaults well above `--slippage-bps` because extended-hours
    /// spreads are multiples of regular-session ones.
    #[arg(long, default_value = "25")]
    extended_slippage_bps: Decimal,
    /// Bar span to fetch, e.g. `1m`. Only meaningful with `--instrument`.
    #[arg(long, default_value = "1m")]
    span: String,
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

async fn load_bars(cli: &Cli) -> anyhow::Result<Vec<spec_engine::Bar>> {
    if let Some(bars_path) = &cli.bars {
        let source = NdjsonBarSource::new(bars_path);
        return source
            .bars()
            .map_err(|e| anyhow::anyhow!("reading bars {}: {e}", bars_path.display()));
    }

    // clap's `bar_source` group guarantees exactly one of `bars`/`instrument`
    // is set, and `instrument` requires `from`+`to`, so all three are
    // present whenever we reach here.
    let instrument = cli
        .instrument
        .as_ref()
        .expect("clap bar_source group guarantees instrument when bars is absent");
    let from_ns = cli
        .from
        .expect("clap requires_all guarantees from when instrument is set");
    let to_ns = cli
        .to
        .expect("clap requires_all guarantees to when instrument is set");

    let pg_cfg = timescale_bars::PgConfig::from_env();
    let pool = timescale_bars::connect(&pg_cfg)
        .await
        .map_err(|e| anyhow::anyhow!("connecting to timescale: {e}"))?;
    let session = if cli.extended_hours {
        common::session::Session::for_equity(true)
    } else if cli.regular_hours {
        common::session::Session::for_equity(false)
    } else {
        common::session::Session::Any
    };
    timescale_bars::fetch_bars(&pool, instrument, &cli.span, None, session, from_ns, to_ns)
        .await
        .map_err(|e| anyhow::anyhow!("fetching bars for {instrument}: {e}"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let spec_json = std::fs::read_to_string(&cli.spec)
        .map_err(|e| anyhow::anyhow!("reading spec {}: {e}", cli.spec.display()))?;
    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;

    let raw_bars = load_bars(&cli).await?;

    let report = run_backtest(
        &any_spec,
        &raw_bars,
        &BacktestConfig {
            capital: cli.capital,
            fee_bps: cli.fee_bps,
            slippage_bps: cli.slippage_bps,
            extended_slippage_bps: cli.extended_slippage_bps,
            equity_fee_bps: None,
            equity_slippage_bps: None,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn base_args() -> Vec<&'static str> {
        vec!["backtester", "--spec", "spec.json", "--capital", "1000"]
    }

    #[test]
    fn parses_with_bars_file_source_only() {
        let mut args = base_args();
        args.extend(["--bars", "bars.ndjson"]);

        let cli = Cli::try_parse_from(args).expect("parses");

        assert_eq!(cli.bars, Some(PathBuf::from("bars.ndjson")));
        assert_eq!(cli.instrument, None);
    }

    #[test]
    fn parses_with_instrument_from_to_source_only() {
        let mut args = base_args();
        args.extend(["--instrument", "AAPL.US", "--from", "1000", "--to", "2000"]);

        let cli = Cli::try_parse_from(args).expect("parses");

        assert_eq!(cli.bars, None);
        assert_eq!(cli.instrument, Some("AAPL.US".to_string()));
        assert_eq!(cli.from, Some(1000));
        assert_eq!(cli.to, Some(2000));
        assert_eq!(cli.span, "1m", "default span is 1m");
    }

    #[test]
    fn rejects_neither_bars_nor_instrument() {
        let args = base_args();

        let err = Cli::try_parse_from(args).expect_err("neither source given");

        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn rejects_both_bars_and_instrument() {
        let mut args = base_args();
        args.extend([
            "--bars",
            "bars.ndjson",
            "--instrument",
            "AAPL.US",
            "--from",
            "1000",
            "--to",
            "2000",
        ]);

        let err = Cli::try_parse_from(args).expect_err("both sources given");

        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn rejects_instrument_without_from_and_to() {
        let mut args = base_args();
        args.extend(["--instrument", "AAPL.US"]);

        let err = Cli::try_parse_from(args).expect_err("instrument without from/to");

        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn accepts_a_non_default_span() {
        let mut args = base_args();
        args.extend([
            "--instrument",
            "AAPL.US",
            "--from",
            "1000",
            "--to",
            "2000",
            "--span",
            "5m",
        ]);

        let cli = Cli::try_parse_from(args).expect("parses");

        assert_eq!(cli.span, "5m");
    }
}
