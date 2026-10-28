//! F-44: replay the trade-idea committee's last three steps (research
//! manager, trader, risk manager) on every stored committee run, under a
//! candidate prompt set, and judge each idea with the gate core-api runs.
//!
//! DRY RUN. It only SELECTs, from a session opened read-only, and it never
//! claims, reports, writes an idea or touches the live worker. The analysts'
//! reports and the bull/bear debate are not re-run: they are rebuilt from
//! the stored transcript (`ideas::replay`), so the candidate is judged on the
//! inputs the live committee had.
//!
//! Spend is capped twice: each replayed run by `--run-cap-usd`, through the
//! worker's own budgeted router, and the whole replay by `--cap-usd`
//! (`REPLAY_CAP_USD`). A run starts only while the spent total plus every
//! in-flight run's cap stays within the total, so the total can never be
//! exceeded. The model settings are the worker's own (`IDEA_LLM_*`).
//!
//! Output: one `REPLAY {json}` line per run, then `REPLAY_SUMMARY {json}`.
//! A second binary in the agent-runner package (like `factory_run`) keeps
//! every LLM call inside agent-runner.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use chrono::{DateTime, NaiveDate, Utc};
use clap::Parser;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::Row;

use agent_runner::ideas::client::Claimed;
use agent_runner::ideas::committee::{self, roles};
use agent_runner::ideas::replay::{self, StoredTurn};
use agent_runner::ideas::worker::{self, WorkerConfig};
use agent_runner::prompts::PromptStore;

#[derive(Parser)]
#[command(name = "idea-replay")]
struct Cli {
    /// The candidate prompt set: the research manager, trader and risk
    /// manager files are read from here.
    #[arg(long)]
    prompts_dir: PathBuf,
    /// The live prompt set, replayed on a sample of runs to see how often
    /// the old manager repeats its stored answer.
    #[arg(long)]
    baseline_prompts_dir: Option<PathBuf>,
    /// Replay every Nth run under the baseline set too (0: none).
    #[arg(long, default_value_t = 0)]
    baseline_every: usize,
    /// Only runs started on or after this UTC day.
    #[arg(long)]
    since: Option<NaiveDate>,
    /// At most this many runs, oldest first.
    #[arg(long)]
    limit: Option<usize>,
    /// Runs replayed at once.
    #[arg(long, default_value_t = 4)]
    concurrency: usize,
    /// The whole replay's spend cap, in USD (else `REPLAY_CAP_USD`; one of
    /// the two is required).
    #[arg(long)]
    cap_usd: Option<Decimal>,
    /// Each replayed run's spend cap, in USD (three to four frontier calls).
    #[arg(long, default_value = "0.50")]
    run_cap_usd: Decimal,
}

/// One stored committee run with everything the rebuild needs.
struct StoredRun {
    run_id: i64,
    idea_id: String,
    started_at: DateTime<Utc>,
    origin: String,
    claimed: Claimed,
    turns: Vec<StoredTurn>,
}

const RUNS_SQL: &str = "\
SELECT r.run_id, r.idea_id, r.started_at, r.transcript::text AS transcript,
       i.symbol, i.origin, i.direction_hint,
       c.context_id, c.as_of_session, c.reference_px, c.shortable, c.atr14,
       c.earnings_in_days, c.earnings_reported_days_ago, c.payload::text AS payload
  FROM idea_runs r
  JOIN trade_ideas i ON i.id = r.idea_id
  JOIN trade_idea_contexts c ON c.context_id = r.context_id
 WHERE r.outcome IN ('analyzed', 'rejected')
   AND r.transcript IS NOT NULL
   AND ($1::date IS NULL OR r.started_at >= $1::date)
 ORDER BY r.started_at, r.run_id";

async fn load_runs(since: Option<NaiveDate>) -> anyhow::Result<Vec<StoredRun>> {
    let mut pg = marketdata_store::PgConfig::from_env();
    pg.database = common::config::env_or("PGDATABASE", "trading");
    // Every statement of this session is read-only, whatever the SQL says.
    let opts =
        marketdata_store::build_options(&pg).options([("default_transaction_read_only", "on")]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .context("connect to the trading database")?;
    let rows = sqlx::query(RUNS_SQL)
        .bind(since)
        .fetch_all(&pool)
        .await
        .context("read stored committee runs")?;
    let mut runs = Vec::with_capacity(rows.len());
    for r in rows {
        let run_id: i64 = r.try_get("run_id")?;
        let transcript: String = r.try_get("transcript")?;
        let payload: String = r.try_get("payload")?;
        let turns: Vec<StoredTurn> = serde_json::from_str(&transcript)
            .with_context(|| format!("run {run_id}: transcript"))?;
        let as_of: NaiveDate = r.try_get("as_of_session")?;
        let claimed: Claimed = serde_json::from_value(json!({
            "run_id": run_id,
            "idea": {
                "id": r.try_get::<String, _>("idea_id")?,
                "symbol": r.try_get::<String, _>("symbol")?,
                "origin": r.try_get::<String, _>("origin")?,
                "direction_hint": r.try_get::<Option<String>, _>("direction_hint")?,
            },
            "context": {
                "context_id": r.try_get::<i64, _>("context_id")?,
                "as_of_session": as_of,
                "reference_px": r.try_get::<Option<Decimal>, _>("reference_px")?,
                "shortable": r.try_get::<Option<bool>, _>("shortable")?,
                "atr14": r.try_get::<Option<Decimal>, _>("atr14")?,
                "earnings_in_days": r.try_get::<Option<i32>, _>("earnings_in_days")?,
                "earnings_reported_days_ago":
                    r.try_get::<Option<i32>, _>("earnings_reported_days_ago")?,
                "payload": serde_json::from_str::<Value>(&payload)
                    .with_context(|| format!("run {run_id}: payload"))?,
            },
            "macro": null,
        }))
        .with_context(|| format!("run {run_id}: claim shape"))?;
        runs.push(StoredRun {
            run_id,
            idea_id: r.try_get("idea_id")?,
            started_at: r.try_get("started_at")?,
            origin: r.try_get("origin")?,
            claimed,
            turns,
        });
    }
    Ok(runs)
}

/// The macro turn each run read when it wrote none itself: the newest macro
/// turn of an earlier run of the same session (the worker's cache).
fn session_macros(runs: &[StoredRun]) -> HashMap<i64, StoredTurn> {
    let mut latest: HashMap<NaiveDate, StoredTurn> = HashMap::new();
    let mut out = HashMap::new();
    // `runs` is in start order, so `latest` holds the newest earlier note.
    for run in runs {
        let session = run.claimed.context.as_of_session;
        match run.turns.iter().find(|t| t.role == roles::MACRO) {
            Some(own) => {
                latest.insert(session, own.clone());
            }
            None => {
                if let Some(t) = latest.get(&session) {
                    out.insert(run.run_id, t.clone());
                }
            }
        }
    }
    out
}

/// The spend ledger shared by every task: what was spent, and what the
/// in-flight runs may still spend.
struct Ledger {
    cap: Decimal,
    spent: Decimal,
    reserved: Decimal,
}

/// What a reservation found.
#[derive(Debug, PartialEq, Eq)]
enum Reserve {
    Granted,
    /// Room frees up as in-flight runs settle below their caps.
    Wait,
    /// Even with nothing in flight the run's cap does not fit: spent only
    /// grows, so it never will.
    Exhausted,
}

impl Ledger {
    fn reserve(&mut self, run_cap: Decimal) -> Reserve {
        if self.spent + run_cap > self.cap {
            return Reserve::Exhausted;
        }
        if self.spent + self.reserved + run_cap > self.cap {
            return Reserve::Wait;
        }
        self.reserved += run_cap;
        Reserve::Granted
    }
    fn settle(&mut self, run_cap: Decimal, spent: Decimal) {
        self.reserved -= run_cap;
        self.spent += spent;
    }
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// One prompt set's pass over one run: decide, gate, cost.
async fn pass(
    cfg: &WorkerConfig,
    prompts: &PromptStore,
    run: &StoredRun,
    inputs: &committee::DecisionInputs,
    ledger: &Mutex<Ledger>,
) -> Value {
    loop {
        let r = ledger.lock().unwrap().reserve(cfg.run_cap_usd);
        match r {
            Reserve::Granted => break,
            Reserve::Wait => tokio::time::sleep(Duration::from_millis(250)).await,
            Reserve::Exhausted => return json!({"status": "skipped_cap"}),
        }
    }
    let result = match worker::build_router(cfg) {
        Ok((router, _)) => {
            let out = committee::decide(&router, prompts, &run.claimed.idea.symbol, inputs).await;
            (out, router.provider().snapshot())
        }
        Err(e) => {
            ledger
                .lock()
                .unwrap()
                .settle(cfg.run_cap_usd, Decimal::ZERO);
            return json!({"status": "error", "error": cut(&e.to_string(), 300)});
        }
    };
    let (out, snap) = result;
    let spent = snap.spent;
    ledger.lock().unwrap().settle(cfg.run_cap_usd, spent);
    // Input read, and the share of it written to and read from the cache.
    let tokens = json!({
        "input": snap.input_tokens, "output": snap.output_tokens,
        "cache_write": snap.cache_write_tokens, "cache_read": snap.cache_read_tokens,
    });
    match out {
        Err(e) => json!({"status": "error", "error": cut(&e.to_string(), 300),
                         "cost_usd": spent, "tokens": tokens}),
        Ok(o) => {
            let manager = o
                .transcript
                .iter()
                .find(|t| t.role == roles::MANAGER)
                .map(|t| t.output.as_str())
                .unwrap_or("");
            let gate = o
                .idea
                .as_ref()
                .and_then(|i| worker::runner_gate(i, &run.claimed));
            json!({
                "status": "ok",
                "decision": replay::manager_decision(manager),
                "manager": cut(manager, 600),
                "trader_called": o.transcript.iter().any(|t| t.role == roles::TRADER),
                "risk_called": o.transcript.iter().any(|t| t.role == roles::RISK),
                "idea": o.idea.as_ref().map(|i| json!({
                    "direction": i["direction"], "rating": i["rating"], "entry": i["entry"],
                    "stop": i["stop"], "target": i["target"], "horizon_days": i["horizon_days"],
                    "confidence": i["confidence"],
                })),
                "rejection_reason": o.rejection_reason.as_deref().map(|r| cut(r, 400)),
                "gate": gate.map(|g| json!({"verdict": g["verdict"], "violations": g["violations"]})),
                "cost_usd": spent,
                "tokens": tokens,
                "models": o.models,
            })
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let cli = Cli::parse();
    let cap_usd = match cli.cap_usd {
        Some(c) => c,
        None => std::env::var("REPLAY_CAP_USD")
            .context("--cap-usd or REPLAY_CAP_USD is required")?
            .parse()
            .context("REPLAY_CAP_USD is not a decimal")?,
    };
    let candidate = Arc::new(PromptStore::load(&cli.prompts_dir));
    for role in [roles::MANAGER, roles::TRADER, roles::RISK] {
        anyhow::ensure!(
            candidate.get(role).is_some(),
            "{role}.md is missing from {}",
            cli.prompts_dir.display()
        );
    }
    let baseline = cli
        .baseline_prompts_dir
        .as_ref()
        .map(|d| Arc::new(PromptStore::load(d)));

    let cfg = WorkerConfig {
        core_api_url: String::new(),
        service_token: String::new(),
        poll: Duration::from_secs(0),
        run_cap_usd: cli.run_cap_usd,
        news_max_chars: 0,
        stale_after: Duration::from_secs(0),
    };
    let mut runs = load_runs(cli.since).await?;
    if let Some(n) = cli.limit {
        runs.truncate(n);
    }
    let macros = Arc::new(session_macros(&runs));
    tracing::info!(runs = runs.len(), cap_usd = %cap_usd, "idea replay: starting");

    let ledger = Arc::new(Mutex::new(Ledger {
        cap: cap_usd,
        spent: Decimal::ZERO,
        reserved: Decimal::ZERO,
    }));
    let gate = Arc::new(tokio::sync::Semaphore::new(cli.concurrency.max(1)));
    let mut tasks = tokio::task::JoinSet::new();
    for (i, run) in runs.into_iter().enumerate() {
        let permit = gate.clone().acquire_owned().await?;
        let (cfg, candidate, baseline, macros, ledger) = (
            cfg.clone(),
            candidate.clone(),
            baseline.clone(),
            macros.clone(),
            ledger.clone(),
        );
        let with_baseline = cli.baseline_every > 0 && i % cli.baseline_every == 0;
        tasks.spawn(async move {
            let _permit = permit;
            let mut line = json!({
                "run_id": run.run_id, "idea_id": run.idea_id, "symbol": run.claimed.idea.symbol,
                "origin": run.origin, "session": run.claimed.context.as_of_session,
                "started_at": run.started_at,
            });
            match replay::rebuild(&run.claimed, &run.turns, macros.get(&run.run_id)) {
                Err(e) => line["rebuild_error"] = json!(e.to_string()),
                Ok(rebuilt) => {
                    line["exact"] = json!(rebuilt.exact);
                    line["macro_source"] = json!(rebuilt.macro_source);
                    line["old"] = json!({
                        "decision": rebuilt.old_manager.as_deref().and_then(replay::manager_decision),
                    });
                    line["new"] = pass(&cfg, &candidate, &run, &rebuilt.inputs, &ledger).await;
                    if let (true, Some(b)) = (with_baseline, baseline.as_ref()) {
                        line["baseline"] = pass(&cfg, b, &run, &rebuilt.inputs, &ledger).await;
                    }
                }
            }
            line
        });
    }

    let mut lines = Vec::new();
    while let Some(done) = tasks.join_next().await {
        let line = done?;
        println!("REPLAY {line}");
        lines.push(line);
    }
    lines.sort_by_key(|l| l["run_id"].as_i64());
    println!(
        "REPLAY_SUMMARY {}",
        summary(&lines, &ledger.lock().unwrap())
    );
    Ok(())
}

fn count<'a>(lines: &'a [Value], f: impl Fn(&'a Value) -> Option<String>) -> BTreeMap<String, u64> {
    let mut m = BTreeMap::new();
    for l in lines {
        if let Some(k) = f(l) {
            *m.entry(k).or_insert(0) += 1;
        }
    }
    m
}

fn summary(lines: &[Value], ledger: &Ledger) -> Value {
    let label = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Null => "unparsed".to_string(),
        other => other.to_string(),
    };
    let new_ok = |l: &Value| l["new"]["status"] == "ok";
    let tokens: BTreeMap<&str, u64> = ["input", "output", "cache_write", "cache_read"]
        .into_iter()
        .map(|k| {
            let sum = lines
                .iter()
                .map(|l| l["new"]["tokens"][k].as_u64().unwrap_or(0))
                .sum();
            (k, sum)
        })
        .collect();
    json!({
        "runs": lines.len(),
        "rebuild_errors": lines.iter().filter(|l| l.get("rebuild_error").is_some()).count(),
        "inexact": lines.iter().filter(|l| l["exact"] == false).count(),
        "old_decision": count(lines, |l| l.get("old").map(|o| label(&o["decision"]))),
        "new_status": count(lines, |l| l.get("new").map(|n| label(&n["status"]))),
        "new_decision": count(lines, |l| new_ok(l).then(|| label(&l["new"]["decision"]))),
        "trader_called": lines.iter().filter(|l| l["new"]["trader_called"] == true).count(),
        "risk_called": lines.iter().filter(|l| l["new"]["risk_called"] == true).count(),
        "ideas_approved": lines.iter().filter(|l| !l["new"]["idea"].is_null()).count(),
        "gate": count(lines, |l| l["new"]["gate"].get("verdict").map(label)),
        "rejection": count(lines, |l| l["new"]["rejection_reason"].as_str()
            .map(|r| r.split(':').next().unwrap_or(r).to_string())),
        "baseline_decision": count(lines, |l| l.get("baseline").filter(|b| b["status"] == "ok")
            .map(|b| label(&b["decision"]))),
        "baseline_repeats_old": lines.iter().filter(|l| l.get("baseline")
            .is_some_and(|b| b["status"] == "ok" && b["decision"] == l["old"]["decision"])).count(),
        "tokens": tokens,
        "spent_usd": ledger.spent,
        "cap_usd": ledger.cap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn the_total_is_never_exceeded_and_a_run_waits_for_in_flight_room() {
        let mut l = Ledger {
            cap: d("1.00"),
            spent: Decimal::ZERO,
            reserved: Decimal::ZERO,
        };
        assert_eq!(l.reserve(d("0.40")), Reserve::Granted);
        assert_eq!(l.reserve(d("0.40")), Reserve::Granted);
        // 0.80 held: a third run waits rather than being skipped...
        assert_eq!(l.reserve(d("0.40")), Reserve::Wait);
        // ...and fits once the first settles below its cap.
        l.settle(d("0.40"), d("0.10"));
        assert_eq!(l.reserve(d("0.40")), Reserve::Granted);
        l.settle(d("0.40"), d("0.40"));
        l.settle(d("0.40"), d("0.40"));
        // 0.90 spent: a 0.40 run can never fit.
        assert_eq!(l.reserve(d("0.40")), Reserve::Exhausted);
        assert_eq!(l.reserve(d("0.10")), Reserve::Granted);
        assert!(l.spent + l.reserved <= l.cap);
    }
}
