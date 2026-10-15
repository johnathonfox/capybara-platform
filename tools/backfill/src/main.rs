//! `backfill` — load historical 1m bars from Alpaca into `md_bars_1m`.
//!
//! A batch job, which is what makes it allowed to talk to a vendor at all:
//! CLAUDE.md permits vendor calls from "feed handlers and batch jobs" only.
//! Bots, agents and the web never reach a vendor, and this does not run in a
//! service — it is invoked by an operator, or by the `gap-stats` CronJob
//! (`deploy/k8s/base/jobs.yaml`, F-21) as `--equities --resume` before it
//! recomputes the overnight-gap statistics.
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
//! # What it will not do
//!
//! It never updates an existing row (`ON CONFLICT DO NOTHING`). A minute
//! already recorded — by a previous run or by the live consolidator under the
//! same source — is left exactly as it was, so re-running is safe and boring.

mod bars;
mod compare;

use anyhow::{bail, Context};
use clap::Parser;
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
    /// Registry instrument id, e.g. `BTC-USD.X`. Repeatable.
    #[arg(long = "instrument", required_unless_present_any = ["equities", "crypto"])]
    instruments: Vec<String>,
    /// Every US equity in the registry, after any `--instrument`s (duplicates
    /// dropped). What the `gap-stats` CronJob passes, so an equity added to
    /// the registry is backfilled without anyone editing a manifest.
    #[arg(long, default_value_t = false)]
    equities: bool,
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
    let instruments = selected_instruments(&registry, &cli.instruments, cli.equities, cli.crypto);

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

    let mut total = 0u64;
    for instrument_id in &instruments {
        let instrument = registry
            .get(instrument_id)
            .with_context(|| format!("{instrument_id} is not in the instrument registry"))?;
        // Venue symbol mapping happens here and nowhere downstream — the rows
        // we write are keyed by our own instrument id (CLAUDE.md: instrument
        // ids come only from the registry).
        let venue_symbol = instrument
            .venues
            .get("alpaca")
            .map(|v| v.symbol.clone())
            .with_context(|| format!("{instrument_id} has no alpaca venue symbol"))?;

        let feed = feed_for(&instrument.asset_class);
        let end = window_end(&feed, to, now);
        let start = match (&pool, cli.resume) {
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
            continue;
        }
        let written = backfill_one(
            &http,
            pool.as_ref(),
            &key_id,
            &secret,
            instrument_id,
            &venue_symbol,
            &feed,
            start,
            end,
        )
        .await?;
        total += written;
        tracing::info!(
            instrument_id = %instrument_id,
            venue_symbol = %venue_symbol,
            source = feed.source,
            bars = written,
            start = %start.to_rfc3339(),
            end = %end.to_rfc3339(),
            "backfill: instrument complete"
        );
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
) -> anyhow::Result<u64> {
    let mut page_token: Option<String> = None;
    let mut written = 0u64;
    let mut pages = 0u32;
    // F-25: SIP equities are compared with the live bars already stored.
    let compare = feed.feed_param == Some("sip");
    let mut tally = compare::Tally::default();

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
                let live = live_bars(pool, instrument_id, feed.source, &page.bars)
                    .await
                    .with_context(|| format!("reading live bars of {instrument_id}"))?;
                for minute in tally.add(&page.bars, &live) {
                    let (stored, folded) = stored_prints(pool, instrument_id, feed.source, minute)
                        .await
                        .with_context(|| format!("reading stored prints of {instrument_id}"))?;
                    tally.attribute(stored, folded);
                }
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
