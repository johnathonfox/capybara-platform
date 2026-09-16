//! `backfill` — load historical 1m bars from Alpaca into `md_bars_1m`.
//!
//! A batch job, which is what makes it allowed to talk to a vendor at all:
//! CLAUDE.md permits vendor calls from "feed handlers and batch jobs" only.
//! Bots, agents and the web never reach a vendor, and this does not run in a
//! service — it is invoked by an operator.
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

#[derive(Parser, Debug)]
#[command(
    name = "backfill",
    about = "Load historical 1m bars from Alpaca into md_bars_1m"
)]
struct Cli {
    /// Registry instrument id, e.g. `BTC-USD.X`. Repeatable.
    #[arg(long = "instrument", required = true)]
    instruments: Vec<String>,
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
    for instrument_id in &cli.instruments {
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
        let written = backfill_one(
            &http,
            pool.as_ref(),
            &key_id,
            &secret,
            instrument_id,
            &venue_symbol,
            &feed,
            from,
            to,
        )
        .await?;
        total += written;
        tracing::info!(
            instrument_id = %instrument_id,
            venue_symbol = %venue_symbol,
            source = feed.source,
            bars = written,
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
