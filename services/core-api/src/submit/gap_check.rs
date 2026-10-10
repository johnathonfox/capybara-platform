//! Overnight-gap visibility, read-only (gap #20, part 1).
//!
//! The order path already refuses a bot equity entry whose resulting position
//! would lose more than the daily-loss budget in a 1st-percentile overnight
//! gap (`F-11`; `submit::http::overnight_gap_gate`, priced by
//! `submit::gap_gate`, which since `F-22` prices a market entry too). Nothing
//! showed the operator which instruments that check can actually judge, nor
//! where the positions already held stand against it.
//!
//! - `GET /risk/overnight-gap/stats`: every registry US equity and whether
//!   its statistic is usable, by [`GapStatsCache::classify`], the gate's own
//!   rules. An instrument whose statistic is not Known is NOT gap-limited for
//!   bots (the gate fails open), and the UI says so.
//! - `GET /risk/overnight-gap/positions`: the ledger's net positions, each
//!   priced at the quote cache's mid and judged by `overnight_gap::evaluate`
//!   against one paced account read. Account-wide (CLAUDE.md #9).
//!
//! Display only: neither route touches the gate's cache or the enforcement
//! query, and neither writes anything. Unknown is never rendered as a 0% gap.

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{PgPool, Row};

use crate::risk::gap_stats::{GapRow, GapStat, GapStatsCache};
use crate::risk::overnight_gap::{GapTail, GapVerdict};
use crate::submit::{db, quote_cache, SubmitState};

/// One `instrument_gap_stats` row, as shown.
#[derive(Debug, Clone, PartialEq)]
pub struct GapDisplayRow {
    pub instrument_id: String,
    pub p1: Decimal,
    pub p5: Decimal,
    pub p50: Decimal,
    pub p99: Option<Decimal>,
    pub sample_count: i32,
    pub window_start_ns: i64,
    pub window_end_ns: i64,
    pub age_secs: f64,
}

pub fn to_gap_row(r: &GapDisplayRow) -> GapRow {
    GapRow {
        p1_gap_pct: r.p1,
        p99_gap_pct: r.p99,
        sample_count: r.sample_count,
        age: std::time::Duration::from_secs_f64(r.age_secs.max(0.0)),
    }
}

/// One batched read for `ids`. No cache: display only.
pub async fn fetch_gap_display_rows(
    md: &PgPool,
    ids: &[String],
) -> Result<Vec<GapDisplayRow>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT instrument_id, p1_gap_pct, p5_gap_pct, p50_gap_pct, p99_gap_pct, sample_count,
                window_start_ns, window_end_ns,
                EXTRACT(EPOCH FROM (now() - computed_at))::float8 AS age_secs
           FROM instrument_gap_stats WHERE instrument_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(md)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(GapDisplayRow {
                instrument_id: r.try_get("instrument_id")?,
                p1: r.try_get("p1_gap_pct")?,
                p5: r.try_get("p5_gap_pct")?,
                p50: r.try_get("p50_gap_pct")?,
                p99: r.try_get("p99_gap_pct")?,
                sample_count: r.try_get("sample_count")?,
                window_start_ns: r.try_get("window_start_ns")?,
                window_end_ns: r.try_get("window_end_ns")?,
                age_secs: r.try_get("age_secs")?,
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GapStatView {
    /// `known` | `unknown` | `not_applicable`.
    pub status: &'static str,
    /// `no_row` | `too_few_samples` | `stale` | `marketdata_unavailable`.
    pub unknown_reason: Option<&'static str>,
}

pub fn stat_view(s: &GapStat) -> GapStatView {
    match s {
        GapStat::Known { .. } => GapStatView {
            status: "known",
            unknown_reason: None,
        },
        GapStat::NotApplicable => GapStatView {
            status: "not_applicable",
            unknown_reason: None,
        },
        GapStat::Unknown(r) => GapStatView {
            status: "unknown",
            unknown_reason: Some(r.wire()),
        },
    }
}

fn unknown_stat(reason: &'static str) -> GapStatView {
    GapStatView {
        status: "unknown",
        unknown_reason: Some(reason),
    }
}

/// Percentiles as signed percentage strings; a stale or thin row keeps them,
/// so the operator sees what the gate refused to trust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GapRowView {
    pub p1_pct: String,
    pub p5_pct: String,
    pub p50_pct: String,
    pub p99_pct: Option<String>,
    pub sample_count: i32,
    pub window_start_ns: i64,
    pub window_end_ns: i64,
    pub age_secs: i64,
}

pub fn row_view(r: &GapDisplayRow) -> GapRowView {
    GapRowView {
        p1_pct: r.p1.to_string(),
        p5_pct: r.p5.to_string(),
        p50_pct: r.p50.to_string(),
        p99_pct: r.p99.map(|d| d.to_string()),
        sample_count: r.sample_count,
        window_start_ns: r.window_start_ns,
        window_end_ns: r.window_end_ns,
        age_secs: r.age_secs.max(0.0) as i64,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GapVerdictView {
    /// `within_budget` | `breach` | `unknown` | `not_applicable`.
    pub verdict: &'static str,
    pub worst_case: Option<String>,
    pub budget: Option<String>,
    /// `downside` | `upside` | `downside_stand_in_for_short`.
    pub tail: Option<&'static str>,
    pub unknown_reason: Option<&'static str>,
}

fn tail_wire(t: GapTail) -> &'static str {
    match t {
        GapTail::Downside => "downside",
        GapTail::Upside => "upside",
        GapTail::DownsideStandInForShort => "downside_stand_in_for_short",
    }
}

pub fn verdict_view(v: &GapVerdict) -> GapVerdictView {
    let money = |verdict, b: &crate::risk::overnight_gap::GapBudget| GapVerdictView {
        verdict,
        worst_case: Some(b.worst_case.round_dp(2).to_string()),
        budget: Some(b.budget.round_dp(2).to_string()),
        tail: Some(tail_wire(b.tail)),
        unknown_reason: None,
    };
    match v {
        GapVerdict::WithinBudget(b) => money("within_budget", b),
        GapVerdict::Breach(b) => money("breach", b),
        GapVerdict::NotApplicable => GapVerdictView {
            verdict: "not_applicable",
            worst_case: None,
            budget: None,
            tail: None,
            unknown_reason: None,
        },
        GapVerdict::Unknown(r) => unknown_verdict(r.wire()),
    }
}

fn unknown_verdict(reason: &'static str) -> GapVerdictView {
    GapVerdictView {
        verdict: "unknown",
        worst_case: None,
        budget: None,
        tail: None,
        unknown_reason: Some(reason),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct StatsSummary {
    pub known: u32,
    pub no_row: u32,
    pub too_few_samples: u32,
    pub stale: u32,
    pub oldest_age_secs: Option<i64>,
}

pub fn summarize(items: &[(GapStatView, Option<GapRowView>)]) -> StatsSummary {
    let mut s = StatsSummary::default();
    for (stat, row) in items {
        match (stat.status, stat.unknown_reason) {
            ("known", _) => s.known += 1,
            (_, Some("no_row")) => s.no_row += 1,
            (_, Some("too_few_samples")) => s.too_few_samples += 1,
            (_, Some("stale")) => s.stale += 1,
            _ => {}
        }
        if let Some(r) = row {
            s.oldest_age_secs = Some(s.oldest_age_secs.map_or(r.age_secs, |o| o.max(r.age_secs)));
        }
    }
    s
}

fn server_error(message: &'static str) -> axum::response::Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn equity_ids(st: &SubmitState) -> Vec<String> {
    let mut ids: Vec<String> = st
        .registry
        .iter()
        .filter(|i| matches!(i.asset_class, contracts::registry::AssetClass::UsEquity))
        .map(|i| i.id.clone())
        .collect();
    ids.sort();
    ids
}

/// `GET /risk/overnight-gap/stats`.
pub async fn overnight_gap_stats(State(st): State<SubmitState>) -> axum::response::Response {
    let cache: &GapStatsCache = &st.gap_stats;
    let header = serde_json::json!({
        "min_samples": cache.min_samples(),
        "max_age_secs": cache.max_age().as_secs(),
    });
    let Some(md) = st.marketdata_pool.clone() else {
        return Json(serde_json::json!({
            "marketdata": "unavailable",
            "min_samples": header["min_samples"],
            "max_age_secs": header["max_age_secs"],
            "instruments": [],
            "summary": StatsSummary::default(),
        }))
        .into_response();
    };
    let ids = equity_ids(&st);
    let rows = match fetch_gap_display_rows(&md, &ids).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "gap statistics read failed");
            return server_error("gap statistics could not be read");
        }
    };
    let items: Vec<(String, GapStatView, Option<GapRowView>)> = ids
        .into_iter()
        .map(|id| {
            let row = rows.iter().find(|r| r.instrument_id == id);
            let stat = stat_view(&cache.classify(row.map(to_gap_row).as_ref()));
            (id, stat, row.map(row_view))
        })
        .collect();
    let summary = summarize(
        &items
            .iter()
            .map(|(_, s, r)| (s.clone(), r.clone()))
            .collect::<Vec<_>>(),
    );
    Json(serde_json::json!({
        "marketdata": "connected",
        "min_samples": header["min_samples"],
        "max_age_secs": header["max_age_secs"],
        "instruments": items
            .into_iter()
            .map(|(id, stat, row)| serde_json::json!({ "instrument_id": id, "stat": stat, "row": row }))
            .collect::<Vec<_>>(),
        "summary": summary,
    }))
    .into_response()
}

/// A display price for one equity, and where it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayPrice {
    pub price: Decimal,
    /// `quote` (a two-sided touch in the quote cache) or `last_1m_bar`.
    pub source: &'static str,
    pub age_secs: Option<i64>,
}

/// How far back the bar read looks at all. Whether a bar it finds may still
/// price a position is [`bar_price_is_current`]'s call, not this bound's.
pub const MAX_BAR_PRICE_AGE_SECS: i64 = 7 * 86_400;

/// Regular-session time a bar may have missed and still price a position.
/// Overnight, weekend and extended-hours time do not count, so a Friday
/// close prices a position all weekend, and a bar from 09:31 does not at
/// 15:59.
pub const MAX_BAR_MISSED_REGULAR_SECS: i64 = 30 * 60;

/// How long the bar read may take before the route answers without it.
pub const BAR_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Whether a bar opened at `bar_ns` may still price a position at `now_ns`.
/// A bar that missed more regular trading than [`MAX_BAR_MISSED_REGULAR_SECS`]
/// is out of date: a verdict priced on it could call a breach within budget.
/// Holidays count as sessions (`common::session` models none), so the error
/// is "stale" on a holiday, never "current" after a missed session.
pub fn bar_price_is_current(bar_ns: i64, now_ns: i64) -> bool {
    let max_days = (MAX_BAR_PRICE_AGE_SECS / 86_400) as u32 + 1;
    common::session::us_regular_secs_between(bar_ns.min(now_ns), now_ns, max_days)
        .is_some_and(|missed| missed <= MAX_BAR_MISSED_REGULAR_SECS)
}

/// The newest stored 1m close per instrument at or after `$2`. The bound is
/// computed in Rust and bound as a value, never `now()`: md_bars_1m is a
/// hypertable, and a STABLE expression there defeats plan-time chunk
/// exclusion (BACKLOG `F-17`).
pub const Q_LAST_BAR_CLOSES: &str =
    "SELECT DISTINCT ON (instrument_id) instrument_id, close, ts_open_ns
       FROM md_bars_1m
      WHERE instrument_id = ANY($1)
        AND ts_open >= $2::timestamptz
      ORDER BY instrument_id, ts_open DESC";

/// The newest stored 1m close per instrument within [`MAX_BAR_PRICE_AGE_SECS`]
/// of `now_ns`, with its open time. The quote cache carries no equity quotes
/// (only crypto venues produce `md.quotes.v1`), so this is the equity price
/// that exists.
pub async fn last_bar_closes(
    md: &PgPool,
    ids: &[String],
    now_ns: i64,
) -> Result<Vec<(String, Decimal, i64)>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let lo = chrono::DateTime::from_timestamp_nanos(now_ns)
        - chrono::Duration::seconds(MAX_BAR_PRICE_AGE_SECS);
    let rows = sqlx::query(Q_LAST_BAR_CLOSES)
        .bind(ids)
        .bind(lo)
        .fetch_all(md)
        .await?;
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get("instrument_id")?,
                r.try_get("close")?,
                r.try_get("ts_open_ns")?,
            ))
        })
        .collect()
}

/// `GET /risk/overnight-gap/positions`.
pub async fn overnight_gap_positions(State(st): State<SubmitState>) -> axum::response::Response {
    // Every age in the answer is as of this instant, and the answer says so.
    let as_of_ns = common::time::now_unix_ns();
    let net = match db::net_positions(&st.pool).await {
        Ok(n) => n,
        Err(e) => {
            tracing::error!(error = %e, "overnight gap positions: net_positions failed");
            return server_error("net positions could not be read");
        }
    };
    let kill_pct = st.overnight_gap_kill_pct;
    if net.is_empty() {
        return Json(serde_json::json!({
            "account_wide": true,
            "kill_pct": kill_pct.to_string(),
            "equity": null,
            "positions": [],
            "total_worst_case": null,
            "rows_excluded_from_total": 0,
            "as_of_ns": as_of_ns,
        }))
        .into_response();
    }
    let is_crypto = |id: &str| {
        st.registry
            .instrument(id)
            .is_some_and(|i| matches!(i.asset_class, contracts::registry::AssetClass::Crypto))
    };
    let equity_ids: Vec<String> = net
        .iter()
        .filter(|(id, _)| !is_crypto(id))
        .map(|(id, _)| id.clone())
        .collect();
    // `None`: the statistics could not be read at all.
    let rows: Option<Vec<GapDisplayRow>> = match st.marketdata_pool.as_ref() {
        None => None,
        Some(md) => match fetch_gap_display_rows(md, &equity_ids).await {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::warn!(error = %e, "overnight gap positions: gap statistics read failed");
                None
            }
        },
    };
    // Statistics first: only a Known one is worth a price or an account read.
    let stats: Vec<(String, Decimal, bool, Option<GapStat>)> = net
        .iter()
        .map(|(id, qty)| {
            let crypto = is_crypto(id);
            let stat = if crypto {
                Some(GapStat::NotApplicable)
            } else {
                rows.as_ref().map(|rs| {
                    let row = rs.iter().find(|r| &r.instrument_id == id);
                    st.gap_stats.classify(row.map(to_gap_row).as_ref())
                })
            };
            (id.clone(), *qty, crypto, stat)
        })
        .collect();
    let priceable: Vec<String> = stats
        .iter()
        .filter(|(_, _, _, s)| matches!(s, Some(GapStat::Known { .. })))
        .map(|(id, ..)| id.clone())
        .collect();
    let mut prices: std::collections::HashMap<String, DisplayPrice> = Default::default();
    for id in &priceable {
        if let Some(conn) = st.quote_cache.as_ref() {
            // A two-sided touch only: a one-sided or zero quote is no mid.
            if let Some(t) = quote_cache::read(conn, id).await {
                if !t.bid.is_zero() && !t.ask.is_zero() {
                    prices.insert(
                        id.clone(),
                        DisplayPrice {
                            price: t.bid.saturating_add(t.ask) / Decimal::from(2),
                            source: "quote",
                            age_secs: None,
                        },
                    );
                }
            }
        }
    }
    let unpriced: Vec<String> = priceable
        .iter()
        .filter(|id| !prices.contains_key(*id))
        .cloned()
        .collect();
    // A bar too old to stand in for a current price is still returned, so
    // the row can say how old it is, but it prices no verdict.
    let mut stale_prices: std::collections::HashMap<String, DisplayPrice> = Default::default();
    if let (Some(md), false) = (st.marketdata_pool.as_ref(), unpriced.is_empty()) {
        let now_ns = as_of_ns;
        match tokio::time::timeout(BAR_READ_TIMEOUT, last_bar_closes(md, &unpriced, now_ns)).await {
            Ok(Ok(closes)) => {
                for (id, close, open_ns) in closes {
                    let px = DisplayPrice {
                        price: close,
                        source: "last_1m_bar",
                        age_secs: Some((now_ns - open_ns).max(0) / 1_000_000_000),
                    };
                    if bar_price_is_current(open_ns, now_ns) {
                        prices.insert(id, px);
                    } else {
                        stale_prices.insert(id, px);
                    }
                }
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "overnight gap positions: last bar read failed")
            }
            Err(_) => tracing::warn!("overnight gap positions: last bar read timed out"),
        }
    }
    // One paced account read, and only when some row can use it.
    let equity: Option<Decimal> = if prices.is_empty() {
        None
    } else {
        match st.client.get_account().await {
            Ok(a) => Decimal::from_str_exact(a.equity.trim()).ok(),
            Err(e) => {
                tracing::warn!(error = %e, "overnight gap positions: get_account failed");
                None
            }
        }
    };
    let mut total = Decimal::ZERO;
    let mut excluded = 0u32;
    let mut positions = Vec::with_capacity(stats.len());
    for (id, qty, crypto, stat) in &stats {
        let row = rows
            .as_ref()
            .and_then(|rs| rs.iter().find(|r| &r.instrument_id == id));
        let price = (!crypto).then(|| prices.get(id)).flatten();
        let stale = (!crypto).then(|| stale_prices.get(id)).flatten();
        let (stat_v, verdict_v) = match (stat, price, equity) {
            (None, _, _) => (
                unknown_stat("marketdata_unavailable"),
                unknown_verdict("marketdata_unavailable"),
            ),
            (Some(GapStat::NotApplicable), _, _) => (
                stat_view(&GapStat::NotApplicable),
                verdict_view(&GapVerdict::NotApplicable),
            ),
            (Some(s @ GapStat::Unknown(r)), _, _) => {
                (stat_view(s), verdict_view(&GapVerdict::Unknown(*r)))
            }
            (Some(s), None, _) => (
                stat_view(s),
                unknown_verdict(if stale.is_some() {
                    "stale_price"
                } else {
                    "no_price"
                }),
            ),
            (Some(s), _, None) => (stat_view(s), unknown_verdict("account_unavailable")),
            (Some(s), Some(px), Some(eq)) => (
                stat_view(s),
                verdict_view(&crate::risk::overnight_gap::evaluate(
                    *qty, px.price, s, eq, kill_pct,
                )),
            ),
        };
        match verdict_v.verdict {
            "within_budget" | "breach" => {
                if let Some(w) = verdict_v
                    .worst_case
                    .as_deref()
                    .and_then(|w| Decimal::from_str_exact(w).ok())
                {
                    total += w;
                }
            }
            "not_applicable" => {}
            _ => excluded += 1,
        }
        positions.push(serde_json::json!({
            "instrument_id": id,
            "net_qty": qty.to_string(),
            "price": price.or(stale).map(|p| p.price.to_string()),
            "price_source": price.or(stale).map(|p| p.source),
            "price_age_secs": price.or(stale).and_then(|p| p.age_secs),
            "stat": stat_v,
            "row": row.map(row_view),
            "verdict": verdict_v,
        }));
    }
    let any_priced = positions.iter().any(|p| {
        matches!(
            p["verdict"]["verdict"].as_str(),
            Some("within_budget" | "breach")
        )
    });
    Json(serde_json::json!({
        "account_wide": true,
        "kill_pct": kill_pct.to_string(),
        "equity": equity.map(|e| e.to_string()),
        "positions": positions,
        "total_worst_case": any_priced.then(|| total.round_dp(2).to_string()),
        "rows_excluded_from_total": excluded,
        "as_of_ns": as_of_ns,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::gap_stats::UnknownReason;
    use crate::risk::overnight_gap::GapBudget;

    fn d(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    fn display(age_days: f64, samples: i32) -> GapDisplayRow {
        GapDisplayRow {
            instrument_id: "SOXL.US".into(),
            p1: d("-14.44"),
            p5: d("-6.1"),
            p50: d("0.2"),
            p99: Some(d("11.2")),
            sample_count: samples,
            window_start_ns: 1,
            window_end_ns: 2,
            age_secs: age_days * 86_400.0,
        }
    }

    fn et_ns(d: u32, h: u32, m: u32) -> i64 {
        use chrono::TimeZone;
        chrono_tz::America::New_York
            .with_ymd_and_hms(2026, 1, d, h, m, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap()
    }

    /// 2026-01-14 is a Wednesday. A bar is current only while it has missed
    /// at most half an hour of regular trading.
    #[test]
    fn a_bar_prices_a_position_only_while_it_is_current() {
        // Friday close on Saturday and in Monday's pre-market: current.
        assert!(bar_price_is_current(et_ns(16, 15, 59), et_ns(17, 12, 0)));
        assert!(bar_price_is_current(et_ns(16, 19, 59), et_ns(19, 8, 0)));
        // A Friday close on Wednesday (the stalled-feed case): stale.
        assert!(!bar_price_is_current(et_ns(16, 15, 59), et_ns(21, 10, 0)));
        // Inside a session: 20 minutes is current, an hour is not.
        assert!(bar_price_is_current(et_ns(14, 10, 0), et_ns(14, 10, 20)));
        assert!(!bar_price_is_current(et_ns(14, 10, 0), et_ns(14, 11, 0)));
        // After the close, a bar from mid-session missed the rest of it.
        assert!(!bar_price_is_current(et_ns(14, 11, 0), et_ns(14, 17, 0)));
        assert!(bar_price_is_current(et_ns(14, 15, 59), et_ns(14, 22, 0)));
        // Beyond the read's reach is never current.
        assert!(!bar_price_is_current(et_ns(1, 15, 59), et_ns(14, 3, 0)));
    }

    /// `F-17`: no STABLE expression bounds the hypertable read.
    #[test]
    fn the_bar_read_is_bounded_by_a_bound_value() {
        assert!(!Q_LAST_BAR_CLOSES.contains("now()"));
        assert!(Q_LAST_BAR_CLOSES.contains("ts_open >= $2::timestamptz"));
    }

    #[test]
    fn a_stale_row_keeps_its_percentiles_and_is_never_a_zero_gap() {
        let cache = GapStatsCache::new(
            std::time::Duration::from_secs(60),
            100,
            std::time::Duration::from_secs(30 * 86_400),
        );
        let r = display(41.0, 500);
        let stat = cache.classify(Some(&to_gap_row(&r)));
        assert_eq!(
            stat_view(&stat),
            GapStatView {
                status: "unknown",
                unknown_reason: Some("stale")
            }
        );
        let v = row_view(&r);
        assert_eq!(v.p1_pct, "-14.44");
        assert_eq!(v.age_secs, 41 * 86_400);
        let verdict = verdict_view(&GapVerdict::Unknown(UnknownReason::Stale));
        assert_eq!(verdict.worst_case, None, "unknown is never priced");
    }

    #[test]
    fn verdicts_carry_money_rounded_and_their_tail() {
        let v = verdict_view(&GapVerdict::Breach(GapBudget {
            worst_case: d("2107.123"),
            budget: d("1610.70"),
            tail: GapTail::DownsideStandInForShort,
        }));
        assert_eq!(v.verdict, "breach");
        assert_eq!(v.worst_case.as_deref(), Some("2107.12"));
        assert_eq!(v.tail, Some("downside_stand_in_for_short"));
        assert_eq!(
            verdict_view(&GapVerdict::NotApplicable).verdict,
            "not_applicable"
        );
    }

    #[test]
    fn the_summary_counts_each_reason_and_the_oldest_row() {
        let known = (stat_view(&GapStat::NotApplicable), None);
        let items = vec![
            (
                GapStatView {
                    status: "known",
                    unknown_reason: None,
                },
                Some(row_view(&display(2.0, 500))),
            ),
            (unknown_stat("no_row"), None),
            (unknown_stat("stale"), Some(row_view(&display(41.0, 500)))),
            (
                unknown_stat("too_few_samples"),
                Some(row_view(&display(1.0, 9))),
            ),
            known,
        ];
        let s = summarize(&items);
        assert_eq!(
            (s.known, s.no_row, s.stale, s.too_few_samples),
            (1, 1, 1, 1)
        );
        assert_eq!(s.oldest_age_secs, Some(41 * 86_400));
    }
}
