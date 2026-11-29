//! Offline promotion runner: recompute geometry + run the backtest gate over
//! a spec+bars(+optional sidecar claims) -> a `PromotionReport`. Heavy
//! compute stays offline — core-api never backtests synchronously. Task 8
//! adds `--submit` to POST the finished report to the registry.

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

/// The registry bearer is read from this variable, never from argv (#99): it
/// is admitted as role `service`, which can place orders and close positions,
/// and argv is world-readable in `/proc/<pid>/cmdline` and lands in shell
/// history. Same variable `agent-runner`'s `factory_run --submit` reads.
const TOKEN_ENV: &str = "BOT_SERVICE_TOKEN";

#[derive(Parser)]
#[command(name = "promote")]
struct Cli {
    /// Path to a validated strategy spec JSON file (either v0.1 or v0.2).
    #[arg(long)]
    spec: PathBuf,
    /// Path to an NDJSON file of 1m bars for the backtest gate.
    #[arg(long)]
    bars: PathBuf,
    /// Optional sidecar stated-claims JSON (an agent's untrusted assertion).
    #[arg(long)]
    claims: Option<PathBuf>,
    /// Starting capital for the backtest gate.
    #[arg(long)]
    capital: Decimal,
    #[arg(long, default_value = "0")]
    fee_bps: Decimal,
    #[arg(long, default_value = "0")]
    slippage_bps: Decimal,
    /// Optional `GateConfig` JSON override (partial — unset fields default).
    #[arg(long)]
    config: Option<PathBuf>,
    /// The registry version this report is for, if already known.
    #[arg(long)]
    version: Option<i32>,
    /// Where to write the JSON report; stdout if omitted.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Core-api base URL to POST the finished report to (with `--submit`).
    #[arg(long)]
    registry_url: Option<String>,
    /// POST the finished report to `--registry-url` (requires `--version`,
    /// `--registry-url`, and the bearer in `BOT_SERVICE_TOKEN`).
    #[arg(long)]
    submit: bool,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let report = run(&cli)?;
    let json = report
        .to_json()
        .map_err(|e| anyhow::anyhow!("serializing report: {e}"))?;

    if cli.submit {
        let version = cli
            .version
            .ok_or_else(|| anyhow::anyhow!("--submit requires --version"))?;
        let registry_url = cli
            .registry_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--submit requires --registry-url"))?;
        let token = submit_token(|k| std::env::var(k).ok())?;
        submit::submit_report(registry_url, &report.spec_id, version, &token, &report)
            .map_err(|e| anyhow::anyhow!("submit: {e}"))?;
    }

    match &cli.out {
        Some(path) => std::fs::write(path, &json)
            .map_err(|e| anyhow::anyhow!("writing report {}: {e}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}

/// The `--submit` bearer from `TOKEN_ENV`; an unset or empty variable is an
/// error, not an unauthenticated POST.
fn submit_token(env: impl Fn(&str) -> Option<String>) -> anyhow::Result<String> {
    env(TOKEN_ENV)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| anyhow::anyhow!("--submit requires {TOKEN_ENV} to be set"))
}

fn run(cli: &Cli) -> anyhow::Result<PromotionReport> {
    let spec_json = std::fs::read_to_string(&cli.spec)
        .map_err(|e| anyhow::anyhow!("reading spec {}: {e}", cli.spec.display()))?;
    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;

    let claims = load_claims(cli.claims.as_deref())?;
    let config = load_config(cli.config.as_deref())?;

    let recomputed = geometry::recompute(&any_spec);
    let gate = check::check(recomputed, claims, &config);

    let source = NdjsonBarSource::new(&cli.bars);
    let raw_bars = source
        .bars()
        .map_err(|e| anyhow::anyhow!("reading bars {}: {e}", cli.bars.display()))?;
    let backtest_report = run_backtest(
        &any_spec,
        &raw_bars,
        &BacktestConfig {
            extended_slippage_bps: Decimal::from(25),
            equity_fee_bps: None,
            equity_slippage_bps: None,
            capital: cli.capital,
            fee_bps: cli.fee_bps,
            slippage_bps: cli.slippage_bps,
        },
    )?;
    let bt = BacktestThresholds {
        sharpe: backtest_report.metrics.sharpe,
        max_drawdown_pct: backtest_report.metrics.max_drawdown_pct,
        num_trades: backtest_report.metrics.num_trades,
        total_return_pct: backtest_report.metrics.total_return_pct,
    };
    let gate = check::fold_backtest_gates(gate, &bt, &config);

    Ok(PromotionReport {
        spec_id: spec_id_of(&any_spec),
        version: cli.version,
        backtest: BacktestSummary {
            sharpe: backtest_report.metrics.sharpe,
            max_drawdown_pct: backtest_report.metrics.max_drawdown_pct,
            total_return_pct: backtest_report.metrics.total_return_pct,
            num_trades: backtest_report.metrics.num_trades,
            exits: promotion::report::ExitCounts {
                stop_loss: backtest_report.metrics.exits.stop_loss,
                trailing_stop: backtest_report.metrics.exits.trailing_stop,
                take_profit: backtest_report.metrics.exits.take_profit,
                time_stop: backtest_report.metrics.exits.time_stop,
                signal: backtest_report.metrics.exits.signal,
            },
        },
        gate,
    })
}

fn spec_id_of(spec: &AnySpec) -> String {
    match spec {
        AnySpec::V1(v1) => v1.id.clone(),
        AnySpec::V2(v2) => v2.id.clone(),
    }
}

fn load_claims(path: Option<&std::path::Path>) -> anyhow::Result<Option<StatedMetrics>> {
    match path {
        Some(p) => {
            let text = std::fs::read_to_string(p)
                .map_err(|e| anyhow::anyhow!("reading claims {}: {e}", p.display()))?;
            let claims: StatedMetrics = serde_json::from_str(&text)
                .map_err(|e| anyhow::anyhow!("invalid claims JSON: {e}"))?;
            Ok(Some(claims))
        }
        None => Ok(None),
    }
}

fn load_config(path: Option<&std::path::Path>) -> anyhow::Result<GateConfig> {
    match path {
        Some(p) => {
            let text = std::fs::read_to_string(p)
                .map_err(|e| anyhow::anyhow!("reading gate config {}: {e}", p.display()))?;
            serde_json::from_str(&text)
                .map_err(|e| anyhow::anyhow!("invalid gate config JSON: {e}"))
        }
        None => Ok(GateConfig::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    // A per-call counter, not just `process::id()`: `cargo test` runs tests
    // in parallel threads within the same process, and every test in this
    // module calls `golden_cli` (same `name` args, e.g. "spec.json"), so
    // `process::id()` alone collides across concurrently-running tests —
    // one test's write can truncate a file another test is mid-read on,
    // surfacing as a spurious "EOF while parsing a value" JSON error.
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn write_temp(name: &str, contents: &str) -> PathBuf {
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "promote_test_{}_{unique}_{name}",
            std::process::id()
        ));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        path
    }

    /// SmaCross(2,3) — the schema floor is `fast>=2`/`slow>=3`
    /// (`contracts/schemas/strategy_spec.schema.json`), so the design doc's
    /// SmaCross(1,2) shorthand doesn't validate here (`main()` runs every
    /// spec through `parse_any`'s JSON-Schema gate, unlike
    /// `tools/backtester`'s own golden test, which builds `AnySpec::V1`
    /// directly and never validates) — stop=5%, take_profit=6.85% (R:R =
    /// 6.85/5 = 1.37, the same keystone ratio `crates/promotion`'s own tests
    /// use), FixedFraction 25%, D1 — built via the Rust type (not
    /// hand-written JSON) so the serialized form is GUARANTEED schema-valid
    /// (mirrors `contracts::spec`'s own `round_trips_through_typed_form`
    /// proof). `max_gross_exposure=1.25` matches the recomputed
    /// `gross_exposure_fraction` (25% × 5 positions) exactly so the healthy
    /// golden run doesn't spuriously trip `GrossExposureExceedsCap`.
    fn golden_spec() -> contracts::spec::StrategySpec {
        use contracts::spec::*;
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "promote-golden".to_string(),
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
                stop_loss_pct: 5.0,
                take_profit_pct: Some(6.85),
                trailing_stop_pct: None,
                time_stop_bars: None,
                atr: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.25,
                daily_loss_kill_pct: 5.0,
                max_drawdown_kill_pct: 20.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                sessions: Default::default(),
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    // 6-bar fixture (closes 12,10,10,12,11.4,13), flat OHLC per bar, D1-spaced
    // — re-derived from `tools/backtester`'s own SmaCross(1,2) golden fixture
    // for SmaCross(2,3): `SmaCross`'s cross is edge-triggered off a `prev_above`
    // state that starts `None` (`crates/spec-engine/src/signals.rs`), so the
    // FIRST bar where both SMAs become computable never fires (no prior state
    // to transition from) — the leading 12 exists purely to seed that first
    // (silent) "below" state at b3 (fast=10 < slow=10.667) so b4's rise to 12
    // (fast=11 > slow=10.667) is a genuine cross-above, firing Enter. The tail
    // (12, 11.4, 13) is byte-identical to backtester's own fixture and
    // reproduces the same walk: Enter fills at b5's open=11.4, that bar's
    // close=11.4 hits the interpreter's 5% stop off entry-level=12 (11.4),
    // Exit(StopLoss) fills at b6's open=13 — one completed, profitable
    // round-trip trade (`num_trades=1`), satisfying the default
    // `GateConfig::min_trades=1` gate.
    const GOLDEN_BARS_NDJSON: &str = concat!(
        "{\"ts_ns\":0,\"open\":\"12.0\",\"high\":\"12.0\",\"low\":\"12.0\",\"close\":\"12.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":86400000000000,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":172800000000000,\"open\":\"10.0\",\"high\":\"10.0\",\"low\":\"10.0\",\"close\":\"10.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":259200000000000,\"open\":\"12.0\",\"high\":\"12.0\",\"low\":\"12.0\",\"close\":\"12.0\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":345600000000000,\"open\":\"11.4\",\"high\":\"11.4\",\"low\":\"11.4\",\"close\":\"11.4\",\"volume\":\"100\"}\n",
        "{\"ts_ns\":432000000000000,\"open\":\"13.0\",\"high\":\"13.0\",\"low\":\"13.0\",\"close\":\"13.0\",\"volume\":\"100\"}\n",
    );

    fn golden_cli(claims_path: Option<PathBuf>) -> Cli {
        let spec_json = serde_json::to_string(&golden_spec()).unwrap();
        Cli {
            spec: write_temp("spec.json", &spec_json),
            bars: write_temp("bars.ndjson", GOLDEN_BARS_NDJSON),
            claims: claims_path,
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            config: None,
            version: None,
            out: None,
            registry_url: None,
            submit: false,
        }
    }

    const REQUIRED_ARGS: [&str; 7] = [
        "promote",
        "--spec",
        "s.json",
        "--bars",
        "b.ndjson",
        "--capital",
        "1000",
    ];

    /// #99: a bearer on argv is world-readable (`/proc/<pid>/cmdline`) and
    /// lands in shell history. The flag must not exist at all.
    #[test]
    fn the_service_token_is_not_accepted_on_the_command_line() {
        let mut args = REQUIRED_ARGS.to_vec();
        args.extend(["--token", "leaked"]);
        assert!(Cli::try_parse_from(args).is_err());
        assert!(Cli::try_parse_from(REQUIRED_ARGS).is_ok());
    }

    #[test]
    fn submit_reads_the_token_from_the_environment() {
        let env = |k: &str| (k == TOKEN_ENV).then(|| "from-env".to_string());
        assert_eq!(submit_token(env).unwrap(), "from-env");
    }

    #[test]
    fn submit_without_a_token_in_the_environment_is_an_error() {
        assert!(submit_token(|_| None).is_err());
        assert!(submit_token(|_| Some(String::new())).is_err());
    }

    #[test]
    fn promotion_report_is_byte_stable_across_two_runs() {
        let claims_path = write_temp("claims_stable.json", r#"{"risk_reward": "1.37"}"#);
        let cli = golden_cli(Some(claims_path));
        let report_a = run(&cli).unwrap();
        let report_b = run(&cli).unwrap();
        assert_eq!(report_a.to_json().unwrap(), report_b.to_json().unwrap());
    }

    #[test]
    fn promotion_report_passes_with_a_matching_claim_and_a_healthy_backtest() {
        let claims_path = write_temp("claims_pass.json", r#"{"risk_reward": "1.37"}"#);
        // The golden spec's R:R is deliberately 1.37 (the shared legacy
        // keystone ratio) — below `GateConfig::default()`'s 1.5 floor. A
        // partial `--config` override (Step 1's `#[serde(default)]`) relaxes
        // just that one knob so THIS test proves "a healthy backtest + a
        // matching claim passes", not "1.37 clears the default floor" (a
        // separate, unrelated claim this fixture was never meant to make).
        let config_path = write_temp("gate_config.json", r#"{"min_risk_reward": "1.0"}"#);
        let mut cli = golden_cli(Some(claims_path));
        cli.config = Some(config_path);
        let report = run(&cli).unwrap();
        assert_eq!(report.spec_id, "promote-golden");
        assert_eq!(
            report.gate.recomputed.risk_reward,
            Some(Decimal::new(137, 2))
        );
        assert!(
            report.gate.violations.is_empty(),
            "{:?}",
            report.gate.violations
        );
        assert_eq!(report.gate.verdict, promotion::check::Verdict::Pass);
    }

    #[test]
    fn promotion_report_flags_a_mismatched_claim_and_fails() {
        let bad_claims = write_temp("claims_bad.json", r#"{"risk_reward": "2.5"}"#);
        let cli = golden_cli(Some(bad_claims));
        let report = run(&cli).unwrap();
        assert_eq!(report.gate.verdict, promotion::check::Verdict::Fail);
        assert!(report
            .gate
            .violations
            .iter()
            .any(|v| matches!(v, promotion::check::Violation::StatedNeqRecomputed { .. })));
    }

    #[test]
    fn promotion_report_runs_without_claims() {
        let cli = golden_cli(None);
        let report = run(&cli).unwrap();
        assert!(report
            .gate
            .violations
            .iter()
            .all(|v| !matches!(v, promotion::check::Violation::StatedNeqRecomputed { .. })));
    }
}
