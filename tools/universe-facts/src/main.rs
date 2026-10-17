//! Build `universe_facts` (#226): one run, then exit. The CronJob in
//! deploy/k8s/base/jobs.yaml runs it each weekday evening after the close.
//!
//! Steps, in order:
//! 1. Alpaca's active US equities, narrowed to the scanner's venues.
//! 2. Massive's reference list: every active stock ticker and its type.
//! 3. Massive's grouped daily bars, walking back from the newest day that can
//!    be final (today after the 20:00 ET extended close, else yesterday)
//!    until [`ADV_SESSIONS`] sessions are found. The newest is the run's
//!    `as_of`. A weekday with no bars is a holiday.
//! 4. Massive's ticker details for each universe symbol its list knows: cap,
//!    shares, SIC. About 13k paced calls, the bulk of the run (~1 h at the
//!    default 250 ms).
//! 5. Join, then replace the Postgres table and the Redis hash.
//!
//! Nothing is written unless every step got its data. A key or plan refusal
//! stops the run, and so do more failed detail calls than the bound allows.
//! Last night's rows then stay in place, stamped with their own `as_of`,
//! rather than being overwritten by a night of NULLs.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::{Datelike, Utc, Weekday};
use common::config::{env_or, env_parse};
use context_sources::alpaca::{Alpaca, AlpacaConfig, Feed};
use context_sources::massive::{Massive, MassiveConfig};
use context_sources::{
    AssetListSource, FailureKind, GroupedDailySource, TextLimits, TickerFactsSource,
    TickerListSource,
};
use universe_facts::{
    build, cache, newest_final_day, store, summarize, universe, VolumeBaseline, ADV_SESSIONS,
};

/// Weekdays walked back for the baseline: twenty sessions plus room for the
/// holidays a month can hold. A bound on the walk, not a tuning knob.
const MAX_WEEKDAYS_BACK: usize = ADV_SESSIONS + 10;
// No 30-weekday window holds more than three US equity holidays.
const _: () = assert!(MAX_WEEKDAYS_BACK >= ADV_SESSIONS + 3);

/// How often the detail loop logs its progress, in calls.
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

#[tokio::main]
async fn main() -> Result<()> {
    common::telemetry::init();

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
        timeout: Duration::from_secs(env_parse("VENDOR_HTTP_TIMEOUT_SECS", 30)),
        connect_timeout: Duration::from_secs(env_parse("VENDOR_CONNECT_TIMEOUT_SECS", 10)),
        text,
    })
    .context("alpaca client")?;
    let massive = Massive::new(&MassiveConfig {
        api_key: secret("MASSIVE_API_KEY")?,
        base_url: std::env::var("MASSIVE_BASE_URL").ok(),
        min_interval: ms("MASSIVE_MIN_INTERVAL_MS", 250),
        text,
    })
    .context("massive client")?;
    let max_failure_pct: usize = env_parse("UNIVERSE_FACTS_MAX_DETAIL_FAILURE_PCT", 5);
    let ttl_secs: u64 = env_parse("UNIVERSE_FACTS_REDIS_TTL_SECS", 5 * 24 * 3600);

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
    let types: HashMap<String, _> = massive
        .tickers()
        .await
        .context("massive ticker list")?
        .into_iter()
        .map(|t| (t.symbol.clone(), t))
        .collect();
    let unlisted: Vec<&str> = universe
        .iter()
        .map(|a| a.symbol.as_str())
        .filter(|s| !types.contains_key(*s))
        .collect();
    tracing::info!(
        tickers = types.len(),
        universe_not_in_list = unlisted.len(),
        sample = %unlisted.iter().take(20).copied().collect::<Vec<_>>().join(" "),
        "massive ticker list read; symbols it lacks get no type and no details"
    );

    // 3. The volume baseline, and the run's session.
    let mut volume = VolumeBaseline::default();
    let now = Utc::now();
    let phase =
        common::session::us_session_phase(now.timestamp_nanos_opt().context("clock out of range")?);
    let mut day = newest_final_day(
        now.with_timezone(&chrono_tz::America::New_York)
            .date_naive(),
        phase,
    );
    let mut tried = 0usize;
    while volume.sessions().len() < ADV_SESSIONS && tried < MAX_WEEKDAYS_BACK {
        if !matches!(day.weekday(), Weekday::Sat | Weekday::Sun) {
            tried += 1;
            let bars = massive
                .grouped_daily(day)
                .await
                .with_context(|| format!("massive grouped daily {day}"))?;
            if !bars.is_empty() {
                volume.add_session(day, &bars);
            }
        }
        day = day.pred_opt().context("calendar underflow")?;
    }
    let Some(&as_of) = volume.sessions().first() else {
        bail!("no grouped daily session in the last {MAX_WEEKDAYS_BACK} weekdays");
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
        "volume baseline read"
    );

    // 4. Details for every universe symbol the list knows.
    let wanted: Vec<&str> = universe
        .iter()
        .map(|a| a.symbol.as_str())
        .filter(|s| types.contains_key(*s))
        .collect();
    let mut details = HashMap::with_capacity(wanted.len());
    let mut failed: Vec<String> = Vec::new();
    for (i, symbol) in wanted.iter().enumerate() {
        match massive.ticker_facts(symbol).await {
            Ok(f) => {
                details.insert((*symbol).to_string(), f);
            }
            Err(e) if e.kind == FailureKind::Refused => {
                bail!("massive refused ticker details ({e}); the key or the plan changed");
            }
            Err(e) => failed.push(format!("{symbol}: {e}")),
        }
        if (i + 1) % PROGRESS_EVERY == 0 {
            tracing::info!(
                done = i + 1,
                of = wanted.len(),
                failed = failed.len(),
                "details"
            );
        }
    }
    let max_failed = wanted.len() * max_failure_pct / 100;
    if failed.len() > max_failed {
        bail!(
            "{} of {} detail calls failed (bound {max_failed}); first: {}",
            failed.len(),
            wanted.len(),
            failed
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    let other_market = details
        .values()
        .filter(|d| !universe_facts::describes_listing(d))
        .count();
    tracing::info!(
        fetched = details.len(),
        failed = failed.len(),
        other_market,
        first_failures = %failed.iter().take(5).cloned().collect::<Vec<_>>().join("; "),
        "details read; a record from another market (an OTC line) is not used"
    );

    // 5. Join and write.
    let facts = build(&universe, &types, &details, &volume);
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
