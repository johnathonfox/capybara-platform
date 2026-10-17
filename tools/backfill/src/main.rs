//! `backfill` — load historical 1m bars from Alpaca into `md_bars_1m`.
//!
//! A batch job, which is what makes it allowed to talk to a vendor at all:
//! CLAUDE.md permits vendor calls from "feed handlers and batch jobs" only.
//! Bots, agents and the web never reach a vendor, and this does not run in a
//! service — it is invoked by an operator, or by the `gap-stats` CronJob
//! (`deploy/k8s/base/jobs.yaml`, F-21) as `--equities --resume` before it
//! recomputes the overnight-gap statistics, or by the `history-loader`
//! CronJob as `--load-followed` (#257) for a newly followed equity
//! (DECISIONS 23; see `followed`).
//!
//! # Why this exists
//!
//! `backtest_gate` fails closed when it cannot establish that a strategy
//! passes, and with a live feed alone the platform accumulates bars only as
//! fast as wall-clock. The strategy factory ran 17 consecutive cycles at
//! `pass: 0, fail: 2`, every report carrying `TooFewTrades { recomputed: 0 }`,
//! because a `1h` spec with a 120-bar lookback needs ~5 days of continuous
//! data and `md_bars_1m` held ~43 hours of sparse coverage. Alpaca serves a
//! year of 1m crypto bars; that gap was days of waiting for something that is
//! minutes of fetching.
//!
//! # It writes under the tape's own `source`, and that matters
//!
//! `md_bars_1m` is unique on `(ts_open, instrument_id, span, source)`. Crypto
//! rows carry `ALPACA_CRYPTO (2)` and equity rows `ALPACA_SIP (1)`.
//!
//! Live crypto bars carry `ALPACA_CRYPTO (2)` TOO: the consolidator builds them
//! from Alpaca's crypto trade stream (Coinbase and Kraken supply quotes only,
//! never trades). An earlier version of this comment said they carried
//! `COINBASE`/`KRAKEN` and so could never collide; they can (#88). Where both
//! wrote a minute, whichever landed first is kept — so this tool cannot repair
//! a live crypto minute that was already written, short or not. Live equity
//! bars are `ALPACA_IEX (9)` on the default feed, a different row from this
//! tool's SIP minutes. `marketdata_store::fetch_bars` is what keeps a reader
//! from seeing both copies of a contested minute.
//!
//! Crypto and equities differ only in endpoint and source — the two Alpaca
//! bars APIs return an identical payload shape, so `bars::decode_page` is
//! shared verbatim. See [`Feed`].
//!
//! # What it will not do, and the one exception
//!
//! It never updates an existing row (`ON CONFLICT DO NOTHING`). A minute
//! already recorded — by a previous run or by the live consolidator under the
//! same source — is left exactly as it was, so re-running is safe and boring.
//!
//! Except with `--repair-live` (BACKLOG `F-36`, operator choice 2026-10-16:
//! "go with (a), the nightly fix"). On SIP equities a live bar the
//! consolidator built that differs from Alpaca's REST bar for the same minute
//! is replaced with Alpaca's. The live stream loses prints Alpaca never
//! delivers, in bursts at the open and the close and at every feed-handlers
//! deploy, and nothing live can recover them; Alpaca's bar is the one the
//! platform claims to store. The bus bar a live strategy saw is untouched.

mod bars;
mod compare;
mod followed;

use anyhow::{bail, Context};
use clap::Parser;
use std::collections::HashSet;
use std::time::Duration;

/// `contracts/proto/market.proto`: `ALPACA_CRYPTO = 2`.
const SOURCE_ALPACA_CRYPTO: i16 = 2;
/// `contracts/proto/market.proto`: `ALPACA_SIP = 1` — the equities tape.
const SOURCE_ALPACA_SIP: i16 = 1;

/// Which Alpaca bars endpoint an instrument's history comes from, and the
/// `md_bars_1m.source` its rows are filed under.
///
/// The two endpoints return the SAME payload shape — `bars` keyed by venue
/// symbol, each bar `{t,o,h,l,c,v,n}`, plus `next_page_token` — so
/// `bars::decode_page` serves both unchanged and only the URL and the source
/// ordinal differ. Keeping the source distinct per tape is what lets a
/// backtest pin one and `fetch_bars` dedupe the rest.
struct Feed {
    url: &'static str,
    source: i16,
    /// The equities `feed` parameter, sent explicitly. Alpaca's default for
    /// this account happens to be SIP (measured 2026-09-16: 191 AAPL minutes
    /// 04:00-08:00 ET with no `feed` and with `feed=sip`, 0 with `feed=iex`),
    /// but a default can change with a plan, and the rows are FILED as SIP —
    /// the label must be what was asked for, not what was defaulted (#89).
    /// The crypto endpoint takes no such parameter.
    feed_param: Option<&'static str>,
}

fn feed_for(asset_class: &contracts::registry::AssetClass) -> Feed {
    match asset_class {
        contracts::registry::AssetClass::Crypto => Feed {
            url: "https://data.alpaca.markets/v1beta3/crypto/us/bars",
            source: SOURCE_ALPACA_CRYPTO,
            feed_param: None,
        },
        contracts::registry::AssetClass::UsEquity => Feed {
            url: "https://data.alpaca.markets/v2/stocks/bars",
            source: SOURCE_ALPACA_SIP,
            feed_param: Some("sip"),
        },
    }
}
/// `md_bars_1m.span` for one-minute bars, matching what every reader queries.
const SPAN_1M: &str = "1m";
/// Alpaca's documented maximum page size for this endpoint.
const PAGE_LIMIT: u32 = 10_000;
/// Client-side pacing between page requests (LESSONS §4: pace outbound broker
/// calls client-side; an SDK 429-retry hang is worse than waiting for a slot).
/// Alpaca's data plans allow at least 200 req/min, so this is deliberately
/// well inside the limit rather than tuned to it.
const PAGE_PAUSE: Duration = Duration::from_millis(250);
/// Rows per INSERT. Postgres caps a statement at 65535 bind parameters and
/// each row binds 11, so 4000 rows (44k params) stays comfortably under it.
const INSERT_CHUNK: usize = 4_000;
/// How far before the newest stored minute a `--resume` run starts. A day
/// re-fetches the tail a previous run may have cut at [`SIP_EMBARGO_MINUTES`]
/// or lost mid-page; `ON CONFLICT DO NOTHING` makes the overlap free.
const RESUME_OVERLAP_HOURS: i64 = 24;
/// Alpaca's Basic data plan refuses any SIP request whose `end` falls inside
/// the most recent 15 minutes (403, "subscription does not permit querying
/// recent SIP data"). The k3d account is entitled (2026-09-30 record); the
/// paper host's own account has no recorded entitlement, so the SIP feed's
/// window always ends a minute clear of that embargo. An entitled account
/// loses nothing: the next `--resume` run starts a day earlier.
const SIP_EMBARGO_MINUTES: i64 = 16;
/// How far after the window's start the oldest stored minute may sit and the
/// start still count as covered: the window can open on a weekend or a long
/// holiday weekend, when no minute exists to be stored.
const START_SLACK_DAYS: i64 = 5;
/// `pg_advisory_lock` key held for a whole writing run, so two runs never
/// fetch the same history at once. The CronJob's `concurrencyPolicy: Forbid`
/// cannot see a Job started by hand or by the deploy step
/// (`kubectl create job --from=cronjob/...`), so the exclusion lives here.
/// The value is arbitrary and only has to be this tool's own ("backfil").
const RUN_LOCK_KEY: i64 = 0x6261_636b_6669_6c00;

#[derive(Parser, Debug)]
#[command(
    name = "backfill",
    about = "Load historical 1m bars from Alpaca into md_bars_1m"
)]
struct Cli {
    /// Registry instrument id, e.g. `BTC-USD.X`, or a followed equity's
    /// `SYM.US` id (DECISIONS 23). Repeatable.
    #[arg(long = "instrument", required_unless_present_any = ["equities", "crypto", "load_followed"])]
    instruments: Vec<String>,
    /// Every US equity in the registry, then every followed equity, after any
    /// `--instrument`s (duplicates dropped). What the `gap-stats` CronJob
    /// passes, so an equity added to the registry or followed is backfilled
    /// without anyone editing a manifest.
    #[arg(long, default_value_t = false)]
    equities: bool,
    /// The history loader (#257): claim up to `--max-equities` followed
    /// equities whose history is missing, load each, measure its overnight
    /// gaps, and mark it loaded (or missing again, to retry). What the
    /// `history-loader` CronJob runs. Takes no other selector.
    #[arg(long, default_value_t = false, conflicts_with_all = ["instruments", "equities", "crypto", "dry_run"])]
    load_followed: bool,
    /// `--load-followed`: at most this many equities per run, so one run
    /// stays inside its Job's deadline.
    #[arg(long, default_value_t = 3)]
    max_equities: i64,
    /// `--load-followed`: a claim left `loading` for longer than this (a run
    /// that died) is taken again. Must exceed the loader Job's own deadline,
    /// or a live run's claim would be taken twice.
    #[arg(long, default_value_t = 3600)]
    stale_after_secs: u64,
    /// Every crypto pair in the registry, after the equities. The gate needs
    /// stored history to judge a crypto strategy (DECISIONS 22), and a host
    /// that does not stream crypto has none.
    #[arg(long, default_value_t = false)]
    crypto: bool,
    /// Skip what an earlier run already loaded. When the instrument's own
    /// source already covers the START of the window (its oldest stored
    /// minute within [`START_SLACK_DAYS`] of it), start at the newest stored
    /// minute less [`RESUME_OVERLAP_HOURS`]; otherwise fetch the whole window.
    /// Checking the start matters because the backfill is not the only writer
    /// of its source: a live SIP feed (the local overlay) and live crypto
    /// write the same `source`, so "something recent is stored" is not "the
    /// history is loaded". A first run fetches the whole window; a run cut
    /// short resumes where it stopped (pages arrive oldest first); a nightly
    /// run fetches about a day. It never looks for holes INSIDE the stored
    /// range: a plain re-run without `--resume` repairs those.
    #[arg(long, default_value_t = false)]
    resume: bool,
    /// How many days back from `--to` to fetch.
    #[arg(long, default_value_t = 365)]
    days: i64,
    /// End of the window, RFC3339. Defaults to now.
    #[arg(long)]
    to: Option<String>,
    /// Decode and report, writing nothing.
    #[arg(long, default_value_t = false)]
    dry_run: bool,
    /// SIP equities: replace every live bar the comparison finds apart from
    /// Alpaca's REST bar with Alpaca's (BACKLOG `F-36`), and mark it no
    /// longer the consolidator's ([`Q_REPLACE_LIVE_BAR`]). What the
    /// `gap-stats` CronJob passes. Without it the comparison only reports.
    #[arg(long, default_value_t = false)]
    repair_live: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let cli = Cli::parse();

    let key_id = std::env::var("ALPACA_KEY_ID")
        .context("ALPACA_KEY_ID must be set (never hardcode credentials)")?;
    let secret = std::env::var("ALPACA_SECRET_KEY").context("ALPACA_SECRET_KEY must be set")?;
    if key_id.is_empty() || secret.is_empty() {
        // An empty credential is not an absent one: the request would go out
        // and fail 401, which reads as a key problem rather than a config one.
        bail!("ALPACA_KEY_ID/ALPACA_SECRET_KEY are set but empty");
    }

    let registry = contracts::registry::Registry::load_default()?;
    let to = match &cli.to {
        Some(s) => chrono::DateTime::parse_from_rfc3339(s)
            .with_context(|| format!("--to {s:?} is not RFC3339"))?
            .with_timezone(&chrono::Utc),
        None => chrono::Utc::now(),
    };
    let from = to - chrono::Duration::days(cli.days);
    let now = chrono::Utc::now();

    let pool = if cli.dry_run {
        None
    } else {
        let cfg = marketdata_store::PgConfig::from_env();
        Some(
            marketdata_store::connect(&cfg)
                .await
                .context("connecting to the marketdata database")?,
        )
    };
    // Held until main returns; closing its session releases the lock.
    let _run_lock = match &pool {
        Some(pool) => Some(
            hold_run_lock(pool)
                .await
                .context("taking the backfill run lock")?,
        ),
        None => None,
    };

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let run = Run {
        http: &http,
        pool: pool.as_ref(),
        key_id: &key_id,
        secret: &secret,
        from,
        to,
        now,
        resume: cli.resume,
        repair_live: cli.repair_live,
    };

    if cli.load_followed {
        let pool = pool
            .as_ref()
            .context("--load-followed writes, so it never runs dry")?;
        return load_followed(
            &run,
            &registry,
            pool,
            cli.max_equities,
            cli.stale_after_secs,
        )
        .await;
    }

    let followed = followed_for(&registry, &cli.instruments, cli.equities).await?;
    let mut instruments =
        selected_instruments(&registry, &cli.instruments, cli.equities, cli.crypto);
    if cli.equities {
        // The followed set after the registry's equities, as gap-stats
        // measures them.
        for id in followed_store::equities(&registry, &followed) {
            if !instruments.contains(&id) {
                instruments.push(id);
            }
        }
    }
    let followed: HashSet<String> = followed.into_iter().collect();

    let mut total = 0u64;
    for instrument_id in &instruments {
        // Venue symbol mapping happens here and nowhere downstream — the rows
        // we write are keyed by our own instrument id (CLAUDE.md: instrument
        // ids come only from the registry, or decision 20's rule for a
        // followed equity).
        let target =
            followed::target(&registry, &followed, instrument_id).map_err(anyhow::Error::msg)?;
        total += run.one(instrument_id, &target).await?;
    }

    tracing::info!(
        bars = total,
        dry_run = cli.dry_run,
        from = %from.to_rfc3339(),
        to = %to.to_rfc3339(),
        "backfill: done"
    );
    Ok(())
}

/// The followed set, read only when the run needs it: for `--equities`, or
/// to vet an `--instrument` outside the registry. Unreadable under
/// `--equities` alone, the registry's equities still load (they guard the
/// order path); a followed equity keeps what is stored and catches up on the
/// next run. Unreadable when a named id needs it, the run fails: the id
/// cannot be vetted.
async fn followed_for(
    registry: &contracts::registry::Registry,
    named: &[String],
    equities: bool,
) -> anyhow::Result<Vec<String>> {
    let needs = named.iter().any(|id| registry.get(id).is_none());
    if !needs && !equities {
        return Ok(Vec::new());
    }
    let read = async {
        let pool = followed_store::connect().await?;
        followed_store::followed_ids(&pool).await
    };
    match read.await {
        Ok(ids) => Ok(ids),
        Err(e) if !needs => {
            tracing::error!(error = %e, "backfill: cannot read the followed equities; loading the registry's only");
            Ok(Vec::new())
        }
        Err(e) => Err(e).context("reading the followed equities to vet a named --instrument"),
    }
}

/// The history loader (#257). Claims up to `max` followed equities whose
/// history is missing, oldest follow first, and for each: loads its window,
/// measures its overnight gaps, and marks it `loaded`. A failure marks it
/// `none` again (counted on the row) and the loader moves on to the next;
/// the run then exits non-zero so the Job shows it. The run lock is taken
/// before claiming (in `main`), so a loader waiting behind the nightly run
/// holds no claim it could not work on.
async fn load_followed(
    run: &Run<'_>,
    registry: &contracts::registry::Registry,
    md_pool: &sqlx::PgPool,
    max: i64,
    stale_after_secs: u64,
) -> anyhow::Result<()> {
    let trading = followed_store::connect()
        .await
        .context("connecting to the trading database")?;
    let claimed =
        followed_store::claim_missing(&trading, max, Duration::from_secs(stale_after_secs))
            .await
            .context("claiming followed equities")?;
    if claimed.is_empty() {
        tracing::info!("history loader: no followed equity is missing its history");
        return Ok(());
    }
    // What was claimed is followed by definition; vetting it the same way as
    // a named id keeps one rule for what may reach a vendor URL.
    let followed: HashSet<String> = claimed.iter().cloned().collect();
    let mut failed = 0usize;
    for id in &claimed {
        let loaded = async {
            let target = followed::target(registry, &followed, id).map_err(anyhow::Error::msg)?;
            let bars = run.one(id, &target).await?;
            let measured = gap_stats::measure::measure_and_write(
                md_pool,
                id,
                run.now.timestamp_nanos_opt().unwrap_or(i64::MAX),
            )
            .await?;
            anyhow::Ok((bars, measured))
        };
        match loaded.await {
            Ok((bars, measured)) => {
                let marked = followed_store::mark_loaded(&trading, id).await?;
                tracing::info!(instrument_id = %id, bars, measured = ?measured, marked, "history loader: loaded");
            }
            Err(e) => {
                failed += 1;
                let marked = followed_store::mark_failed(&trading, id).await?;
                tracing::error!(instrument_id = %id, error = format!("{e:#}"), marked, "history loader: load failed; it will be retried");
            }
        }
    }
    tracing::info!(claimed = claimed.len(), failed, "history loader: done");
    if failed > 0 {
        anyhow::bail!(
            "{failed} of {} followed equities failed to load",
            claimed.len()
        );
    }
    Ok(())
}

/// What every instrument of one run shares.
struct Run<'a> {
    http: &'a reqwest::Client,
    pool: Option<&'a sqlx::PgPool>,
    key_id: &'a str,
    secret: &'a str,
    from: Ts,
    to: Ts,
    now: Ts,
    resume: bool,
    repair_live: bool,
}

impl Run<'_> {
    /// Load one instrument's window (or, with `--resume`, what it lacks) and
    /// return the bars written.
    async fn one(&self, instrument_id: &str, target: &followed::Target) -> anyhow::Result<u64> {
        let (pool, from, to, now) = (self.pool, self.from, self.to, self.now);
        let venue_symbol = &target.venue_symbol;
        let feed = feed_for(&target.asset_class);
        let end = window_end(&feed, to, now);
        let start = match (pool, self.resume) {
            (Some(pool), true) => {
                let stored = stored_range(pool, instrument_id, feed.source, from, end)
                    .await
                    .with_context(|| format!("reading the stored range of {instrument_id}"))?;
                let start = resume_start(from, stored);
                tracing::info!(
                    instrument_id = %instrument_id,
                    oldest_stored = ?stored.map(|(o, _)| o.to_rfc3339()),
                    newest_stored = ?stored.map(|(_, n)| n.to_rfc3339()),
                    start = %start.to_rfc3339(),
                    "backfill: resuming"
                );
                start
            }
            (None, true) => {
                // Nothing to read the stored range from; a dry run reports
                // the whole window, which is what a first run would fetch.
                tracing::info!(instrument_id = %instrument_id, "backfill: --resume ignored on a dry run");
                from
            }
            (_, false) => from,
        };
        if start >= end {
            tracing::info!(
                instrument_id = %instrument_id,
                start = %start.to_rfc3339(),
                end = %end.to_rfc3339(),
                "backfill: nothing to fetch"
            );
            return Ok(0);
        }
        let written = backfill_one(
            self.http,
            pool,
            self.key_id,
            self.secret,
            instrument_id,
            venue_symbol,
            &feed,
            start,
            end,
            self.repair_live,
        )
        .await?;
        tracing::info!(
            instrument_id = %instrument_id,
            venue_symbol = %venue_symbol,
            source = feed.source,
            bars = written,
            start = %start.to_rfc3339(),
            end = %end.to_rfc3339(),
            "backfill: instrument complete"
        );
        Ok(written)
    }
}

/// The instruments a run fetches: each `--instrument` in the order given,
/// then (with `--equities`) every registry US equity, then (with `--crypto`)
/// every registry crypto pair, each once.
fn selected_instruments(
    registry: &contracts::registry::Registry,
    named: &[String],
    equities: bool,
    crypto: bool,
) -> Vec<String> {
    use contracts::registry::AssetClass;
    let mut out: Vec<String> = Vec::new();
    let of = |class: AssetClass| {
        registry
            .iter()
            .filter(move |i| i.asset_class == class)
            .map(|i| i.id.clone())
    };
    let mut extra: Vec<String> = Vec::new();
    if equities {
        extra.extend(of(AssetClass::UsEquity));
    }
    if crypto {
        extra.extend(of(AssetClass::Crypto));
    }
    for id in named.iter().cloned().chain(extra) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Where a `--resume` run starts, from the (oldest, newest) minute stored
/// under the instrument's own source inside the window. Nothing stored, or a
/// stored range that does not reach back to the window's start, means the
/// whole window; otherwise a day before the newest minute, never before the
/// window.
fn resume_start(from: Ts, stored: Option<(Ts, Ts)>) -> Ts {
    match stored {
        Some((oldest, newest)) if oldest <= from + chrono::Duration::days(START_SLACK_DAYS) => {
            (newest - chrono::Duration::hours(RESUME_OVERLAP_HOURS)).max(from)
        }
        _ => from,
    }
}

/// The window's end for this feed: `to`, except that SIP stops
/// [`SIP_EMBARGO_MINUTES`] short of now.
fn window_end(
    feed: &Feed,
    to: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> chrono::DateTime<chrono::Utc> {
    if feed.feed_param == Some("sip") {
        to.min(now - chrono::Duration::minutes(SIP_EMBARGO_MINUTES))
    } else {
        to
    }
}

/// The oldest and newest minute stored for one instrument under one source,
/// within the window `[from, end)`. Bounded on both sides in SQL, so
/// TimescaleDB opens only the window's chunks and a `--to` in the past is not
/// read as done by later rows. Its own source only: a live IEX minute is not
/// a SIP minute, and must not make a SIP backfill think it is already done.
///
/// Backfill-written rows only (`emitted_trade_count IS NULL`; the consolidator
/// sets it on every bar it builds, BACKLOG `F-25`). A live SIP stream files
/// its bars under the same source, so anchoring on them would start every
/// run at the last live minute, and a night the job missed would never be
/// fetched.
const Q_STORED_RANGE: &str = "SELECT min(ts_open), max(ts_open) FROM md_bars_1m \
     WHERE instrument_id = $1 AND span = $2 AND source = $3 \
       AND ts_open >= $4 AND ts_open < $5 AND emitted_trade_count IS NULL";

type Ts = chrono::DateTime<chrono::Utc>;

async fn stored_range(
    pool: &sqlx::PgPool,
    instrument_id: &str,
    source: i16,
    from: Ts,
    end: Ts,
) -> Result<Option<(Ts, Ts)>, sqlx::Error> {
    let (oldest, newest): (Option<Ts>, Option<Ts>) = sqlx::query_as(Q_STORED_RANGE)
        .bind(instrument_id)
        .bind(SPAN_1M)
        .bind(source)
        .bind(from)
        .bind(end)
        .fetch_one(pool)
        .await?;
    Ok(oldest.zip(newest))
}

/// The consolidator's own bars (`emitted_trade_count IS NOT NULL`) over the
/// span of one REST page, for [`compare::Tally`] (BACKLOG `F-25`).
const Q_LIVE_BARS: &str = "SELECT ts_open_ns, open, high, low, close, volume, trade_count \
     FROM md_bars_1m WHERE instrument_id = $1 AND span = $2 AND source = $3 \
       AND ts_open >= $4 AND ts_open <= $5 AND emitted_trade_count IS NOT NULL";

async fn live_bars(
    pool: &sqlx::PgPool,
    instrument_id: &str,
    source: i16,
    page: &[bars::BarRow],
) -> Result<Vec<bars::BarRow>, sqlx::Error> {
    let (Some(first), Some(last)) = (page.first(), page.last()) else {
        return Ok(Vec::new());
    };
    let at = |ns: i64| chrono::DateTime::<chrono::Utc>::from_timestamp_nanos(ns);
    let rows: Vec<(
        i64,
        rust_decimal::Decimal,
        rust_decimal::Decimal,
        rust_decimal::Decimal,
        rust_decimal::Decimal,
        rust_decimal::Decimal,
        i64,
    )> = sqlx::query_as(Q_LIVE_BARS)
        .bind(instrument_id)
        .bind(SPAN_1M)
        .bind(source)
        .bind(at(first.ts_open_ns))
        .bind(at(last.ts_open_ns))
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(ts_open_ns, open, high, low, close, volume, trade_count)| bars::BarRow {
                ts_open_ns,
                open,
                high,
                low,
                close,
                volume,
                trade_count,
            },
        )
        .collect())
}

/// For one differing minute ([`compare::Tally::attribute`]): the volume
/// prints md_trades holds for it, counted as a stored bar counts them
/// (consolidator `corrections.rs`: a delivered print, not a correction's
/// replacement, that may add volume; a NULL flag is a row from before
/// migration 0005 and counts), and how many the live bar folded when it was
/// emitted. Bounded on `ts_event` to the minute, so TimescaleDB opens one
/// chunk.
const Q_STORED_PRINTS: &str = "SELECT \
       (SELECT count(*) FROM md_trades \
         WHERE instrument_id = $1 AND source = $2 AND ts_event >= $3 AND ts_event < $4 \
           AND replaces_seq IS NULL AND COALESCE(bar_volume, TRUE)), \
       (SELECT COALESCE(emitted_trade_count, trade_count) FROM md_bars_1m \
         WHERE instrument_id = $1 AND span = $5 AND source = $2 AND ts_open = $3)";

async fn stored_prints(
    pool: &sqlx::PgPool,
    instrument_id: &str,
    source: i16,
    ts_open_ns: i64,
) -> Result<(i64, i64), sqlx::Error> {
    let open = chrono::DateTime::<chrono::Utc>::from_timestamp_nanos(ts_open_ns);
    let (stored, folded): (i64, Option<i64>) = sqlx::query_as(Q_STORED_PRINTS)
        .bind(instrument_id)
        .bind(source)
        .bind(open)
        .bind(open + chrono::Duration::minutes(1))
        .bind(SPAN_1M)
        .fetch_one(pool)
        .await?;
    Ok((stored, folded.unwrap_or(0)))
}

/// Replace one live SIP bar with Alpaca's REST bar for its minute (BACKLOG
/// `F-36`), clearing `emitted_trade_count`.
///
/// Clearing it is what keeps the repair. The consolidator rebuilds a stored
/// bar from md_trades only while `emitted_trade_count` is set (a correction's
/// re-derivation when md_trades holds at least that many delivered prints,
/// `rebuild_late` when it holds more; migration 0004: "a NULL here means
/// never"). md_trades holds exactly the short live fold, so a correction for
/// the minute would otherwise put the short bar back. A NULL also files the
/// row with this tool's own: `--resume` may anchor on it, the next night's
/// comparison does not count it as live again, and the consolidator reports a
/// correction it cannot apply there as `not_a_consolidator_bar`.
///
/// Only a row still carrying `emitted_trade_count` is touched, so a repaired
/// or backfill-written bar is never rewritten and a second run changes
/// nothing. Bounded on `ts_open` to the minute, so TimescaleDB opens one
/// chunk (a compressed one is decompressed for the update, TimescaleDB 2.11+).
const Q_REPLACE_LIVE_BAR: &str = "UPDATE md_bars_1m \
     SET open = $5, high = $6, low = $7, close = $8, volume = $9, trade_count = $10, \
         emitted_trade_count = NULL \
     WHERE instrument_id = $1 AND span = $2 AND source = $3 AND ts_open = $4 \
       AND emitted_trade_count IS NOT NULL";

/// [`Q_REPLACE_LIVE_BAR`] for each REST bar of `rest` whose minute is in
/// `minutes` (the differing minutes [`compare::Tally::add`] returned for the
/// same page). Returns how many stored bars it replaced.
async fn replace_live_bars(
    pool: &sqlx::PgPool,
    instrument_id: &str,
    source: i16,
    rest: &[bars::BarRow],
    minutes: &[i64],
) -> Result<u64, sqlx::Error> {
    let mut replaced = 0u64;
    for r in rest.iter().filter(|r| minutes.contains(&r.ts_open_ns)) {
        let open = chrono::DateTime::<chrono::Utc>::from_timestamp_nanos(r.ts_open_ns);
        replaced += sqlx::query(Q_REPLACE_LIVE_BAR)
            .bind(instrument_id)
            .bind(SPAN_1M)
            .bind(source)
            .bind(open)
            .bind(r.open)
            .bind(r.high)
            .bind(r.low)
            .bind(r.close)
            .bind(r.volume)
            .bind(r.trade_count)
            .execute(pool)
            .await?
            .rows_affected();
    }
    Ok(replaced)
}

/// One REST page against the live bars stored over its span: counted into
/// `tally` (`F-25`) and, with `repair_live`, each differing live bar replaced
/// with REST's (`F-36`). Returns how many it replaced.
async fn compare_page(
    pool: &sqlx::PgPool,
    tally: &mut compare::Tally,
    instrument_id: &str,
    source: i16,
    page: &[bars::BarRow],
    repair_live: bool,
) -> anyhow::Result<u64> {
    let live = live_bars(pool, instrument_id, source, page)
        .await
        .with_context(|| format!("reading live bars of {instrument_id}"))?;
    let differing = tally.add(page, &live);
    for &minute in &differing {
        let (stored, folded) = stored_prints(pool, instrument_id, source, minute)
            .await
            .with_context(|| format!("reading stored prints of {instrument_id}"))?;
        tally.attribute(stored, folded);
    }
    // Only after the attribution, which reads the emitted count the
    // replacement clears.
    if !repair_live || differing.is_empty() {
        return Ok(0);
    }
    replace_live_bars(pool, instrument_id, source, page, &differing)
        .await
        .with_context(|| format!("replacing live bars of {instrument_id}"))
}

/// Take [`RUN_LOCK_KEY`] on a connection detached from the pool (so holding
/// it never starves the inserts), waiting while another run holds it. The
/// lock goes when that connection closes: dropped at the end of main, or the
/// process exiting.
async fn hold_run_lock(pool: &sqlx::PgPool) -> Result<sqlx::PgConnection, sqlx::Error> {
    let mut conn = pool.acquire().await?.detach();
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(RUN_LOCK_KEY)
        .fetch_one(&mut conn)
        .await?;
    if !got {
        tracing::info!("backfill: another run holds the backfill lock; waiting for it to finish");
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(RUN_LOCK_KEY)
            .execute(&mut conn)
            .await?;
    }
    Ok(conn)
}

#[allow(clippy::too_many_arguments)]
async fn backfill_one(
    http: &reqwest::Client,
    pool: Option<&sqlx::PgPool>,
    key_id: &str,
    secret: &str,
    instrument_id: &str,
    venue_symbol: &str,
    feed: &Feed,
    from: chrono::DateTime<chrono::Utc>,
    to: chrono::DateTime<chrono::Utc>,
    repair_live: bool,
) -> anyhow::Result<u64> {
    let mut page_token: Option<String> = None;
    let mut written = 0u64;
    let mut pages = 0u32;
    // F-25: SIP equities are compared with the live bars already stored.
    let compare = feed.feed_param == Some("sip");
    let mut tally = compare::Tally::default();
    // F-36: and, with --repair-live, a differing one is replaced with REST's.
    let mut replaced = 0u64;

    loop {
        let mut req = http
            .get(feed.url)
            .header("APCA-API-KEY-ID", key_id)
            .header("APCA-API-SECRET-KEY", secret)
            .query(&[
                ("symbols", venue_symbol),
                ("timeframe", "1Min"),
                ("start", &from.to_rfc3339()),
                ("end", &to.to_rfc3339()),
                ("limit", &PAGE_LIMIT.to_string()),
            ]);
        if let Some(feed_param) = feed.feed_param {
            req = req.query(&[("feed", feed_param)]);
        }
        if let Some(token) = &page_token {
            req = req.query(&[("page_token", token)]);
        }

        let response = req.send().await.context("alpaca bars request failed")?;
        let status = response.status();
        let body = response.text().await.context("reading alpaca bars body")?;
        if !status.is_success() {
            // The body can carry the vendor's reason; the credentials are in
            // headers, never in the URL, so this is safe to surface.
            bail!("alpaca bars returned {status}: {body}");
        }

        let page = bars::decode_page(&body, venue_symbol)
            .with_context(|| format!("decoding bars page {pages} for {venue_symbol}"))?;
        pages += 1;

        if let Some(pool) = pool {
            if compare {
                replaced += compare_page(
                    pool,
                    &mut tally,
                    instrument_id,
                    feed.source,
                    &page.bars,
                    repair_live,
                )
                .await?;
            }
            written += insert_bars(pool, instrument_id, feed.source, &page.bars).await?;
        } else {
            written += page.bars.len() as u64;
        }

        tracing::info!(
            instrument_id = %instrument_id,
            page = pages,
            bars_in_page = page.bars.len(),
            running_total = written,
            "backfill: page"
        );

        match page.next_page_token {
            Some(token) => {
                page_token = Some(token);
                tokio::time::sleep(PAGE_PAUSE).await;
            }
            None => break,
        }
    }
    if compare && pool.is_some() {
        tracing::info!(
            instrument_id = %instrument_id,
            compared = tally.compared,
            matched = tally.matched,
            differed = tally.differed,
            rest_only = tally.rest_only,
            live_only = tally.live_only,
            short = tally.short,
            long = tally.long,
            price_only = tally.price_only,
            mixed = tally.mixed,
            stored_beyond_bar = tally.stored_beyond_bar,
            stored_as_bar = tally.stored_as_bar,
            stored_below_bar = tally.stored_below_bar,
            minutes = ?tally.minutes_utc(),
            examples = ?tally.examples,
            replaced,
            "backfill: live bars vs Alpaca REST bars (F-25)"
        );
    }
    Ok(written)
}

/// Upsert bars for one instrument. Returns rows actually inserted — which is
/// NOT the number supplied, because `ON CONFLICT DO NOTHING` skips minutes
/// already present. The difference is the point: it is what makes a re-run,
/// or an overlap with the live feed, a no-op instead of a conflict.
async fn insert_bars(
    pool: &sqlx::PgPool,
    instrument_id: &str,
    source: i16,
    rows: &[bars::BarRow],
) -> anyhow::Result<u64> {
    use sqlx::{Postgres, QueryBuilder};

    let mut written = 0u64;
    for chunk in rows.chunks(INSERT_CHUNK) {
        let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
            "INSERT INTO md_bars_1m \
             (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) ",
        );
        qb.push_values(chunk, |mut b, r| {
            let secs = r.ts_open_ns.div_euclid(1_000_000_000);
            let nsecs = r.ts_open_ns.rem_euclid(1_000_000_000) as u32;
            let ts = chrono::DateTime::from_timestamp(secs, nsecs).expect("bar ts in range");
            b.push_bind(ts)
                .push_bind(instrument_id)
                .push_bind(SPAN_1M)
                .push_bind(source)
                .push_bind(r.ts_open_ns)
                .push_bind(r.open)
                .push_bind(r.high)
                .push_bind(r.low)
                .push_bind(r.close)
                .push_bind(r.volume)
                .push_bind(r.trade_count);
        });
        qb.push(" ON CONFLICT DO NOTHING");
        written += qb.build().execute(pool).await?.rows_affected();
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, TimeZone, Utc};
    use clap::Parser;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn equities_selects_every_registry_equity_and_no_crypto() {
        let registry = contracts::registry::Registry::load_default().unwrap();
        let picked = selected_instruments(&registry, &[], true, false);
        let want: Vec<String> = registry
            .iter()
            .filter(|i| matches!(i.asset_class, contracts::registry::AssetClass::UsEquity))
            .map(|i| i.id.clone())
            .collect();
        assert!(!want.is_empty());
        assert_eq!(picked, want);
        assert!(picked.iter().all(|id| id.ends_with(".US")), "{picked:?}");
    }

    #[test]
    fn crypto_selects_every_registry_pair_after_the_equities() {
        let registry = contracts::registry::Registry::load_default().unwrap();
        let crypto = selected_instruments(&registry, &[], false, true);
        assert!(!crypto.is_empty());
        assert!(crypto.iter().all(|id| id.ends_with(".X")), "{crypto:?}");
        let both = selected_instruments(&registry, &[], true, true);
        let equities = selected_instruments(&registry, &[], true, false);
        assert_eq!(both, [equities, crypto].concat());
    }

    #[test]
    fn named_instruments_come_first_and_are_not_repeated() {
        let registry = contracts::registry::Registry::load_default().unwrap();
        let named = vec!["BTC-USD.X".to_string(), "SOXL.US".to_string()];
        let picked = selected_instruments(&registry, &named, true, false);
        assert_eq!(&picked[..2], &named[..]);
        assert_eq!(picked.iter().filter(|id| *id == "SOXL.US").count(), 1);
        // Without --equities, exactly what was named.
        assert_eq!(selected_instruments(&registry, &named, false, false), named);
    }

    #[test]
    fn resume_starts_a_day_before_the_newest_minute_and_never_before_the_window() {
        let from = at("2023-10-09T00:00:00Z");
        assert_eq!(
            resume_start(from, None),
            from,
            "nothing stored: the whole window"
        );
        // History loaded from the window's first session (a Monday, 08:00Z).
        let oldest = at("2023-10-09T08:00:00Z");
        assert_eq!(
            resume_start(from, Some((oldest, at("2026-10-08T23:59:00Z")))),
            at("2026-10-07T23:59:00Z")
        );
        // Newest stored within a day of the window's start: clamped to it.
        assert_eq!(
            resume_start(from, Some((oldest, at("2023-10-09T06:00:00Z")))),
            from
        );
    }

    #[test]
    fn a_stored_range_that_does_not_reach_the_window_start_is_not_progress() {
        // A live writer under the same source (local SIP feed, live crypto)
        // leaves recent minutes but no history: the whole window is fetched.
        let from = at("2023-10-10T00:40:00Z");
        let recent = Some((at("2026-08-01T13:30:00Z"), at("2026-10-08T23:59:00Z")));
        assert_eq!(resume_start(from, recent), from);
        // A window opening on a long weekend still counts as covered when the
        // first stored minute is the next session's (within the slack).
        let friday_night = at("2023-12-22T23:00:00Z");
        let tuesday = at("2023-12-26T09:00:00Z");
        let newest = at("2026-10-08T23:59:00Z");
        assert_eq!(
            resume_start(friday_night, Some((tuesday, newest))),
            at("2026-10-07T23:59:00Z")
        );
    }

    #[test]
    fn sip_ends_clear_of_the_recent_data_embargo_and_crypto_does_not() {
        let now = Utc.with_ymd_and_hms(2026, 10, 9, 0, 40, 0).unwrap();
        let sip = feed_for(&contracts::registry::AssetClass::UsEquity);
        let crypto = feed_for(&contracts::registry::AssetClass::Crypto);
        assert_eq!(window_end(&sip, now, now), at("2026-10-09T00:24:00Z"));
        assert_eq!(window_end(&crypto, now, now), now);
        // An explicit --to already clear of the embargo is kept.
        let earlier = at("2026-10-01T00:00:00Z");
        assert_eq!(window_end(&sip, earlier, now), earlier);
    }

    #[test]
    fn equities_alone_parses_and_neither_selector_is_an_error() {
        let cli = Cli::try_parse_from(["backfill", "--equities", "--resume", "--days", "1095"])
            .expect("--equities needs no --instrument");
        assert!(cli.equities && cli.resume && cli.instruments.is_empty());
        assert_eq!(cli.days, 1095);
        assert!(Cli::try_parse_from(["backfill"]).is_err());
        assert!(Cli::try_parse_from(["backfill", "--instrument", "AAPL.US"]).is_ok());
        let cli = Cli::try_parse_from(["backfill", "--crypto"]).expect("--crypto alone parses");
        assert!(cli.crypto && !cli.equities);
    }

    /// The gap-stats CronJob's own arguments parse, and they repair live
    /// bars (`F-36`). A plain run only reports.
    #[test]
    fn the_cronjob_args_parse_and_repair_live_bars() {
        let manifest = include_str!("../../../deploy/k8s/base/jobs.yaml");
        let line = manifest
            .lines()
            .skip_while(|l| !l.contains("/usr/local/bin/backfill"))
            .find(|l| l.trim_start().starts_with("args:"))
            .expect("the backfill container's args");
        let args: Vec<String> =
            serde_json::from_str(line.trim_start().trim_start_matches("args:").trim())
                .expect("args are a JSON list");
        let cli = Cli::try_parse_from(std::iter::once("backfill".to_string()).chain(args))
            .expect("the CronJob's args parse");
        assert!(cli.equities && cli.crypto && cli.resume && cli.repair_live);
        let plain = Cli::try_parse_from(["backfill", "--equities"]).expect("parses");
        assert!(!plain.repair_live, "repairing is opt-in");
    }

    /// The history-loader CronJob's own arguments parse as the loader with a
    /// stale bound longer than its Job's deadline (#257).
    #[test]
    fn the_history_loader_args_parse_as_the_loader() {
        let manifest = include_str!("../../../deploy/k8s/base/jobs.yaml");
        let job = manifest
            .split("\n---\n")
            .find(|doc| doc.contains("name: history-loader"))
            .expect("the history-loader CronJob");
        let args_line = job
            .lines()
            .find(|l| l.trim_start().starts_with("args:"))
            .expect("its args");
        let args: Vec<String> =
            serde_json::from_str(args_line.trim_start().trim_start_matches("args:").trim())
                .expect("args are a JSON list");
        let cli = Cli::try_parse_from(std::iter::once("backfill".to_string()).chain(args))
            .expect("the loader's args parse");
        assert!(cli.load_followed && cli.resume && !cli.equities && !cli.crypto);
        assert_eq!(cli.days, 1095);
        let deadline: u64 = job
            .lines()
            .find_map(|l| l.trim().strip_prefix("activeDeadlineSeconds:"))
            .expect("a deadline")
            .trim()
            .parse()
            .unwrap();
        assert!(
            cli.stale_after_secs > deadline,
            "a live run's claim must not be taken again: {} <= {deadline}",
            cli.stale_after_secs
        );
    }

    /// The loader picks its own equities: it takes no other selector, and it
    /// writes, so it never runs dry.
    #[test]
    fn the_loader_takes_no_other_selector() {
        assert!(Cli::try_parse_from(["backfill", "--load-followed"]).is_ok());
        for other in [
            &["--equities"][..],
            &["--crypto"],
            &["--instrument", "AAPL.US"],
            &["--dry-run"],
        ] {
            let args = ["backfill", "--load-followed"].iter().chain(other.iter());
            assert!(Cli::try_parse_from(args).is_err(), "{other:?}");
        }
    }

    /// A pool on `TIMESCALE_TEST_URL` with the consolidator's own migrations
    /// applied: the schema this tool writes into. The real migrations, never
    /// a minimal stand-in: CI runs these tests beside the consolidator's in
    /// one database, and a stand-in table made first would make its
    /// migrations fail.
    async fn migrated_pool() -> sqlx::PgPool {
        let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
        let pool = sqlx::PgPool::connect(&url).await.expect("connect");
        sqlx::migrate!("../../services/consolidator/migrations")
            .run(&pool)
            .await
            .expect("consolidator migrations");
        pool
    }

    /// The per-minute attribution query (`F-25`) against a real database:
    /// md_trades counted as a stored bar counts them, inside the minute only,
    /// against the live bar's emitted count.
    #[tokio::test]
    #[ignore = "requires TIMESCALE_TEST_URL to a running Postgres/TimescaleDB"]
    async fn stored_prints_counts_a_minute_as_a_bar_counts_it() {
        let pool = migrated_pool().await;
        let id = format!("ZZSTORED{}.US", std::process::id());
        let minute = at("2026-10-14T16:32:00Z");
        let ns = |t: DateTime<Utc>| t.timestamp_nanos_opt().unwrap();
        // (offset s, seq, source, replaces_seq, amended_kind, bar_volume)
        type Print = (i64, i64, i16, Option<i64>, Option<i16>, Option<bool>);
        let prints: [Print; 9] = [
            (1, 1, SOURCE_ALPACA_SIP, None, None, Some(true)),
            (2, 2, SOURCE_ALPACA_SIP, None, None, Some(true)),
            (59, 3, SOURCE_ALPACA_SIP, None, None, Some(true)),
            // Amended later: still a print the bar was made of.
            (3, 4, SOURCE_ALPACA_SIP, None, Some(2), Some(true)),
            // Stored before migration 0005: counts.
            (4, 5, SOURCE_ALPACA_SIP, None, None, None),
            // Adds no volume (an official close, say): not counted.
            (5, 6, SOURCE_ALPACA_SIP, None, None, Some(false)),
            // A correction's replacement: not delivered.
            (6, 7, SOURCE_ALPACA_SIP, Some(4), None, Some(true)),
            // The next minute, and another source: not this minute's.
            (60, 8, SOURCE_ALPACA_SIP, None, None, Some(true)),
            (7, 9, 9, None, None, Some(true)),
        ];
        for (secs, seq, source, replaces, amended, bar_volume) in prints {
            let ts = minute + chrono::Duration::seconds(secs);
            sqlx::query(
                "INSERT INTO md_trades (ts_event, instrument_id, source, ts_event_ns, \
                 ts_recv_ns, price, size, seq, replaces_seq, amended_kind, bar_volume) \
                 VALUES ($1, $2, $3, $4, $4, 1, 1, $5, $6, $7, $8)",
            )
            .bind(ts)
            .bind(&id)
            .bind(source)
            .bind(ns(ts))
            .bind(rust_decimal::Decimal::from(seq))
            .bind(replaces.map(rust_decimal::Decimal::from))
            .bind(amended)
            .bind(bar_volume)
            .execute(&pool)
            .await
            .expect("insert print");
        }
        // The live bar folded three of them before it closed.
        sqlx::query(
            "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, \
             open, high, low, close, volume, trade_count, emitted_trade_count) \
             VALUES ($1, $2, '1m', $3, $4, 1, 1, 1, 1, 3, 3, 3)",
        )
        .bind(minute)
        .bind(&id)
        .bind(SOURCE_ALPACA_SIP)
        .bind(ns(minute))
        .execute(&pool)
        .await
        .expect("insert bar");

        let got = stored_prints(&pool, &id, SOURCE_ALPACA_SIP, ns(minute)).await;
        assert_eq!(got.unwrap(), (5, 3));
        // A minute with nothing stored reads as zero on both sides.
        let empty = stored_prints(
            &pool,
            &id,
            SOURCE_ALPACA_SIP,
            ns(at("2026-10-14T18:00:00Z")),
        );
        assert_eq!(empty.await.unwrap(), (0, 0));

        for table in ["md_trades", "md_bars_1m"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE instrument_id = $1"))
                .bind(&id)
                .execute(&pool)
                .await
                .unwrap();
        }
    }

    /// `F-36`'s repair against a real database: a page is counted first, then
    /// the one differing live bar becomes REST's and stops being a
    /// consolidator bar; a matching live bar and a backfill-written bar are
    /// left alone, and a second night changes nothing.
    #[tokio::test]
    #[ignore = "requires TIMESCALE_TEST_URL to a running Postgres/TimescaleDB"]
    async fn repair_live_replaces_only_a_differing_live_bar_once() {
        let pool = migrated_pool().await;
        let id = format!("ZZREPAIR{}.US", std::process::id());
        let ns = |t: DateTime<Utc>| t.timestamp_nanos_opt().unwrap();
        let short = at("2026-10-15T19:59:00Z");
        let same = at("2026-10-15T20:00:00Z");
        let filed = at("2026-10-15T20:01:00Z");
        let d = |v: &str| v.parse::<rust_decimal::Decimal>().unwrap();
        let row =
            |t: DateTime<Utc>, o: &str, h: &str, l: &str, c: &str, v: &str, n: i64| bars::BarRow {
                ts_open_ns: ns(t),
                open: d(o),
                high: d(h),
                low: d(l),
                close: d(c),
                volume: d(v),
                trade_count: n,
            };
        // (minute, bar, emitted_trade_count): two live bars, then one this
        // tool wrote on an earlier night.
        let stored = [
            (
                short,
                row(short, "43.80", "43.95", "43.70", "43.90", "467777", 1823),
                Some(1823),
            ),
            (
                same,
                row(same, "43.90", "43.90", "43.85", "43.88", "27276", 216),
                Some(216),
            ),
            (
                filed,
                row(filed, "43.88", "43.88", "43.88", "43.88", "100", 1),
                None,
            ),
        ];
        for (t, b, emitted) in &stored {
            sqlx::query(
                "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, \
                 open, high, low, close, volume, trade_count, emitted_trade_count) \
                 VALUES ($1, $2, '1m', $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            )
            .bind(t)
            .bind(&id)
            .bind(SOURCE_ALPACA_SIP)
            .bind(b.ts_open_ns)
            .bind(b.open)
            .bind(b.high)
            .bind(b.low)
            .bind(b.close)
            .bind(b.volume)
            .bind(b.trade_count)
            .bind(emitted)
            .execute(&pool)
            .await
            .expect("insert bar");
        }
        // The short minute's 1,823 folded prints are all stored, 30 ms apart:
        // the rest never arrived.
        sqlx::query(
            "INSERT INTO md_trades (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, \
             price, size, seq, bar_volume) \
             SELECT $1 + g * interval '30 milliseconds', $2, $3, $4 + g * 30000000::bigint, \
                    $4 + g * 30000000::bigint, 1, 1, g, TRUE \
             FROM generate_series(1, 1823) AS g",
        )
        .bind(short)
        .bind(&id)
        .bind(SOURCE_ALPACA_SIP)
        .bind(ns(short))
        .execute(&pool)
        .await
        .expect("insert prints");
        let rest = [
            row(short, "43.80", "43.99", "43.70", "43.95", "608626", 2305),
            stored[1].1.clone(),
            row(filed, "43.88", "43.89", "43.88", "43.89", "250", 2),
        ];
        let read = |t: DateTime<Utc>| {
            let pool = pool.clone();
            let id = id.clone();
            async move {
                let got: (
                    rust_decimal::Decimal,
                    rust_decimal::Decimal,
                    i64,
                    Option<i64>,
                ) = sqlx::query_as(
                    "SELECT close, volume, trade_count, emitted_trade_count FROM md_bars_1m \
                         WHERE instrument_id = $1 AND source = $2 AND ts_open = $3",
                )
                .bind(&id)
                .bind(SOURCE_ALPACA_SIP)
                .bind(t)
                .fetch_one(&pool)
                .await
                .expect("read bar");
                got
            }
        };

        // Without the flag: counted, nothing written.
        let mut tally = compare::Tally::default();
        let replaced = compare_page(&pool, &mut tally, &id, SOURCE_ALPACA_SIP, &rest, false);
        assert_eq!(replaced.await.unwrap(), 0);
        assert_eq!(
            (
                tally.compared,
                tally.matched,
                tally.short,
                tally.rest_only,
                tally.stored_as_bar
            ),
            (2, 1, 1, 1, 1)
        );
        assert_eq!(
            read(short).await,
            (d("43.90"), d("467777"), 1823, Some(1823))
        );

        // With it: the attribution still reads the live fold (stored as
        // bar), and only the short live bar becomes REST's.
        let mut tally = compare::Tally::default();
        let replaced = compare_page(&pool, &mut tally, &id, SOURCE_ALPACA_SIP, &rest, true);
        assert_eq!(replaced.await.unwrap(), 1);
        assert_eq!((tally.differed, tally.stored_as_bar), (1, 1));
        assert_eq!(read(short).await, (d("43.95"), d("608626"), 2305, None));
        assert_eq!(read(same).await, (d("43.88"), d("27276"), 216, Some(216)));
        assert_eq!(read(filed).await, (d("43.88"), d("100"), 1, None));

        // The next night: the repaired bar is no longer live, so nothing
        // differs and nothing is written.
        let mut tally = compare::Tally::default();
        let replaced = compare_page(&pool, &mut tally, &id, SOURCE_ALPACA_SIP, &rest, true);
        assert_eq!(replaced.await.unwrap(), 0);
        assert_eq!((tally.compared, tally.matched, tally.rest_only), (1, 1, 2));

        // Named directly, a bar that is not the consolidator's is not touched.
        let named = [ns(filed), ns(short)];
        let direct = replace_live_bars(&pool, &id, SOURCE_ALPACA_SIP, &rest, &named);
        assert_eq!(direct.await.unwrap(), 0);
        assert_eq!(read(filed).await, (d("43.88"), d("100"), 1, None));

        for table in ["md_trades", "md_bars_1m"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE instrument_id = $1"))
                .bind(&id)
                .execute(&pool)
                .await
                .unwrap();
        }
    }

    /// The resume query and the run lock against a real database. The range
    /// is the asked source's only, bounded by the window on both sides.
    #[tokio::test]
    #[ignore = "requires TIMESCALE_TEST_URL to a running Postgres/TimescaleDB"]
    async fn stored_range_reads_only_its_own_source_inside_the_window() {
        let pool = migrated_pool().await;
        let id = format!("ZZRESUME{}.US", std::process::id());
        let row = |ts: &str| bars::BarRow {
            ts_open_ns: at(ts).timestamp_nanos_opt().unwrap(),
            open: 1.into(),
            high: 1.into(),
            low: 1.into(),
            close: 1.into(),
            volume: 1.into(),
            trade_count: 1,
        };
        insert_bars(
            &pool,
            &id,
            SOURCE_ALPACA_SIP,
            &[row("2026-10-06T13:30:00Z"), row("2026-10-07T19:59:00Z")],
        )
        .await
        .unwrap();
        // A newer minute under another source (live IEX, 9) must not count.
        insert_bars(&pool, &id, 9, &[row("2026-10-08T19:59:00Z")])
            .await
            .unwrap();
        // Nor a newer LIVE minute under the same source (F-25): the
        // consolidator's bars carry emitted_trade_count.
        sqlx::query(
            "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, \
             open, high, low, close, volume, trade_count, emitted_trade_count) \
             VALUES ($1, $2, '1m', $3, $4, 1, 1, 1, 1, 1, 1, 1)",
        )
        .bind(at("2026-10-08T14:00:00Z"))
        .bind(&id)
        .bind(SOURCE_ALPACA_SIP)
        .bind(at("2026-10-08T14:00:00Z").timestamp_nanos_opt().unwrap())
        .execute(&pool)
        .await
        .unwrap();

        let from = at("2023-10-09T00:00:00Z");
        let end = at("2026-10-09T00:00:00Z");
        let range = stored_range(&pool, &id, SOURCE_ALPACA_SIP, from, end)
            .await
            .unwrap();
        assert_eq!(
            range,
            Some((at("2026-10-06T13:30:00Z"), at("2026-10-07T19:59:00Z")))
        );
        // Recent rows with no history behind them are not progress.
        assert_eq!(resume_start(from, range), from);
        // F-25: the comparison reads only the consolidator's bars over a
        // page's span: the live SIP minute, not the backfilled ones beside it.
        let page = [row("2026-10-07T19:59:00Z"), row("2026-10-08T14:00:00Z")];
        let live = live_bars(&pool, &id, SOURCE_ALPACA_SIP, &page)
            .await
            .unwrap();
        assert_eq!(
            live.iter().map(|b| b.ts_open_ns).collect::<Vec<_>>(),
            [at("2026-10-08T14:00:00Z").timestamp_nanos_opt().unwrap()]
        );
        // Outside the window, on either side, reads as nothing stored.
        let later = at("2026-10-08T00:00:00Z");
        let none = stored_range(&pool, &id, SOURCE_ALPACA_SIP, later, end).await;
        assert_eq!(none.unwrap(), None);
        let earlier_end = at("2026-10-01T00:00:00Z");
        let none = stored_range(&pool, &id, SOURCE_ALPACA_SIP, from, earlier_end).await;
        assert_eq!(none.unwrap(), None);
        let none = stored_range(&pool, "ZZNONE.US", SOURCE_ALPACA_SIP, from, end).await;
        assert_eq!(none.unwrap(), None);

        // The run lock: held by one run, refused to a second until released.
        let held = hold_run_lock(&pool).await.unwrap();
        let mut other = pool.acquire().await.unwrap();
        let try_lock = "SELECT pg_try_advisory_lock($1)";
        let got: bool = sqlx::query_scalar(try_lock)
            .bind(RUN_LOCK_KEY)
            .fetch_one(&mut *other)
            .await
            .unwrap();
        assert!(
            !got,
            "a second run must wait while the first holds the lock"
        );
        drop(held);
        // The server notices the closed session; poll briefly for the release.
        let mut released = false;
        for _ in 0..50 {
            let got: bool = sqlx::query_scalar(try_lock)
                .bind(RUN_LOCK_KEY)
                .fetch_one(&mut *other)
                .await
                .unwrap();
            if got {
                released = true;
                sqlx::query("SELECT pg_advisory_unlock($1)")
                    .bind(RUN_LOCK_KEY)
                    .execute(&mut *other)
                    .await
                    .unwrap();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            released,
            "closing the holder's connection releases the lock"
        );

        sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
    }
}
