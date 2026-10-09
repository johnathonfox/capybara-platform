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

#[derive(Parser, Debug)]
#[command(
    name = "backfill",
    about = "Load historical 1m bars from Alpaca into md_bars_1m"
)]
struct Cli {
    /// Registry instrument id, e.g. `BTC-USD.X`. Repeatable.
    #[arg(long = "instrument", required_unless_present = "equities")]
    instruments: Vec<String>,
    /// Every US equity in the registry, after any `--instrument`s (duplicates
    /// dropped). What the `gap-stats` CronJob passes, so an equity added to
    /// the registry is backfilled without anyone editing a manifest.
    #[arg(long, default_value_t = false)]
    equities: bool,
    /// Start each instrument at the newest minute already stored under its
    /// own source, less [`RESUME_OVERLAP_HOURS`], instead of at the start of
    /// the window (still no earlier than it). A first run, with nothing
    /// stored, fetches the whole window; a run cut short resumes where it
    /// stopped, because pages arrive oldest first; a nightly run fetches about
    /// a day. It never looks for holes INSIDE the stored range: a plain
    /// re-run without `--resume` is what repairs those.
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
    let instruments = selected_instruments(&registry, &cli.instruments, cli.equities);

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
                let newest = newest_stored(pool, instrument_id, feed.source, from)
                    .await
                    .with_context(|| {
                        format!("reading the newest stored minute of {instrument_id}")
                    })?;
                let start = resume_start(from, newest);
                tracing::info!(
                    instrument_id = %instrument_id,
                    newest_stored = ?newest.map(|t| t.to_rfc3339()),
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
/// then (with `--equities`) every registry US equity not already named.
fn selected_instruments(
    registry: &contracts::registry::Registry,
    named: &[String],
    equities: bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let registry_equities = registry
        .iter()
        .filter(|i| matches!(i.asset_class, contracts::registry::AssetClass::UsEquity))
        .map(|i| i.id.clone());
    let extra: Vec<String> = if equities {
        registry_equities.collect()
    } else {
        Vec::new()
    };
    for id in named.iter().cloned().chain(extra) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Where a `--resume` run starts: a day before the newest stored minute, and
/// never before the window. Nothing stored means the whole window.
fn resume_start(
    from: chrono::DateTime<chrono::Utc>,
    newest: Option<chrono::DateTime<chrono::Utc>>,
) -> chrono::DateTime<chrono::Utc> {
    match newest {
        Some(newest) => (newest - chrono::Duration::hours(RESUME_OVERLAP_HOURS)).max(from),
        None => from,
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

/// The newest minute stored for one instrument under one source, within the
/// window. Bounded below by `from` so TimescaleDB only opens the window's
/// chunks. Its own source only: a live IEX minute is not a SIP minute, and
/// must not make a SIP backfill think it is already done.
const Q_NEWEST_STORED: &str = "SELECT max(ts_open) FROM md_bars_1m \
     WHERE instrument_id = $1 AND span = $2 AND source = $3 AND ts_open >= $4";

async fn newest_stored(
    pool: &sqlx::PgPool,
    instrument_id: &str,
    source: i16,
    from: chrono::DateTime<chrono::Utc>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, sqlx::Error> {
    sqlx::query_scalar(Q_NEWEST_STORED)
        .bind(instrument_id)
        .bind(SPAN_1M)
        .bind(source)
        .bind(from)
        .fetch_one(pool)
        .await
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
        let picked = selected_instruments(&registry, &[], true);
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
    fn named_instruments_come_first_and_are_not_repeated() {
        let registry = contracts::registry::Registry::load_default().unwrap();
        let named = vec!["BTC-USD.X".to_string(), "SOXL.US".to_string()];
        let picked = selected_instruments(&registry, &named, true);
        assert_eq!(&picked[..2], &named[..]);
        assert_eq!(picked.iter().filter(|id| *id == "SOXL.US").count(), 1);
        // Without --equities, exactly what was named.
        assert_eq!(selected_instruments(&registry, &named, false), named);
    }

    #[test]
    fn resume_starts_a_day_before_the_newest_minute_and_never_before_the_window() {
        let from = at("2023-10-09T00:00:00Z");
        assert_eq!(
            resume_start(from, None),
            from,
            "nothing stored: the whole window"
        );
        assert_eq!(
            resume_start(from, Some(at("2026-10-08T23:59:00Z"))),
            at("2026-10-07T23:59:00Z")
        );
        // Newest stored within a day of the window's start: clamped to it.
        assert_eq!(resume_start(from, Some(at("2023-10-09T06:00:00Z"))), from);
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
    }

    /// The resume query against a real database: newest minute of the asked
    /// source only, bounded by the window. Creates a minimal `md_bars_1m` when
    /// the database has none (a migrated one keeps its own).
    #[tokio::test]
    #[ignore = "requires TIMESCALE_TEST_URL to a running Postgres/TimescaleDB"]
    async fn newest_stored_reads_only_its_own_source_inside_the_window() {
        let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
        let pool = sqlx::PgPool::connect(&url).await.expect("connect");
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS md_bars_1m (ts_open timestamptz NOT NULL, \
             instrument_id text NOT NULL, span text NOT NULL, source smallint NOT NULL, \
             ts_open_ns bigint NOT NULL, open numeric NOT NULL, high numeric NOT NULL, \
             low numeric NOT NULL, close numeric NOT NULL, volume numeric NOT NULL, \
             trade_count bigint NOT NULL, UNIQUE (ts_open, instrument_id, span, source))",
        )
        .execute(&pool)
        .await
        .expect("create");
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
            &[row("2026-10-07T19:59:00Z")],
        )
        .await
        .unwrap();
        // A newer minute under another source (live IEX, 9) must not count.
        insert_bars(&pool, &id, 9, &[row("2026-10-08T19:59:00Z")])
            .await
            .unwrap();

        let from = at("2023-10-09T00:00:00Z");
        let newest = newest_stored(&pool, &id, SOURCE_ALPACA_SIP, from)
            .await
            .unwrap();
        assert_eq!(newest, Some(at("2026-10-07T19:59:00Z")));
        // Outside the window reads as nothing stored.
        let later = at("2026-10-08T00:00:00Z");
        assert_eq!(
            newest_stored(&pool, &id, SOURCE_ALPACA_SIP, later)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            newest_stored(&pool, "ZZNONE.US", SOURCE_ALPACA_SIP, from)
                .await
                .unwrap(),
            None
        );

        sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
    }
}
