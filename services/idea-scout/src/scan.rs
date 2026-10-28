//! The daily scan: find the latest completed session's candidates and hand
//! the top N to core-api. Deterministic end to end; no model picks anything
//! (PLAN: "No LLM picker yet").
//!
//! The scan runs either after the close (it scans that day) or premarket (it
//! scans the session before). The caller passes `as_of`, the latest date
//! that may be scanned, and the scan resolves the newest date at or before
//! it that has whole-market bars. Weekends and holidays fall out of that walk.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde_json::json;

use context_sources::{
    DailyBar, DailyBarSource, EarningsSource, GroupedDailySource, MoversSource, NewsSource,
    SnapshotSource,
};

use crate::config::ScanConfig;
use crate::context::next_earnings;
use crate::core_api::{CandidateOut, CandidatesReq};
use crate::filters;
use crate::universe::{self, Drops, Ranked};
use contracts::idea_ops::{degraded, funnel};

/// How far back to look for a session (weekend + a holiday). The dry run's
/// rebuilt movers list (`dryrun::replay`) walks back as far.
pub(crate) const PREV_SESSION_LOOKBACK_DAYS: i64 = 5;

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// Not an error: no session to scan (weekend, holiday, data not out yet).
    #[error("no session data for {0}")]
    NoSession(NaiveDate),
    #[error(transparent)]
    Source(#[from] context_sources::SourceError),
}

/// Round for display in rank facts; never used for arithmetic. Shared with
/// the swing funnel (`swing::run`).
pub(crate) fn r6(d: Decimal) -> Decimal {
    d.round_dp(6).normalize()
}

fn rank_facts(
    r: &Ranked,
    spread_bps: Option<Decimal>,
    next_earnings: Option<NaiveDate>,
    news: Option<usize>,
) -> serde_json::Value {
    let s = &r.signals;
    let o = |v: Option<Decimal>| v.map(r6);
    json!({
        // Which funnel ranked it (F-44 D), so a day's ideas stay
        // attributable after a flip to `swing`. The only key this funnel
        // gained; its snapshot test checks exactly that.
        "funnel": funnel::MOVERS_V1,
        "price": r.row.price,
        "change_pct": r6(r.row.change_pct),
        "volume": r.row.volume,
        "is_top_mover": r.row.is_top_mover,
        "composite": r6(r.composite),
        "spread_bps": o(spread_bps),
        "next_earnings": next_earnings,
        "recent_news": news,
        "signals": {
            "rsi_14": o(s.rsi_14),
            "macd_signal": o(s.macd_signal),
            "volume_ratio_20": o(s.volume_ratio_20),
            "gap_pct": o(s.gap_pct),
            "range_position_20": o(s.range_position_20),
            "atr_14_pct": o(s.atr_14_pct),
            "bollinger_position": o(s.bollinger_position),
            "sma_cross": s.sma_cross,
            "stochastic_k": o(s.stochastic_k),
            "volume_breakout": s.volume_breakout,
            "insufficient_history": s.insufficient_history,
        },
        "note": "funnel ranking only; v1's backtest found no predictive power",
    })
}

/// The latest session at or before `as_of`, with its whole-market bars.
/// Shared with the swing funnel (`swing::run`), so both walk to the same
/// session.
pub(crate) async fn latest_session(
    grouped: &impl GroupedDailySource,
    as_of: NaiveDate,
) -> Result<(NaiveDate, Vec<DailyBar>), ScanError> {
    for back in 0..=PREV_SESSION_LOOKBACK_DAYS {
        let day = as_of - Duration::days(back);
        let bars = grouped.grouped_daily(day).await?;
        if !bars.is_empty() {
            return Ok((day, bars));
        }
    }
    Err(ScanError::NoSession(as_of))
}

/// The previous session's whole-market bars: the nearest earlier date with data.
pub(crate) async fn previous_session(
    grouped: &impl GroupedDailySource,
    session: NaiveDate,
) -> Result<Vec<DailyBar>, ScanError> {
    for back in 1..=PREV_SESSION_LOOKBACK_DAYS {
        let day = session - Duration::days(back);
        let bars = grouped.grouped_daily(day).await?;
        if !bars.is_empty() {
            return Ok(bars);
        }
    }
    Err(ScanError::NoSession(session))
}

/// The movers scan: the latest session at or before `as_of`, to at most
/// `cfg.top_n` candidates. See [`run_with_ledger`], which this wraps; the
/// posted `dropped` counts are its ledger's.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    as_of: NaiveDate,
    now: DateTime<Utc>,
    held: &HashSet<String>,
    grouped: &impl GroupedDailySource,
    movers_src: &impl MoversSource,
    bars_src: &impl DailyBarSource,
    snaps: &impl SnapshotSource,
    earnings_src: &impl EarningsSource,
    news_src: &impl NewsSource,
    cfg: &ScanConfig,
) -> Result<CandidatesReq, ScanError> {
    run_with_ledger(
        as_of,
        now,
        held,
        grouped,
        movers_src,
        bars_src,
        snaps,
        earnings_src,
        news_src,
        cfg,
    )
    .await
    .map(|(req, _)| req)
}

/// [`run`], and the drops ledger behind its counts: which symbol dropped
/// for which reason, in the order the funnel met it (slice 3's dry run
/// explains a symbol from it, as it does the swing funnel's). The
/// request's `dropped` equals the ledger's counts.
///
/// The ledger records drops only: a candidate, and a symbol ranked but
/// never reached by the walk (it stops at `cfg.top_n`), have no entry, as a
/// symbol not in the session has none.
#[allow(clippy::too_many_arguments)]
pub async fn run_with_ledger(
    as_of: NaiveDate,
    now: DateTime<Utc>,
    held: &HashSet<String>,
    grouped: &impl GroupedDailySource,
    movers_src: &impl MoversSource,
    bars_src: &impl DailyBarSource,
    snaps: &impl SnapshotSource,
    earnings_src: &impl EarningsSource,
    news_src: &impl NewsSource,
    cfg: &ScanConfig,
) -> Result<(CandidatesReq, Drops), ScanError> {
    let mut drops = Drops::new();
    let (session, today) = latest_session(grouped, as_of).await?;
    let prev = previous_session(grouped, session).await?;
    // Movers are an enrichment: if the screener is down, the scan still runs
    // on whole-market bars alone.
    let movers = match movers_src.movers(cfg.movers_top).await {
        Ok(m) => Some(m),
        Err(e) => {
            tracing::warn!(error = %e, "movers unavailable; scanning without the mover bonus");
            drops.record_degraded(degraded::MOVERS_UNAVAILABLE);
            None
        }
    };
    let universe_size = today.len();
    let shortlist = universe::shortlist(&today, &prev, movers.as_ref(), held, cfg, &mut drops);

    let mut bars: HashMap<String, Vec<DailyBar>> = HashMap::new();
    for row in &shortlist {
        match bars_src.daily_bars(&row.symbol, cfg.bars_lookback).await {
            Ok(b) => {
                bars.insert(row.symbol.clone(), b);
            }
            Err(e) => tracing::debug!(symbol = %row.symbol, error = %e, "bars unavailable"),
        }
    }
    let ranked = universe::rank(shortlist, &bars, cfg, &mut drops);
    let ranked_count = ranked.len();

    // One calendar call covers every candidate. If it fails the blackout
    // fails open (v1), and the rank facts say the date is unknown.
    let calendar = earnings_src
        .earnings(
            session,
            session + Duration::days(cfg.earnings_lookahead_days),
        )
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "earnings calendar unavailable; blackout fails open");
            drops.record_degraded(degraded::EARNINGS_CALENDAR_UNAVAILABLE);
        })
        .ok();

    // The remaining filters cost a call per symbol, so they run down the
    // ranked list only until top_n survive. Snapshots come in one batch for a
    // window a little larger than top_n.
    let window: Vec<String> = ranked
        .iter()
        .take(cfg.top_n * 3)
        .map(|r| r.row.symbol.clone())
        .collect();
    let snapshots = snaps.snapshots(&window).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "snapshots unavailable; spread filter fails open");
        drops.record_degraded(degraded::SNAPSHOTS_UNAVAILABLE);
        Vec::new()
    });
    let quotes: HashMap<&str, _> = snapshots
        .iter()
        .map(|s| (s.symbol.as_str(), s.quote.as_ref()))
        .collect();

    let mut out = Vec::new();
    for r in &ranked {
        if out.len() >= cfg.top_n {
            break;
        }
        let sym = r.row.symbol.as_str();
        let quote = quotes.get(sym).copied().flatten();
        if let Err(reason) = filters::spread(quote, cfg.max_spread_bps) {
            drops.record_drop(sym, reason);
            continue;
        }
        let next = calendar
            .as_deref()
            .and_then(|c| next_earnings(c, sym, session, now, true))
            .map(|e| e.date);
        if let Err(reason) = filters::earnings_blackout(next, session, cfg.earnings_blackout_days) {
            drops.record_drop(sym, reason);
            continue;
        }
        let since = now - Duration::days(cfg.news_days_back);
        let count = news_src
            .news(sym, since, cfg.news_min_articles as u32)
            .await
            .map(|n| n.len())
            .ok();
        if let Err(reason) = filters::news_available(count, cfg.news_min_articles) {
            drops.record_drop(sym, reason);
            continue;
        }
        out.push(CandidateOut {
            symbol: sym.to_string(),
            direction_hint: None,
            rank_score: r6(r.rank_score),
            rank_facts: rank_facts(r, filters::spread_bps(quote), next, count),
        });
    }

    let req = CandidatesReq {
        scan_date: session,
        universe: i32::try_from(universe_size).unwrap_or(i32::MAX),
        ranked: i32::try_from(ranked_count).unwrap_or(i32::MAX),
        candidates: out,
        dropped: drops.counts().clone(),
    };
    Ok((req, drops))
}
