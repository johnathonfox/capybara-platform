//! Build `universe_facts` (#226): one run, then exit. The CronJob in
//! deploy/k8s/base/jobs.yaml runs it each weekday evening after the close.
//!
//! Free sources since F-50 option B (DECISIONS 46); Massive's plan refused
//! the job with 429s from 2026-12-03. Steps, in order:
//! 1. Alpaca's active US equities, narrowed to the scanner's venues.
//! 2. Nasdaq Trader's symbol directory: each symbol's type.
//! 3. Alpaca's daily bars for the universe, in chunks, up to the newest day
//!    that can be final (today after the 20:00 ET extended close, else
//!    yesterday): the 20-session volume baseline and each symbol's close.
//!    The newest session is the run's `as_of`.
//! 4. SEC EDGAR: ticker -> filer, the cover-page share count (else the
//!    weighted basic count) over the last four quarters' frames, and each
//!    filer's SIC code. About 7k paced calls for the SICs, the bulk of the
//!    run (~15 min at the default 125 ms; SEC allows ten a second).
//! 5. Join, then replace the Postgres table and the Redis hash.
//!
//! Nothing is written unless every step got its data. A refusal stops the
//! run, and so do more failed SIC calls than the bound allows. Last night's
//! rows then stay in place, stamped with their own `as_of`, rather than being
//! overwritten by a night of NULLs.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use common::config::{env_or, env_parse};
use context_sources::alpaca::{Alpaca, AlpacaConfig, Feed};
use context_sources::edgar::{self, Edgar, EdgarConfig};
use context_sources::symdir::{SymbolDirectory, SymbolDirectoryConfig};
use context_sources::{AssetListSource, FailureKind, MultiDailyBarSource, SourceError, TextLimits};
use universe_facts::{
    baseline, build, cache, ciks, classes, newest_final_day, store, summarize, universe, Sources,
    ADV_SESSIONS,
};

/// Daily bars asked per symbol: twenty sessions plus room for symbols that
/// missed a few, inside the adapter's calendar window for it.
const BARS_PER_SYMBOL: u32 = ADV_SESSIONS as u32 + 5;

/// Quarters of SEC frames read before the current one: a share count up to
/// about a year old (an annual filer's cover page).
const FRAME_QUARTERS_BACK: usize = 3;

/// How often the SIC loop logs its progress, in calls.
const PROGRESS_EVERY: usize = 1_000;

fn secret(key: &str) -> Result<String> {
    let v = std::env::var(key).unwrap_or_default();
    if v.trim().is_empty() {
        bail!("{key} is not set");
    }
    Ok(v)
}

fn ms(key: &str, default: u64) -> Duration {
    Duration::from_millis(env_parse(key, default))
}

fn refused(e: &SourceError) -> bool {
    e.kind == FailureKind::Refused
}

#[tokio::main]
async fn main() -> Result<()> {
    common::telemetry::init();

    let timeout = Duration::from_secs(env_parse("VENDOR_HTTP_TIMEOUT_SECS", 30));
    // This job reads no free text, but the adapters take limits.
    let text = TextLimits {
        headline_chars: 200,
        summary_chars: 600,
    };
    let alpaca = Alpaca::new(&AlpacaConfig {
        key_id: secret("ALPACA_KEY_ID")?,
        secret_key: secret("ALPACA_SECRET_KEY")?,
        data_base_url: env_or("ALPACA_DATA_REST_URL", "https://data.alpaca.markets"),
        // Paper unless the overlay says otherwise; the asset list is the same
        // on both hosts, and this job only reads it.
        trading_base_url: env_or(
            "ALPACA_TRADING_REST_URL",
            "https://paper-api.alpaca.markets",
        ),
        feed: Feed::Sip,
        min_interval: ms("ALPACA_MIN_INTERVAL_MS", 300),
        timeout,
        connect_timeout: Duration::from_secs(env_parse("VENDOR_CONNECT_TIMEOUT_SECS", 10)),
        text,
    })
    .context("alpaca client")?;
    // The operator's declared client and contact (SEC fair access). Checked
    // before any call, so a missing one costs nothing.
    let sec = Edgar::new(&EdgarConfig {
        user_agent: secret("SEC_USER_AGENT")?,
        www_base_url: env_or("SEC_WWW_URL", "https://www.sec.gov"),
        data_base_url: env_or("SEC_DATA_URL", "https://data.sec.gov"),
        min_interval: ms("SEC_MIN_INTERVAL_MS", 125),
        timeout,
    })
    .context("sec client")?;
    let symdir = SymbolDirectory::new(&SymbolDirectoryConfig {
        base_url: env_or(
            "SYMBOL_DIRECTORY_URL",
            "https://www.nasdaqtrader.com/dynamic/SymDir",
        ),
        min_interval: ms("SYMBOL_DIRECTORY_MIN_INTERVAL_MS", 1_000),
        timeout,
    })
    .context("symbol directory client")?;
    let max_failure_pct: usize = env_parse("UNIVERSE_FACTS_MAX_DETAIL_FAILURE_PCT", 5);
    let ttl_secs: u64 = env_parse("UNIVERSE_FACTS_REDIS_TTL_SECS", 5 * 24 * 3600);
    let chunk: usize = env_parse("UNIVERSE_FACTS_BARS_CHUNK", 200usize).max(1);

    // 1. The universe.
    let assets = alpaca.assets().await.context("alpaca assets")?;
    let universe = universe(&assets);
    if universe.is_empty() {
        bail!(
            "alpaca listed {} assets but none on the scanner's venues",
            assets.len()
        );
    }
    tracing::info!(
        listed = assets.len(),
        universe = universe.len(),
        "universe read"
    );

    // 2. Types.
    let listings = symdir.listings().await.context("symbol directory")?;
    let classes = classes(&universe, &listings);
    let untyped: Vec<&str> = universe
        .iter()
        .map(|a| a.symbol.as_str())
        .filter(|s| !classes.contains_key(*s))
        .collect();
    tracing::info!(
        listings = listings.len(),
        typed = classes.len(),
        untyped = untyped.len(),
        sample = %untyped.iter().take(20).copied().collect::<Vec<_>>().join(" "),
        "symbol directory read; a symbol it does not list gets no type"
    );

    // 3. The volume baseline and closes, and the run's session.
    let now = Utc::now();
    let phase =
        common::session::us_session_phase(now.timestamp_nanos_opt().context("clock out of range")?);
    let until = newest_final_day(
        now.with_timezone(&chrono_tz::America::New_York)
            .date_naive(),
        phase,
    );
    let symbols: Vec<String> = universe.iter().map(|a| a.symbol.clone()).collect();
    let mut bars = BTreeMap::new();
    for (i, part) in symbols.chunks(chunk).enumerate() {
        let got = match alpaca.daily_bars_many(part, BARS_PER_SYMBOL, until).await {
            Ok(b) => b,
            Err(e) if refused(&e) => bail!("alpaca refused daily bars ({e})"),
            Err(e) => {
                tracing::warn!(chunk = i, error = %e, "daily bars failed; retrying once");
                alpaca
                    .daily_bars_many(part, BARS_PER_SYMBOL, until)
                    .await
                    .with_context(|| format!("alpaca daily bars, chunk {i} ({})", part[0]))?
            }
        };
        bars.extend(got);
    }
    let (volume, closes) = baseline(&bars);
    let Some(&as_of) = volume.sessions().first() else {
        bail!("alpaca returned no daily bars up to {until}");
    };
    if volume.sessions().len() < ADV_SESSIONS {
        tracing::warn!(
            found = volume.sessions().len(),
            "fewer than {ADV_SESSIONS} sessions found; adv20 is NULL for every symbol"
        );
    }
    tracing::info!(
        %as_of,
        oldest = %volume.sessions().last().copied().unwrap_or(as_of),
        sessions = volume.sessions().len(),
        with_bars = bars.len(),
        with_close = closes.len(),
        "volume baseline read"
    );

    // 4. SEC: filers, share counts, SICs.
    let tickers = sec.company_tickers().await.context("sec company tickers")?;
    let ciks = ciks(&universe, &tickers);
    tracing::info!(
        sec_tickers = tickers.len(),
        matched = ciks.len(),
        "sec ticker map read; a symbol SEC does not map gets no cap and no SIC"
    );
    let mut cover = Vec::new();
    let mut weighted = Vec::new();
    for q in edgar::quarters_back(as_of, FRAME_QUARTERS_BACK) {
        let instant = format!("{q}I");
        match sec
            .frame("dei", "EntityCommonStockSharesOutstanding", &instant)
            .await
            .with_context(|| format!("sec frame dei {instant}"))?
        {
            Some(rows) => {
                tracing::info!(period = %instant, rows = rows.len(), "cover-page share frame");
                cover.push(rows);
            }
            None => tracing::info!(period = %instant, "no cover-page frame yet"),
        }
        match sec
            .frame(
                "us-gaap",
                "WeightedAverageNumberOfSharesOutstandingBasic",
                &q,
            )
            .await
            .with_context(|| format!("sec frame us-gaap {q}"))?
        {
            Some(rows) => {
                tracing::info!(period = %q, rows = rows.len(), "weighted share frame");
                weighted.push(rows);
            }
            None => tracing::info!(period = %q, "no weighted frame yet"),
        }
    }
    if cover.is_empty() {
        bail!(
            "sec served no cover-page share frame in the last {} quarters",
            FRAME_QUARTERS_BACK + 1
        );
    }
    let cover = edgar::newest_per_cik(&cover);
    let weighted = edgar::newest_per_cik(&weighted);
    let mut shares: HashMap<u64, u64> = weighted.into_iter().map(|(c, v)| (c, v.shares)).collect();
    let from_weighted = shares.len();
    shares.extend(cover.into_iter().map(|(c, v)| (c, v.shares)));

    let mut filers: Vec<u64> = ciks.values().copied().collect();
    filers.sort_unstable();
    filers.dedup();
    let mut sics = HashMap::with_capacity(filers.len());
    let mut failed: Vec<String> = Vec::new();
    for (i, cik) in filers.iter().enumerate() {
        match sec.sic(*cik).await {
            Ok(Some(sic)) => {
                sics.insert(*cik, sic);
            }
            Ok(None) => {}
            Err(e) if refused(&e) => bail!("sec refused submissions ({e}); check SEC_USER_AGENT"),
            Err(e) => failed.push(format!("{cik}: {e}")),
        }
        if (i + 1) % PROGRESS_EVERY == 0 {
            tracing::info!(
                done = i + 1,
                of = filers.len(),
                failed = failed.len(),
                "sics"
            );
        }
    }
    let max_failed = filers.len() * max_failure_pct / 100;
    if failed.len() > max_failed {
        bail!(
            "{} of {} SIC calls failed (bound {max_failed}); first: {}",
            failed.len(),
            filers.len(),
            failed
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    tracing::info!(
        filers = filers.len(),
        with_sic = sics.len(),
        failed = failed.len(),
        share_counts = shares.len(),
        weighted_counts = from_weighted,
        first_failures = %failed.iter().take(5).cloned().collect::<Vec<_>>().join("; "),
        "sec read"
    );

    // 5. Join and write.
    let src = Sources {
        classes,
        ciks,
        shares,
        sics,
        closes,
        volume,
    };
    let facts = build(&universe, &src);
    let summary = summarize(&facts);
    tracing::info!(
        %as_of,
        rows = summary.rows,
        typed = summary.typed,
        with_cap = summary.with_cap,
        with_shares = summary.with_shares,
        with_sic = summary.with_sic,
        with_adv20 = summary.with_adv20,
        by_class = %serde_json::to_string(&summary.by_class)?,
        by_tier = %serde_json::to_string(&summary.by_tier)?,
        "facts built"
    );

    let pool = marketdata_store::connect(&marketdata_store::PgConfig::from_env())
        .await
        .context("connect marketdata")?;
    store::replace(&pool, &facts, as_of)
        .await
        .context("replace universe_facts")?;
    let stored = store::read_back(&pool).await.context("read back")?;
    tracing::info!(
        rows = stored.rows,
        min_as_of = ?stored.min_as_of,
        max_as_of = ?stored.max_as_of,
        with_cap = stored.with_cap,
        with_adv20 = stored.with_adv20,
        "universe_facts written"
    );

    let redis_url = env_or("REDIS_URL", "redis://redis:6379");
    let client = redis::Client::open(redis_url.as_str()).context("redis url")?;
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .context("connect redis")?;
    cache::hydrate(&mut conn, &facts, as_of, ttl_secs)
        .await
        .context("hydrate facts:universe")?;
    tracing::info!(
        key = cache::FACTS_KEY,
        fields = facts.len(),
        ttl_secs,
        "redis hash replaced"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_secret_is_refused() {
        std::env::set_var("UNIVERSE_FACTS_TEST_BLANK", "  ");
        assert!(secret("UNIVERSE_FACTS_TEST_BLANK").is_err());
        assert!(secret("UNIVERSE_FACTS_TEST_UNSET_KEY").is_err());
    }
}
