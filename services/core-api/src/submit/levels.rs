//! The ticket's suggested bracket levels (operator, 2026-10-09: "for bracket
//! orders, is it possible to send it to the trading analyst to get pricing
//! recommendations for stoploss/take profit"; rule-based first, the analyst
//! next).
//!
//! `GET /market/levels/{instrument_id}?side=buy|sell&entry=<price>` answers a
//! stop `LEVELS_ATR_MULT` ATR(14)s from the operator's entry and a target
//! `LEVELS_REWARD_MULT` times that risk past it ([`trade_idea::levels`]), from
//! the instrument's split-adjusted Alpaca daily bars
//! ([`TradingClient::daily_bars`]), with the instrument's overnight-gap tails
//! beside them when the gap statistics know it.
//!
//! A read. It places, cancels and changes nothing, and nothing on the order
//! path reads it: the ticket fills its take-profit and stop-loss fields from
//! the answer only when the operator asks, and the operator's own Review and
//! Submit send the order, which the risk engine judges as any other.
//!
//! Its one broker call is paced like every other, and its answer is kept for
//! the rest of the session phase ([`LevelsCache`]): daily bars change once a
//! day, so a second ask for the same symbol costs no call.
//!
//! [`TradingClient::daily_bars`]: crate::submit::alpaca::TradingClient::daily_bars

use std::collections::HashMap;
use std::str::FromStr;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::{Extension, Json};
use contracts::idea::Direction;
use contracts::registry::AssetClass;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::risk::gap_stats::GapStat;
use crate::submit::alpaca::DailyBar;
use crate::submit::gap_check;
use crate::submit::SubmitState;

/// Wilder's period. The gate's noise-stop check and idea-scout's context
/// facts use ATR(14) too.
pub const ATR_PERIOD: usize = 14;

/// The tunables, read once at boot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelsConfig {
    /// `LEVELS_ATR_MULT`, default 1.0: the stop's distance in ATRs. At least
    /// the gate's `noise_stop_atr_fraction` (0.5), so a suggested stop is
    /// never one the idea gate would flag as noise; at most 5.
    pub atr_mult: Decimal,
    /// `LEVELS_REWARD_MULT`, default 2.0: the target's distance in risks. At
    /// least the gate's `min_risk_reward` (1.5); at most 10.
    pub reward_mult: Decimal,
    /// `LEVELS_BARS_LOOKBACK`, default 80, idea-scout's `IDEA_BARS_LOOKBACK`
    /// default, so the two ATRs smooth over the same sessions. 15 to 500.
    pub lookback: u32,
}

impl LevelsConfig {
    pub fn from_env() -> Result<Self, String> {
        let var = |k: &str| std::env::var(k).ok();
        Self::parse(
            var("LEVELS_ATR_MULT").as_deref(),
            var("LEVELS_REWARD_MULT").as_deref(),
            var("LEVELS_BARS_LOOKBACK").as_deref(),
        )
    }

    /// Unset or blank takes the default; anything else must parse and sit in
    /// range, or boot fails naming it.
    pub fn parse(
        atr_mult: Option<&str>,
        reward_mult: Option<&str>,
        lookback: Option<&str>,
    ) -> Result<Self, String> {
        let gate = trade_idea::IdeaGateConfig::default();
        let decimal =
            |name: &str, raw: Option<&str>, default: Decimal, lo: Decimal, hi: Decimal| match raw
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                None => Ok(default),
                Some(s) => match Decimal::from_str(s) {
                    Ok(v) if v >= lo && v <= hi => Ok(v),
                    _ => Err(format!("{name}={s:?} is not a number from {lo} to {hi}")),
                },
            };
        let atr_mult = decimal(
            "LEVELS_ATR_MULT",
            atr_mult,
            Decimal::ONE,
            gate.noise_stop_atr_fraction,
            Decimal::from(5),
        )?;
        let reward_mult = decimal(
            "LEVELS_REWARD_MULT",
            reward_mult,
            Decimal::TWO,
            gate.min_risk_reward,
            Decimal::TEN,
        )?;
        let lookback = match lookback.map(str::trim).filter(|s| !s.is_empty()) {
            None => 80,
            Some(s) => match s.parse::<u32>() {
                Ok(v) if (ATR_PERIOD as u32 + 1..=500).contains(&v) => v,
                _ => {
                    return Err(format!(
                        "LEVELS_BARS_LOOKBACK={s:?} is not a whole number from {} to 500",
                        ATR_PERIOD + 1
                    ))
                }
            },
        };
        Ok(Self {
            atr_mult,
            reward_mult,
            lookback,
        })
    }
}

/// One symbol's bars, kept for the session phase they were read in.
struct CachedBars {
    key: PhaseKey,
    at: Instant,
    bars: Vec<DailyBar>,
    feed_refused: bool,
}

/// Today's Eastern date, and whether its regular session can still add to
/// today's bar. Bars read under one key stay right until the key changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhaseKey {
    pub today: i32,
    pub session_open: bool,
}

/// How long after the close today's bar still counts as open: trades are
/// reported up to 10 s late, the closing cross prints at 16:00:00.x, and
/// Alpaca recomputes a bar 30 s after its minute. After-hours trades do not
/// move a daily bar's OHLC (they carry excluded sale conditions), so past
/// this the bar is final.
const CLOSE_SETTLE_NS: i64 = 120 * 1_000_000_000;

impl PhaseKey {
    pub fn at(now_ns: i64) -> Option<Self> {
        use common::session::{
            is_us_regular_hours, us_session_date, us_session_phase, UsSessionPhase,
        };
        Some(Self {
            today: us_session_date(now_ns)?,
            session_open: matches!(
                us_session_phase(now_ns),
                UsSessionPhase::PreMarket | UsSessionPhase::Regular
            ) || is_us_regular_hours(now_ns - CLOSE_SETTLE_NS),
        })
    }
}

/// An upper bound on any answer's age, whatever the phase key says.
const MAX_BARS_AGE: Duration = Duration::from_secs(6 * 3_600);
/// Symbols kept. A ticket asks for a handful a day; past this the cache is
/// emptied rather than grown.
const MAX_SYMBOLS: usize = 256;

/// Daily bars per symbol, shared by every caller. One lock is held across a
/// read, so two tabs asking for one symbol make one broker call; another
/// symbol's ask waits behind it, which is acceptable for a click.
pub struct LevelsState {
    pub cfg: LevelsConfig,
    entries: Mutex<HashMap<String, CachedBars>>,
}

impl LevelsState {
    pub fn new(cfg: LevelsConfig) -> Self {
        Self {
            cfg,
            entries: Mutex::new(HashMap::new()),
        }
    }
}

/// The completed sessions in `bars` (oldest first), newest `lookback` of
/// them. Today's bar is left out while today's regular session can still
/// move it: a partial day's range would shrink the ATR.
pub fn completed_bars(bars: &[DailyBar], key: PhaseKey, lookback: u32) -> Vec<DailyBar> {
    let done: Vec<DailyBar> = bars
        .iter()
        .copied()
        .filter(|b| {
            b.session_date < key.today || (b.session_date == key.today && !key.session_open)
        })
        .collect();
    let skip = done.len().saturating_sub(lookback as usize);
    done[skip..].to_vec()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelsQuery {
    pub side: String,
    pub entry: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LevelsGap {
    /// Signed percentages: 1% of overnight gaps opened at or below `p1_pct`,
    /// 1% at or above `p99_pct`.
    pub p1_pct: String,
    pub p99_pct: Option<String>,
    pub sample_count: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LevelsView {
    pub instrument_id: String,
    pub side: &'static str,
    pub entry: String,
    pub checked_at_ns: i64,
    /// False when no levels can be suggested; `unavailable_reason` says why.
    pub available: bool,
    pub unavailable_reason: Option<String>,
    /// ATR(14), 4 places; the levels use it unrounded.
    pub atr14: Option<String>,
    /// Completed daily bars the ATR was smoothed over, and the newest one's
    /// session date (YYYY-MM-DD, Eastern).
    pub bars_used: usize,
    pub bars_through: Option<String>,
    /// The tape the bars were asked from (`sip`/`iex`), null for the
    /// account's default; `bars_feed_refused` names a pinned feed Alpaca
    /// refused, in which case these are the default's bars.
    pub bars_feed: Option<&'static str>,
    pub bars_feed_refused: Option<&'static str>,
    pub atr_mult: String,
    pub reward_mult: String,
    pub stop: Option<String>,
    pub target: Option<String>,
    /// Per share, recomputed from the rounded prices.
    pub risk_per_unit: Option<String>,
    pub reward_per_unit: Option<String>,
    /// reward / risk, 2 places, rounded toward zero: never shown above the
    /// real value.
    pub risk_reward: Option<String>,
    /// The stop's distance from the entry, % of the entry, 2 places.
    pub stop_distance_pct: Option<String>,
    /// Present only when the gate's own rules trust the statistic.
    pub gap: Option<LevelsGap>,
    /// `no_row` | `too_few_samples` | `stale` | `marketdata_unavailable`.
    pub gap_unknown_reason: Option<&'static str>,
    /// The adverse 1%-tail gap (p1 for a buy, p99 for a sell) is farther
    /// than the stop: a gap open like it would fill the stop well past its
    /// price. A bracket's stop protects against moves, not gaps.
    pub gap_wider_than_stop: bool,
}

fn refuse(
    status: StatusCode,
    error: &'static str,
    outcome: &'static str,
) -> Box<axum::response::Response> {
    metrics::counter!("levels_requests_total", "outcome" => outcome).increment(1);
    Box::new((status, Json(serde_json::json!({ "error": error }))).into_response())
}

pub async fn market_levels(
    State(st): State<SubmitState>,
    Extension(levels): Extension<std::sync::Arc<LevelsState>>,
    Path(instrument_id): Path<String>,
    Query(q): Query<LevelsQuery>,
) -> axum::response::Response {
    match compute(&st, &levels, &instrument_id, &q.side, &q.entry).await {
        Ok(c) => {
            let outcome = if c.view.available {
                "ok"
            } else {
                "unavailable"
            };
            metrics::counter!("levels_requests_total", "outcome" => outcome).increment(1);
            Json(c.view).into_response()
        }
        Err(refused) => *refused,
    }
}

/// What one suggestion was computed from, beside the answer itself: the
/// "Ask the analyst" route (`crate::analyst`) hands the same facts to the
/// analyst that the rule-based answer came from.
pub struct Computed {
    pub view: LevelsView,
    pub symbol: Option<String>,
    pub direction: Direction,
    pub entry: Decimal,
    /// The completed daily bars, oldest first.
    pub bars: Vec<DailyBar>,
    pub atr: Option<Decimal>,
    /// `(p1, p99, samples)` when the gate trusts the instrument's gap row.
    pub gap: Option<(Decimal, Option<Decimal>, i32)>,
}

/// The suggestion for `instrument_id`, `side` and `entry`, or the refusal to
/// answer (an unknown instrument, a crypto pair, a bad side or entry, a
/// failed bars read). An answer without levels says why in its view.
pub async fn compute(
    st: &SubmitState,
    levels: &LevelsState,
    instrument_id: &str,
    side_raw: &str,
    entry_raw: &str,
) -> Result<Computed, Box<axum::response::Response>> {
    let instrument_id = instrument_id.to_string();
    let Some(inst) = st.registry.instrument(&instrument_id) else {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "unknown_instrument",
            "unknown",
        ));
    };
    if inst.asset_class != AssetClass::UsEquity {
        // Alpaca takes no bracket on crypto, and the ticket offers none.
        return Err(refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_an_equity",
            "bad_request",
        ));
    }
    let (direction, side) = match side_raw {
        "buy" => (Direction::Long, "buy"),
        "sell" => (Direction::Short, "sell"),
        _ => {
            return Err(refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                "bad_side",
                "bad_request",
            ))
        }
    };
    let entry = match Decimal::from_str(entry_raw.trim()) {
        Ok(e) if e > Decimal::ZERO && trade_idea::tick_ok(e) => e.normalize(),
        _ => {
            return Err(refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                "bad_entry",
                "bad_request",
            ))
        }
    };
    let now_ns = common::time::now_unix_ns();
    let cfg = levels.cfg;
    let view = LevelsView {
        instrument_id: instrument_id.clone(),
        side,
        entry: entry.to_string(),
        checked_at_ns: now_ns,
        available: false,
        unavailable_reason: None,
        atr14: None,
        bars_used: 0,
        bars_through: None,
        bars_feed: None,
        bars_feed_refused: None,
        atr_mult: cfg.atr_mult.normalize().to_string(),
        reward_mult: cfg.reward_mult.normalize().to_string(),
        stop: None,
        target: None,
        risk_per_unit: None,
        reward_per_unit: None,
        risk_reward: None,
        stop_distance_pct: None,
        gap: None,
        gap_unknown_reason: None,
        gap_wider_than_stop: false,
    };
    let mut out = Computed {
        view,
        symbol: None,
        direction,
        entry,
        bars: Vec::new(),
        atr: None,
        gap: None,
    };
    let (Some(symbol), Some(key)) = (
        inst.venues.get("alpaca").map(|v| v.symbol.clone()),
        PhaseKey::at(now_ns),
    ) else {
        out.view.unavailable_reason = Some("no Alpaca symbol for this instrument".into());
        return Ok(out);
    };
    out.symbol = Some(symbol.clone());
    let view = &mut out.view;

    let (bars, feed_refused) = {
        let mut entries = levels.entries.lock().await;
        match entries.get(&symbol) {
            Some(c) if c.key == key && c.at.elapsed() < MAX_BARS_AGE => {
                (c.bars.clone(), c.feed_refused)
            }
            _ => match st.client.daily_bars(&symbol, cfg.lookback).await {
                Ok((bars, refused)) => {
                    if entries.len() >= MAX_SYMBOLS {
                        entries.clear();
                    }
                    entries.insert(
                        symbol.clone(),
                        CachedBars {
                            key,
                            at: Instant::now(),
                            bars: bars.clone(),
                            feed_refused: refused,
                        },
                    );
                    (bars, refused)
                }
                Err(e) => {
                    tracing::warn!(error = %e, symbol = %symbol, "suggested levels: daily bars read failed");
                    return Err(refuse(
                        StatusCode::BAD_GATEWAY,
                        "bars_unavailable",
                        "upstream_error",
                    ));
                }
            },
        }
    };
    let pinned = st.client.equity_quote_feed();
    if feed_refused {
        view.bars_feed_refused = pinned;
    } else {
        view.bars_feed = pinned;
    }

    let done = completed_bars(&bars, key, cfg.lookback);
    view.bars_used = done.len();
    view.bars_through = done
        .last()
        .and_then(|b| chrono::NaiveDate::from_num_days_from_ce_opt(b.session_date))
        .map(|d| d.to_string());
    let ohlc: Vec<trade_idea::levels::Ohlc> = done.iter().map(|b| b.ohlc).collect();
    let Some(atr) = trade_idea::levels::atr(&ohlc, ATR_PERIOD) else {
        view.unavailable_reason = Some(format!(
            "only {} completed daily bars ({} needed)",
            done.len(),
            ATR_PERIOD + 1
        ));
        out.bars = done;
        return Ok(out);
    };
    view.atr14 = Some(atr.round_dp(4).normalize().to_string());
    let s = match trade_idea::levels::suggest(direction, entry, atr, cfg.atr_mult, cfg.reward_mult)
    {
        Ok(s) => s,
        Err(e) => {
            view.unavailable_reason = Some(e.reason().into());
            out.bars = done;
            out.atr = Some(atr);
            return Ok(out);
        }
    };
    let stop_pct = s.risk / entry * Decimal::ONE_HUNDRED;
    view.available = true;
    view.stop = Some(s.stop.normalize().to_string());
    view.target = Some(s.target.normalize().to_string());
    view.risk_per_unit = Some(s.risk.normalize().to_string());
    view.reward_per_unit = Some(s.reward.normalize().to_string());
    view.risk_reward = Some(
        s.risk_reward
            .round_dp_with_strategy(2, RoundingStrategy::ToZero)
            .to_string(),
    );
    view.stop_distance_pct = Some(stop_pct.round_dp(2).to_string());

    let (gap, reason) = gap_for(st, &instrument_id).await;
    view.gap_wider_than_stop = gap
        .as_ref()
        .is_some_and(|g| adverse_gap_wider_than_stop(direction, g, stop_pct));
    view.gap = gap.as_ref().map(|g| LevelsGap {
        p1_pct: g.0.to_string(),
        p99_pct: g.1.map(|d| d.to_string()),
        sample_count: g.2,
    });
    view.gap_unknown_reason = reason;
    out.bars = done;
    out.atr = Some(atr);
    out.gap = gap;
    Ok(out)
}

/// `(p1, p99, samples)` when the gate's own rules trust the row, else why not.
async fn gap_for(
    st: &SubmitState,
    instrument_id: &str,
) -> (
    Option<(Decimal, Option<Decimal>, i32)>,
    Option<&'static str>,
) {
    let Some(md) = &st.marketdata_pool else {
        return (None, Some("marketdata_unavailable"));
    };
    let ids = [instrument_id.to_string()];
    let rows = match tokio::time::timeout(
        gap_check::BAR_READ_TIMEOUT,
        gap_check::fetch_gap_display_rows(md, &ids),
    )
    .await
    {
        Ok(Ok(rows)) => rows,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "suggested levels: gap statistics read failed");
            return (None, Some("marketdata_unavailable"));
        }
        Err(_) => {
            tracing::warn!("suggested levels: gap statistics read timed out");
            return (None, Some("marketdata_unavailable"));
        }
    };
    let row = rows.first().map(gap_check::to_gap_row);
    match st.gap_stats.classify(row.as_ref()) {
        GapStat::Known {
            p1_pct,
            p99_pct,
            sample_count,
        } => (Some((p1_pct, p99_pct, sample_count)), None),
        GapStat::Unknown(r) => (None, Some(r.wire())),
        GapStat::NotApplicable => (None, None),
    }
}

/// Whether the 1%-tail gap against `direction` is farther, in percent of the
/// price, than the stop: p1 (a fall) for a long, p99 (a rise) for a short.
pub fn adverse_gap_wider_than_stop(
    direction: Direction,
    gap: &(Decimal, Option<Decimal>, i32),
    stop_pct: Decimal,
) -> bool {
    match direction {
        Direction::Long => gap.0 < Decimal::ZERO && -gap.0 > stop_pct,
        Direction::Short => gap.1.is_some_and(|p99| p99 > stop_pct),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn bar(day: i32) -> DailyBar {
        DailyBar {
            session_date: day,
            ohlc: trade_idea::levels::Ohlc {
                high: dec!(2),
                low: dec!(1),
                close: dec!(1.5),
            },
        }
    }

    #[test]
    fn todays_bar_counts_only_once_its_regular_session_is_over() {
        let bars: Vec<DailyBar> = (100..=110).map(bar).collect();
        let open = PhaseKey {
            today: 110,
            session_open: true,
        };
        let closed = PhaseKey {
            today: 110,
            session_open: false,
        };
        assert_eq!(
            completed_bars(&bars, open, 80).last().unwrap().session_date,
            109
        );
        assert_eq!(
            completed_bars(&bars, closed, 80)
                .last()
                .unwrap()
                .session_date,
            110
        );
        // Newest `lookback` only, still oldest first.
        let last3: Vec<i32> = completed_bars(&bars, closed, 3)
            .iter()
            .map(|b| b.session_date)
            .collect();
        assert_eq!(last3, [108, 109, 110]);
    }

    #[test]
    fn the_phase_key_knows_the_regular_session_from_after_hours() {
        // 2026-10-09 (a Friday) at 14:00 and at 17:00 EDT.
        let regular = PhaseKey::at(1_791_568_800_000_000_000).unwrap();
        let after = PhaseKey::at(1_791_579_600_000_000_000).unwrap();
        assert!(regular.session_open);
        assert!(!after.session_open);
        assert_eq!(regular.today, after.today);
        // The close's late prints settle first: 16:01 is still open, 16:03
        // is not.
        assert!(
            PhaseKey::at(1_791_576_060_000_000_000)
                .unwrap()
                .session_open
        );
        assert!(
            !PhaseKey::at(1_791_576_180_000_000_000)
                .unwrap()
                .session_open
        );
    }

    #[test]
    fn config_takes_defaults_and_refuses_what_the_gate_would_not() {
        let d = LevelsConfig::parse(None, Some(" "), None).unwrap();
        assert_eq!(
            (d.atr_mult, d.reward_mult, d.lookback),
            (dec!(1), dec!(2), 80)
        );
        let c = LevelsConfig::parse(Some("1.5"), Some("3"), Some("40")).unwrap();
        assert_eq!(
            (c.atr_mult, c.reward_mult, c.lookback),
            (dec!(1.5), dec!(3), 40)
        );
        // Tighter than the gate's noise floor, below its R:R floor, junk, and
        // too few bars for an ATR(14).
        for (k, r, n) in [
            (Some("0.4"), None, None),
            (None, Some("1.4"), None),
            (Some("abc"), None, None),
            (None, None, Some("14")),
            (None, None, Some("-1")),
        ] {
            assert!(LevelsConfig::parse(k, r, n).is_err(), "{k:?} {r:?} {n:?}");
        }
    }

    #[test]
    fn a_gap_warning_reads_the_tail_against_the_side() {
        let gap = (dec!(-3.1), Some(dec!(2.8)), 700);
        assert!(adverse_gap_wider_than_stop(
            Direction::Long,
            &gap,
            dec!(1.2)
        ));
        assert!(!adverse_gap_wider_than_stop(
            Direction::Long,
            &gap,
            dec!(3.5)
        ));
        assert!(adverse_gap_wider_than_stop(
            Direction::Short,
            &gap,
            dec!(2.5)
        ));
        assert!(!adverse_gap_wider_than_stop(
            Direction::Short,
            &gap,
            dec!(2.9)
        ));
        // No p99 in the row: nothing claimed for a short.
        assert!(!adverse_gap_wider_than_stop(
            Direction::Short,
            &(dec!(-3.1), None, 700),
            dec!(0.1)
        ));
    }
}
