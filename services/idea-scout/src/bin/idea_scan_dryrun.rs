//! F-44 D slice 3: the scan dry run. Both funnels replayed over past
//! sessions with no core-api, no database and no order path, then `compare`
//! against the stored ideas. A second binary in the idea-scout package, so
//! its vendor reads stay behind context-sources as the scout's do; it ships
//! in idea-scout's image (`deploy/build/Dockerfile.services` SERVICE_BINS,
//! ci.yml's `images` matrix) for the paper-run harness's idea-scout mode.
//!
//! - `run --from DATE --to DATE [--twice] [--explain SESSION:SYMBOL]...`:
//!   the replay (`idea_scout::dryrun::run`), one `DRYRUN {json}` line per
//!   session and funnel as each finishes, then the forward, split-check and
//!   run lines. It reads its config through the scan's own pieces only
//!   (`dryrun::run::load_config`): never `BOT_SERVICE_TOKEN`,
//!   `CORE_API_URL`, FRED or the scout's switch.
//! - `compare --log FILE --ideas FILE [--out FILE]`: a run's lines (a raw
//!   job log will do) judged against the stored ideas (`GET /ideas`, the
//!   census body or its job log), the record's tables written to `--out`
//!   (else printed), the verdict printed. No vendor, no database.
//! - `calendar --from DATE --to DATE [--symbol SYMBOL]...`: the ETF
//!   look-through's calendar probe (slice S1, `idea_scout::dryrun::calendar`).
//!   Finnhub's earnings calendar asked for the window whole and as its two
//!   halves, one `CALENDAR {json}` line: what only the halves list, and each
//!   named symbol's events. Reads only `FINNHUB_*`.
//!
//! The funnels' JSON tracing shares stdout with the data lines, which is
//! why every data line carries the `DRYRUN ` prefix; `RUST_LOG` defaults to
//! `warn` here so the scout's info lines do not bury them.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use chrono::{NaiveDate, Utc};
use chrono_tz::America::New_York;
use clap::{Args, Parser, Subcommand};

use context_sources::alpaca::Alpaca;
use context_sources::finnhub::Finnhub;
use context_sources::massive::Massive;
use context_sources::EarningsSource;
use idea_scout::config::finnhub_config;
use idea_scout::dryrun::calendar;
use idea_scout::dryrun::compare::{self, Report};
use idea_scout::dryrun::replay::Live;
use idea_scout::dryrun::run::{self, Clock, ExplainPair, RunArgs};
use idea_scout::facts::RedisFacts;

/// How long a failed funnel waits before it tries again.
const RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Parser)]
#[command(
    name = "idea_scan_dryrun",
    about = "Replay the scout's movers and swing funnels on past sessions, and judge the replay against the stored ideas"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Replay both funnels on every session from --from to --to.
    Run(RunCmd),
    /// Judge a run's DRYRUN lines against the stored ideas.
    Compare(CompareCmd),
    /// Ask the earnings calendar for a window whole and in halves.
    Calendar(CalendarCmd),
}

#[derive(Args)]
struct RunCmd {
    /// The first weekday tried as a session (YYYY-MM-DD).
    #[arg(long)]
    from: NaiveDate,
    /// The last (YYYY-MM-DD).
    #[arg(long)]
    to: NaiveDate,
    /// Run every scan again from the first pass's answers, every list
    /// reversed and no vendor called, and report whether it came out the
    /// same.
    #[arg(long)]
    twice: bool,
    /// What became of SYMBOL on SESSION in each funnel; `*:SYMBOL` on every
    /// session. Repeatable.
    #[arg(long, value_name = "SESSION:SYMBOL")]
    explain: Vec<ExplainPair>,
}

#[derive(Args)]
struct CompareCmd {
    /// The run's output: its DRYRUN lines, anywhere in the file.
    #[arg(long)]
    log: PathBuf,
    /// The stored ideas: `GET /ideas`'s body, or the census job's log.
    #[arg(long)]
    ideas: PathBuf,
    /// Where to write the record's tables (markdown); printed when absent.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args)]
struct CalendarCmd {
    /// The window's first day (YYYY-MM-DD).
    #[arg(long)]
    from: NaiveDate,
    /// Its last day, inclusive.
    #[arg(long)]
    to: NaiveDate,
    /// A symbol whose events to list (an ETF's holding). Repeatable.
    #[arg(long = "symbol", value_name = "SYMBOL")]
    symbols: Vec<String>,
}

fn main() -> ExitCode {
    if std::env::var_os("RUST_LOG").is_none() {
        // Set before tracing starts and before any thread exists.
        std::env::set_var("RUST_LOG", "warn");
    }
    // First: it also installs the TLS provider every vendor client needs.
    common::telemetry::init();
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Run(cmd) => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("a tokio runtime")
            .and_then(|rt| rt.block_on(run(cmd))),
        Command::Compare(cmd) => compare(cmd),
        Command::Calendar(cmd) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("a tokio runtime")
            .and_then(|rt| rt.block_on(calendar(cmd))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("idea_scan_dryrun: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cmd: RunCmd) -> anyhow::Result<()> {
    let cfg = run::load_config(|key| std::env::var(key).ok())?;
    let vendors = Live {
        alpaca: Alpaca::new(&cfg.alpaca).context("the Alpaca client")?,
        massive: Massive::new(&cfg.massive).context("the Massive client")?,
        finnhub: Finnhub::new(&cfg.finnhub),
        facts: RedisFacts {
            url: cfg.scan.swing.redis_url.clone(),
        },
    };
    let started = Utc::now();
    let clock = Clock {
        started,
        today: started.with_timezone(&New_York).date_naive(),
        retry_delay: RETRY_DELAY,
    };
    let args = RunArgs {
        from: cmd.from,
        to: cmd.to,
        twice: cmd.twice,
        explain: cmd.explain,
    };
    let mut print = |line: idea_scout::dryrun::lines::Line| match line.to_log_line() {
        Ok(text) => println!("{text}"),
        Err(e) => eprintln!("idea_scan_dryrun: a line did not serialize: {e}"),
    };
    run::run(&vendors, &cfg.scan, &args, &clock, &mut print).await?;
    Ok(())
}

async fn calendar(cmd: CalendarCmd) -> anyhow::Result<()> {
    anyhow::ensure!(cmd.from <= cmd.to, "--from is after --to");
    let finnhub = Finnhub::new(
        &finnhub_config(|key| std::env::var(key).ok()).context("Finnhub (FINNHUB_API_KEY)")?,
    );
    let mid = calendar::split_at(cmd.from, cmd.to);
    let whole = finnhub.earnings(cmd.from, cmd.to).await?;
    let first = finnhub.earnings(cmd.from, mid).await?;
    let second = if mid < cmd.to {
        finnhub
            .earnings(mid + chrono::Duration::days(1), cmd.to)
            .await?
    } else {
        Vec::new()
    };
    let report = calendar::compare_windows(cmd.from, cmd.to, &whole, &first, &second, &cmd.symbols);
    println!("CALENDAR {}", serde_json::to_string(&report)?);
    Ok(())
}

fn compare(cmd: CompareCmd) -> anyhow::Result<()> {
    // Lossy: a job log can carry stray bytes, and only the data lines and
    // the body between the census's markers are read.
    let read = |path: &PathBuf| {
        std::fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .with_context(|| format!("reading {}", path.display()))
    };
    let log = read(&cmd.log)?;
    let ideas = read(&cmd.ideas)?;
    let report = compare::run_compare(&log, &ideas)?;
    let markdown = report.markdown();
    match &cmd.out {
        Some(path) => std::fs::write(path, &markdown)
            .with_context(|| format!("writing {}", path.display()))?,
        None => print!("{markdown}"),
    }
    println!("{}", summary(&report));
    Ok(())
}

/// The verdict in one line.
fn summary(r: &Report) -> String {
    let v = &r.verdict;
    let pass = |b: bool| if b { "pass" } else { "FAIL" };
    format!(
        "verdict: go-live {}; population {}; G0 {} ({} of {} reproduced); G1 {}; G2 {}; G3 {}",
        if v.go_live_allowed {
            "allowed"
        } else {
            "NOT allowed"
        },
        if v.population_matches {
            "matches"
        } else {
            "DIFFERS"
        },
        pass(v.g0),
        r.g0.reproduced,
        compare::CENSUS_SESSIONS,
        pass(v.g1),
        pass(v.g2),
        pass(v.g3),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scenario's own command line parses.
    #[test]
    fn the_scenarios_command_line_parses() {
        let cli = Cli::try_parse_from([
            "idea_scan_dryrun",
            "run",
            "--from",
            "2026-10-02",
            "--to",
            "2026-10-23",
            "--twice",
            "--explain",
            "2026-10-02:AMOD",
            "--explain",
            "*:CTVA",
        ])
        .unwrap();
        let Command::Run(cmd) = cli.command else {
            panic!("not run")
        };
        assert!(cmd.twice);
        assert_eq!(cmd.explain.len(), 2);
        assert_eq!(cmd.explain[1].session, None);
        assert!(Cli::try_parse_from([
            "idea_scan_dryrun",
            "run",
            "--from",
            "2026-10-02",
            "--to",
            "2026-10-23",
            "--explain",
            "CTVA"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "idea_scan_dryrun",
            "compare",
            "--log",
            "a.log",
            "--ideas",
            "b.json"
        ])
        .is_ok());
    }

    /// The calendar probe's command line parses, symbols repeatable.
    #[test]
    fn the_calendar_command_line_parses() {
        let cli = Cli::try_parse_from([
            "idea_scan_dryrun",
            "calendar",
            "--from",
            "2026-10-26",
            "--to",
            "2026-11-24",
            "--symbol",
            "INTC",
            "--symbol",
            "TSM",
        ])
        .unwrap();
        let Command::Calendar(cmd) = cli.command else {
            panic!("not calendar")
        };
        assert_eq!(cmd.symbols, vec!["INTC".to_string(), "TSM".to_string()]);
        assert!(
            Cli::try_parse_from(["idea_scan_dryrun", "calendar", "--from", "2026-10-26"]).is_err()
        );
    }
}
