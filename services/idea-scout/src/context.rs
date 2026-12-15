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
    EarningsSource, FailureKind, MacroObservation, MacroSource, NewsItem, NewsSentiment,
    NewsSource, ProfileSource, ReportTime, Snapshot, SnapshotSource, SourceError, SourceResult,
};
use rust_decimal::{Decimal, RoundingStrategy};

use crate::config::{ContextConfig, ScanConfig};
use crate::core_api::{ContextPut, Facts};
use crate::filters::trading_days_until;
use crate::screener;

/// Everything gathered for one symbol, each part kept as data or error.
pub struct Gathered {
    pub symbol: String,
    pub today: NaiveDate,
    pub now: DateTime<Utc>,
    pub snapshot: SourceResult<Option<Snapshot>>,
    pub bars: SourceResult<Vec<DailyBar>>,
    pub asset: SourceResult<AssetInfo>,
    pub earnings: SourceResult<Vec<EarningsEvent>>,
    pub news: SourceResult<Vec<NewsItem>>,
    pub profile: SourceResult<CompanyProfile>,
    /// News since the symbol's last issued report, read only when the
    /// calendar has one in the lookback (`None`: no call was made). Only its
    /// vendor sentiment labels reach the context, as counts.
    pub report_news: Option<SourceResult<Vec<NewsItem>>>,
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
    report_news: &impl NewsSource,
    profile: &impl ProfileSource,
    scan: &ScanConfig,
    ctx: &ContextConfig,
) -> Gathered {
    let syms = [symbol.to_string()];
    let earnings = earnings
        .earnings(
            today - Duration::days(ctx.earnings_lookback_days),
            today + Duration::days(scan.earnings_lookahead_days),
        )
        .await;
    let last = earnings
        .as_ref()
        .ok()
        .and_then(|ev| last_reported(ev, symbol, today, now, ctx.earnings_lookback_days));
    let report_news = match last {
        Some(e) => Some(
            report_news
                .news(symbol, report_since(e), ctx.report_news_limit)
                .await,
        ),
        None => None,
    };
    Gathered {
        symbol: symbol.to_string(),
        today,
        now,
        snapshot: snap.snapshots(&syms).await.map(|v| v.into_iter().next()),
        bars: bars.daily_bars(symbol, scan.bars_lookback).await,
        asset: assets.asset(symbol).await,
        earnings,
        report_news,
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

/// The symbol's next earnings event on or after `from` that is not yet out
/// at `now`, if the calendar has one. An issued report is a past catalyst,
/// not upcoming risk (operator 2026-10-28); see
/// [`EarningsEvent::issued_at`] for `trust_actuals`.
pub fn next_earnings<'a>(
    events: &'a [EarningsEvent],
    symbol: &str,
    from: NaiveDate,
    now: DateTime<Utc>,
    trust_actuals: bool,
) -> Option<&'a EarningsEvent> {
    events
        .iter()
        .filter(|e| e.symbol == symbol && e.date >= from && !e.issued_at(now, trust_actuals))
        .min_by_key(|e| e.date)
}

/// The symbol's latest report already out at `now`, dated no earlier than
/// `lookback_days` calendar days before `today`.
pub fn last_reported<'a>(
    events: &'a [EarningsEvent],
    symbol: &str,
    today: NaiveDate,
    now: DateTime<Utc>,
    lookback_days: i64,
) -> Option<&'a EarningsEvent> {
    let from = today - Duration::days(lookback_days);
    events
        .iter()
        .filter(|e| e.symbol == symbol && e.date >= from && e.issued_at(now, true))
        .max_by_key(|e| e.date)
}

/// From when news can be about the report: its New York date at the
/// session's open for a during-market report, at the close for an
/// after-close one, and from midnight otherwise (a before-open report's
/// news starts pre-market; an untimed one's could start any time that day).
pub fn report_since(e: &EarningsEvent) -> DateTime<Utc> {
    let (h, m) = match e.time {
        ReportTime::DuringMarket => (9, 30),
        ReportTime::AfterClose => (16, 0),
        ReportTime::BeforeOpen | ReportTime::Unknown => (0, 0),
    };
    let local = e.date.and_hms_opt(h, m, 0).expect("valid time");
    local
        .and_local_timezone(chrono_tz::America::New_York)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|| local.and_utc())
}

/// `(actual - estimate) / |estimate|` in percent, to one decimal; `None`
/// without both figures or with a zero estimate.
pub fn surprise_pct(actual: Option<Decimal>, estimate: Option<Decimal>) -> Option<Decimal> {
    let (a, e) = (actual?, estimate?);
    if e.is_zero() {
        return None;
    }
    Some(
        ((a - e) / e.abs() * Decimal::ONE_HUNDRED)
            .round_dp_with_strategy(1, RoundingStrategy::MidpointAwayFromZero),
    )
}

/// The vendor's per-article labels for the symbol, counted. Only labels
/// leave here: the articles' text is third-party and is not added to the
/// context a second time.
fn sentiment_counts(items: &[NewsItem]) -> Value {
    let count = |s: Option<NewsSentiment>| items.iter().filter(|n| n.sentiment == s).count();
    json!({
        "articles": items.len(),
        "positive": count(Some(NewsSentiment::Positive)),
        "neutral": count(Some(NewsSentiment::Neutral)),
        "negative": count(Some(NewsSentiment::Negative)),
        "unlabeled": count(None),
    })
}

pub fn build(g: &Gathered, scan: &ScanConfig, ctx: &ContextConfig) -> Result<ContextPut, Failure> {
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
    let next = earnings.and_then(|ev| next_earnings(ev, &g.symbol, g.today, g.now, true));
    let earnings_in_days = next
        .map(|e| trading_days_until(e.date, g.today))
        .and_then(|d| i32::try_from(d).ok());
    let last = earnings
        .and_then(|ev| last_reported(ev, &g.symbol, g.today, g.now, ctx.earnings_lookback_days));
    let earnings_reported_days_ago = last
        .map(|e| -trading_days_until(e.date, g.today))
        .and_then(|d| i32::try_from(d).ok());

    let facts = Facts {
        reference_px: Some(reference_px),
        shortable: g.asset.as_ref().ok().and_then(|a| a.shortable),
        atr14,
        earnings_in_days,
        earnings_reported_days_ago,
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
            // Read, and nothing ahead for this symbol: how many trading days
            // that answer covers. Only set when the calendar read succeeded,
            // so a failed read stays "unknown" downstream.
            "clear_trading_days": (earnings.is_some() && next.is_none()).then(|| {
                trading_days_until(g.today + Duration::days(scan.earnings_lookahead_days), g.today)
            }),
            "last_reported": last.map(|e| json!({
                "event": e,
                "trading_days_ago": earnings_reported_days_ago,
                "eps_surprise_pct": surprise_pct(e.eps_actual, e.eps_estimate),
                "revenue_surprise_pct": surprise_pct(e.revenue_actual, e.revenue_estimate),
                "news_since_report": match &g.report_news {
                    Some(Ok(items)) => sentiment_counts(items),
                    _ => Value::Null,
                },
            })),
            "calendar_lookback_days": ctx.earnings_lookback_days,
        }),
    );
    // Third-party text: cleaned and capped, never instructions. agent-runner
    // paraphrases before any model reads it.
    payload.insert("news_untrusted".into(), json!(g.news.as_ref().ok()));

    let mut source_status = json!({
        "snapshot": status(&g.snapshot),
        "daily_bars": status(&g.bars),
        "asset": status(&g.asset),
        "earnings": status(&g.earnings),
        "news": status(&g.news),
        "profile": status(&g.profile),
    });
    if let Some(r) = &g.report_news {
        source_status["report_news"] = status(r);
    }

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
