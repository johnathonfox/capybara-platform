//! The context loop: claim ideas core-api queued (from a scan or an operator's
//! "Analyze symbol"), gather what a committee should see, and store it back
//! through core-api with the typed facts its gate reads.
//!
//! Gathering is split from building: `gather` makes the vendor calls and
//! keeps each outcome (data or error); `build` is pure and decides what the
//! context is, which facts it carries and whether the idea fails instead.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{json, Map, Value};

use context_sources::{
    AssetInfo, AssetSource, CompanyProfile, DailyBar, DailyBarSource, EarningsEvent,
    EarningsSource, FailureKind, MacroObservation, MacroSource, NewsItem, NewsSource,
    ProfileSource, Snapshot, SnapshotSource, SourceError, SourceResult,
};

use crate::config::{ContextConfig, ScanConfig};
use crate::core_api::{ContextPut, Facts};
use crate::filters::trading_days_until;
use crate::screener;

/// Everything gathered for one symbol, each part kept as data or error.
pub struct Gathered {
    pub symbol: String,
    pub today: NaiveDate,
    pub snapshot: SourceResult<Option<Snapshot>>,
    pub bars: SourceResult<Vec<DailyBar>>,
    pub asset: SourceResult<AssetInfo>,
    pub earnings: SourceResult<Vec<EarningsEvent>>,
    pub news: SourceResult<Vec<NewsItem>>,
    pub profile: SourceResult<CompanyProfile>,
}

/// Why an idea gets no context. `retryable` maps to core-api's fail route.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub reason: String,
    pub retryable: bool,
}

/// The fewest bars that give an ATR(14): the gate's noise check needs it.
const MIN_BARS_FOR_ATR: usize = 15;

#[allow(clippy::too_many_arguments)]
pub async fn gather(
    symbol: &str,
    today: NaiveDate,
    now: DateTime<Utc>,
    snap: &impl SnapshotSource,
    bars: &impl DailyBarSource,
    assets: &impl AssetSource,
    earnings: &impl EarningsSource,
    news: &impl NewsSource,
    profile: &impl ProfileSource,
    scan: &ScanConfig,
    ctx: &ContextConfig,
) -> Gathered {
    let syms = [symbol.to_string()];
    Gathered {
        symbol: symbol.to_string(),
        today,
        snapshot: snap.snapshots(&syms).await.map(|v| v.into_iter().next()),
        bars: bars.daily_bars(symbol, scan.bars_lookback).await,
        asset: assets.asset(symbol).await,
        earnings: earnings
            .earnings(today, today + Duration::days(scan.earnings_lookahead_days))
            .await,
        news: news
            .news(
                symbol,
                now - Duration::days(scan.news_days_back),
                ctx.news_limit,
            )
            .await,
        profile: profile.profile(symbol).await,
    }
}

fn status<T>(r: &SourceResult<T>) -> Value {
    match r {
        Ok(_) => json!("ok"),
        Err(e) => serde_json::to_value(e).unwrap_or(Value::Null),
    }
}

/// The symbol's next earnings event on or after `today`, if the calendar has
/// one.
pub fn next_earnings<'a>(
    events: &'a [EarningsEvent],
    symbol: &str,
    today: NaiveDate,
) -> Option<&'a EarningsEvent> {
    events
        .iter()
        .filter(|e| e.symbol == symbol && e.date >= today)
        .min_by_key(|e| e.date)
}

pub fn build(g: &Gathered, scan: &ScanConfig) -> Result<ContextPut, Failure> {
    let bars = match &g.bars {
        Ok(b) if b.len() >= MIN_BARS_FOR_ATR => b,
        Ok(b) => {
            return Err(Failure {
                reason: format!("only {} daily bars", b.len()),
                retryable: false,
            })
        }
        Err(e) => {
            return Err(Failure {
                reason: format!("bars unavailable: {e}"),
                retryable: !matches!(e.kind, FailureKind::NotFound | FailureKind::Refused),
            })
        }
    };
    match &g.asset {
        Ok(a) if !(a.active && a.tradable && a.us_equity) => {
            return Err(Failure {
                reason: format!(
                    "{} is not an active, tradable US equity at the broker",
                    g.symbol
                ),
                retryable: false,
            })
        }
        Err(SourceError {
            kind: FailureKind::NotFound,
            ..
        }) => {
            return Err(Failure {
                reason: format!("{} is unknown to the broker", g.symbol),
                retryable: false,
            })
        }
        _ => {}
    }

    let snapshot = g.snapshot.as_ref().ok().and_then(|s| s.as_ref());
    let last_bar = bars.last().expect("checked non-empty");
    let reference_px = snapshot
        .and_then(|s| s.last_trade.as_ref().map(|t| t.price))
        .or_else(|| snapshot.and_then(|s| s.daily.as_ref().map(|d| d.close)))
        .unwrap_or(last_bar.close);
    let atr14 = screener::atr_14(bars);
    let earnings = g.earnings.as_ref().ok();
    let next = earnings.and_then(|ev| next_earnings(ev, &g.symbol, g.today));
    let earnings_in_days = next
        .map(|e| trading_days_until(e.date, g.today))
        .and_then(|d| i32::try_from(d).ok());

    let facts = Facts {
        reference_px: Some(reference_px),
        shortable: g.asset.as_ref().ok().and_then(|a| a.shortable),
        atr14,
        earnings_in_days,
    };
    let signals = screener::compute_signals(bars);

    let mut payload = Map::new();
    payload.insert("symbol".into(), json!(g.symbol));
    payload.insert("as_of_session".into(), json!(last_bar.session));
    payload.insert("reference_px".into(), json!(reference_px));
    payload.insert("atr14".into(), json!(atr14));
    payload.insert("signals".into(), json!(signals));
    payload.insert("snapshot".into(), json!(snapshot));
    payload.insert("daily_bars".into(), json!(bars));
    payload.insert("asset".into(), json!(g.asset.as_ref().ok()));
    payload.insert("profile".into(), json!(g.profile.as_ref().ok()));
    payload.insert(
        "earnings".into(),
        json!({
            "next": next,
            "trading_days_until": earnings_in_days,
            "calendar_lookahead_days": scan.earnings_lookahead_days,
        }),
    );
    // Third-party text: cleaned and capped, never instructions. agent-runner
    // paraphrases before any model reads it.
    payload.insert("news_untrusted".into(), json!(g.news.as_ref().ok()));

    let source_status = json!({
        "snapshot": status(&g.snapshot),
        "daily_bars": status(&g.bars),
        "asset": status(&g.asset),
        "earnings": status(&g.earnings),
        "news": status(&g.news),
        "profile": status(&g.profile),
    });

    Ok(ContextPut {
        as_of_session: last_bar.session,
        facts,
        payload: Value::Object(payload),
        source_status,
    })
}

/// The day's macro snapshot: the newest observations of each series.
pub async fn gather_macro(fred: &impl MacroSource, ctx: &ContextConfig) -> (Value, Value) {
    let mut payload = Map::new();
    let mut status_map = Map::new();
    for series in &ctx.macro_series {
        let r: SourceResult<Vec<MacroObservation>> =
            fred.observations(series, ctx.macro_observations).await;
        status_map.insert(series.clone(), status(&r));
        if let Ok(obs) = r {
            payload.insert(series.clone(), json!(obs));
        }
    }
    (Value::Object(payload), Value::Object(status_map))
}
