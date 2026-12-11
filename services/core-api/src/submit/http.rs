//! The order-intake HTTP surface: the write side of the one order path. Each
//! handler sources a MarketContext (inline Alpaca REST), runs the pure risk
//! engine, and only on Accept places the order (paced). Rejections are recorded
//! to the audit table AND fanned out on oms.rejections.v1. Auth is stubbed here
//! — slice F adds MFA/CSRF in front of these routes.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use rust_decimal::Decimal;
use serde_json::json;
use std::str::FromStr;

use bus::Producer;
use contracts::registry::{AssetClass, Registry};

use crate::risk::asset::AssetCache;
use crate::risk::context::{MarketContext, RiskLimits};
use crate::risk::decision::Decision;
use crate::risk::request::{OrderRequest, SyntheticOpen, SyntheticRefusal};
use crate::risk::validate::evaluate;
use crate::submit::gap_gate::{GateOutcome, GateUnknown};
use crate::submit::{
    alpaca::TradingClient, client_id, close, context, db, order, quote_cache, reject,
};

#[derive(Clone)]
pub struct SubmitState {
    pub pool: sqlx::PgPool,
    pub client: Arc<TradingClient>,
    pub producer: Arc<Producer>,
    pub registry: Arc<Registry>,
    pub limits: RiskLimits,
    pub max_quote_age_ns: i64,
    /// Short-TTL cache of per-asset broker facts: the `shortable` flag for
    /// the shortability gate (short-trading-design.md, slice 4) and the
    /// listing for the unregistered-equity opening gate (PLAN A3).
    pub assets: Arc<AssetCache>,
    /// `SUBMIT_DYNAMIC_EQUITIES`: whether an operator may open an equity
    /// outside `instruments.yaml` (DECISIONS 20). Off in base.
    pub dynamic_equities: bool,
    /// `BOT_FOLLOWED_EQUITIES`: whether the service principal may open a
    /// followed equity (DECISIONS 23). Off in base; armed only on the paper
    /// host.
    pub bot_followed_equities: bool,
    /// Read side of the gateway's streaming last-value quote cache
    /// (`submit::quote_cache`). `None` when no `REDIS_URL` is configured or the
    /// connection could not be established at startup — the order path then
    /// behaves exactly as it did before, on Alpaca's REST quote alone.
    pub quote_cache: Option<redis::aio::MultiplexedConnection>,
    /// Overnight gap statistics, read through a TTL cache (`F-11`).
    pub gap_stats: Arc<crate::risk::gap_stats::GapStatsCache>,
    /// Read-only pool for the MARKETDATA database, where `instrument_gap_stats`
    /// lives. Separate from `pool` because the marketdata spine is a different
    /// instance -- their sqlx migration sets collide. `None` disables the gap
    /// check entirely, which is a supported configuration: the check degrades
    /// to Unknown, which allows the order.
    pub marketdata_pool: Option<sqlx::PgPool>,
    /// The broker's account-wide open orders, cached briefly and shared by
    /// every `GET /orders/working` caller; invalidated by every placement
    /// (`submit::open_orders_cache`, #154).
    pub open_orders: Arc<crate::submit::open_orders_cache::OpenOrdersCache>,
    /// The daily-loss budget the gap risk is measured against, as a percentage.
    ///
    /// DEVIATION from the design, recorded deliberately: the design says this
    /// comes from the ordering spec's `Risk.daily_loss_kill_pct`, but core-api's
    /// submit path has no spec-by-strategy_id lookup today, and adding one to
    /// the order path is a larger change than this slice should carry. A
    /// platform-level percentage is strictly more conservative when it is lower
    /// than a spec's own, and the per-spec value is a follow-up.
    pub overnight_gap_kill_pct: rust_decimal::Decimal,
}

pub fn router(state: SubmitState) -> Router {
    Router::new()
        .route(
            "/orders",
            post(place).get(crate::submit::orders::list_orders),
        )
        .route(
            "/orders/working",
            get(crate::submit::working::working_orders),
        )
        .route(
            "/orders/working/cancel",
            post(crate::submit::working::cancel_working_order),
        )
        .route("/positions/{instrument_id}/close", post(close_position))
        .route(
            "/positions/{instrument_id}/cancel-orders",
            post(cancel_orders_for_instrument),
        )
        .route("/positions", get(positions))
        .route("/positions/ledger", get(ledger_positions))
        // Gap #1. Its own cache, built here so no `SubmitState` literal
        // changes; static path, no clash with `/positions/{id}/...`.
        .route(
            "/positions/protection",
            get(crate::submit::protection_view::position_protection).layer(axum::Extension(
                std::sync::Arc::new(crate::submit::protection_view::ProtectionCache::new(
                    crate::submit::protection_view::ProtectionViewConfig::from_env(),
                )),
            )),
        )
        .route("/account/equity", get(account_equity))
        .route("/account/summary", get(account_summary))
        .route("/account/portfolio-history", get(portfolio_history))
        .route("/account/pnl", get(account_pnl))
        // The ticket's quote strip: the risk engine's own touch, cached and
        // shared (`submit::quote_view`). Humans only: no bot reads it.
        .merge(
            Router::new()
                .route(
                    "/market/quote/{instrument_id}",
                    get(crate::submit::quote_view::market_quote),
                )
                .layer(axum::Extension(std::sync::Arc::new(
                    crate::submit::quote_view::QuoteViewCache::new(
                        crate::submit::quote_view::QuoteViewConfig::from_env(),
                    ),
                )))
                .layer(axum::middleware::from_fn(
                    crate::ideas::guard::require_human,
                )),
        )
        // The ticket's suggested bracket levels (`submit::levels`): daily
        // bars, one paced read per symbol per session phase. Humans only.
        // LEVELS_* are read here, at boot; a bad value stops core-api
        // starting rather than suggesting levels from a typo.
        // "Ask the analyst" (DECISIONS 24) shares those bars: it queues the
        // same computation's facts for agent-runner's levels worker. It
        // refuses with `analyst_off` unless LEVELS_ANALYST_ENABLED.
        .merge(
            Router::new()
                .route(
                    "/market/levels/{instrument_id}",
                    get(crate::submit::levels::market_levels),
                )
                .route(
                    "/market/levels/{instrument_id}/analyst",
                    axum::routing::post(crate::analyst::http::create),
                )
                .layer(axum::Extension(std::sync::Arc::new(
                    crate::submit::levels::LevelsState::new(
                        crate::submit::levels::LevelsConfig::from_env()
                            .unwrap_or_else(|e| panic!("{e}")),
                    ),
                )))
                .layer(axum::Extension(crate::analyst::AnalystState {
                    pool: state.pool.clone(),
                    cfg: std::sync::Arc::new(crate::analyst::AnalystConfig::from_env()),
                }))
                .layer(axum::middleware::from_fn(
                    crate::ideas::guard::require_human,
                )),
        )
        // Gap #20, part 1: read-only overnight-gap visibility.
        .route(
            "/risk/overnight-gap/stats",
            get(crate::submit::gap_check::overnight_gap_stats),
        )
        .route(
            "/risk/overnight-gap/positions",
            get(crate::submit::gap_check::overnight_gap_positions),
        )
        // Gap #11: one paced broker read, on demand, humans only (the
        // service token never asks). The list itself is pool-only, mounted
        // outside the arm (`submissions::router`).
        .merge(
            Router::new()
                .route(
                    "/orders/submissions/{client_order_id}/broker",
                    get(crate::submit::submissions::broker_lookup),
                )
                .layer(axum::Extension(
                    crate::submit::submissions::SubmissionSettle(
                        crate::submit::submissions::settle_or_default(),
                    ),
                ))
                .layer(axum::middleware::from_fn(
                    crate::ideas::guard::require_human,
                )),
        )
        .with_state(state)
}

/// One broker position for `GET /positions`. The account-wide broker truth
/// (principle 9).
///
/// The valuation fields (gap #25) are the broker's own figures at its own last
/// price, as decimal strings with the broker's scale. Each is JSON `null` when
/// the broker omits it, never `"0"`. They are additive, and bot-runtime and
/// idea-scout read only the first three fields.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct PositionView {
    pub instrument_id: String,
    pub qty: String,
    pub avg_price: String,
    /// `long`, `short`, or the broker's newer token.
    pub side: Option<String>,
    pub market_value: Option<String>,
    pub cost_basis: Option<String>,
    pub unrealized_pl: Option<String>,
    /// A fraction of cost basis, as the broker sends it.
    pub unrealized_plpc: Option<String>,
    pub current_price: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct EquityView {
    pub equity: String,
    pub last_equity: String,
}

/// `GET /account/summary` (gap #24): whether the broker will let this
/// account trade, and what it can spend. Money as decimal strings with the
/// broker's scale; optional broker fields are JSON `null` when absent, never
/// zero or false. Account-wide (principle 9).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AccountSummaryView {
    pub status: String,
    pub crypto_status: Option<String>,
    pub currency: Option<String>,
    pub equity: String,
    pub last_equity: String,
    pub cash: String,
    pub buying_power: String,
    pub regt_buying_power: Option<String>,
    pub daytrading_buying_power: Option<String>,
    pub non_marginable_buying_power: Option<String>,
    pub multiplier: String,
    pub shorting_enabled: bool,
    pub pattern_day_trader: Option<bool>,
    pub daytrade_count: Option<i64>,
    pub trading_blocked: bool,
    pub account_blocked: bool,
    pub transfers_blocked: bool,
    pub trade_suspended_by_user: bool,
}

/// One instrument's net position **as the Postgres ledger computes it** —
/// `Σ filled buys − Σ filled sells` over `oms_orders`
/// (`submit::db::net_position`).
///
/// This is the number `POST /positions/{instrument_id}/close` actually acts
/// on (`close_position` below reads exactly that function), which is why it
/// is exposed separately from `GET /positions` (broker truth) and from the
/// gateway's Redis running net. All three can disagree — spec finding I3 —
/// and a UI that renders a Close affordance must show the operator the
/// number the server will use, not whichever one it happened to have.
///
/// Broker `qty_available` also participates in capping the close size
/// (`close::closeable_side_qty`), but it is not this number.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LedgerPositionView {
    pub instrument_id: String,
    pub net_qty: String,
}

/// The **optional** body of `POST /positions/{instrument_id}/close`.
///
/// Every field is optional with a serde default, and unknown fields are
/// ignored, so the two pre-existing callers keep working unchanged: the legacy
/// React client sends no body and no `Content-Type` at all
/// (`web/src/api/orders.ts:25` — `web/` was deleted in SP5; last state at
/// commit `be6220a`), and the MCP server sends `{}`
/// (`services/mcp-server/src/server.rs:307-313`). Under axum 0.8's
/// `OptionalFromRequest` for `Json` (`axum-0.8.9/src/json.rs:116-136`), a
/// missing `Content-Type` yields `None` and never a rejection.
///
/// **Why this exists (finding B4-C1).** Without a caller-supplied key the close
/// order's `client_order_id` is always server-minted, so the
/// `ON CONFLICT (client_order_id) DO NOTHING` dedup (`submit/db.rs:41-43`) can
/// never fire and every retry places a second real order. On a LONG that is
/// incidentally harmless — the broker's `held_for_orders` drives
/// `qty_available` to zero and the second attempt 409s. On a **SHORT** it is
/// used to be catastrophic: `close::closeable_side_qty` left the cover
/// unclamped by `qty_available`, sizing from the ledger, which does not move
/// until the cover *fills* — so two covers inside that window each bought the
/// full short and left the position **long by the same size**, with no
/// protective legs. Neither the risk engine (its only net-position rule blocks
/// a *sell* below zero, `risk/validate.rs:245-246`, not a *buy* above zero) nor
/// Alpaca (no position left to reserve) stopped it.
///
/// That hazard was reproduced live on 2026-08-05 and then **fixed at the
/// source**: the cover is now clamped to `min(abs(ledger), abs(qty_available))`,
/// so a stale ledger can no longer size an order against a position the broker
/// has already released. See
/// `docs/verification/2026-08-05-b4c1-double-close-short.md`.
///
/// This key remains the right idea regardless — it is the difference between a
/// second attempt refused as a duplicate and a second attempt that is a
/// separate real order which merely happens to size to zero. Defence in depth,
/// not a substitute for the clamp.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
pub(crate) struct CloseRequest {
    #[serde(default)]
    pub client_order_id: Option<String>,
    /// Cancel this instrument's resting orders before closing, INSIDE the
    /// instrument lock the close already holds (#168).
    ///
    /// `#[serde(default)]`, so every caller that predates this field — the MCP
    /// server's `json!({})`, web-ui, an operator's `curl`, a bodyless POST —
    /// is byte-identical on the wire and behaves exactly as before.
    ///
    /// It exists because a crypto exit needs a cancel first (a resting
    /// stop_limit reserves the whole position, R-BL10) and `bot-runtime` used
    /// to get it by calling `/cancel-orders` separately. That route takes no
    /// lock, so between the two calls the lock was free, the protection row
    /// had just been re-armed and the balance had just been released — and the
    /// sweep armed a mid-close position through that gap on 2026-09-16.
    #[serde(default)]
    pub cancel_resting: bool,
}

/// Render `db::net_positions`' rows to the wire view. `net_qty` is the
/// `Decimal`'s own string form — scale preserved, never rounded, never a
/// float (CLAUDE.md principle #4).
pub(crate) fn map_ledger_positions(rows: Vec<(String, Decimal)>) -> Vec<LedgerPositionView> {
    rows.into_iter()
        .map(|(instrument_id, net)| LedgerPositionView {
            instrument_id,
            net_qty: net.to_string(),
        })
        .collect()
}

/// [`map_positions_reporting`]'s rows alone, for the tests.
#[cfg(test)]
pub(crate) fn map_positions(
    raw: Vec<(
        crate::submit::alpaca::BrokerPosition,
        crate::submit::alpaca::BrokerPositionValuation,
    )>,
    registry: &Registry,
) -> Vec<PositionView> {
    map_positions_reporting(raw, registry).0
}

/// The response header naming the broker symbols `GET /positions` left out
/// (gap #25): comma-separated, empty when none. A header rather than a body
/// field, so the array bot-runtime and idea-scout parse is unchanged. It lets
/// an account-wide total say it is incomplete instead of quietly being so.
pub const UNMAPPED_HEADER: &str = "x-positions-unmapped";

/// Map broker-truth positions to the wire view, resolving each Alpaca symbol
/// to its canonical instrument id and re-validating qty/avg_price are real
/// decimals (LESSONS: parse to decimals at the boundary). An unmapped symbol
/// or a non-decimal field is skipped (logged + metered), never fails the
/// whole batch — the same resilient-per-element posture as
/// `alpaca::parse_cancel_all`. The skipped broker symbols are returned too,
/// for [`UNMAPPED_HEADER`].
pub(crate) fn map_positions_reporting(
    raw: Vec<(
        crate::submit::alpaca::BrokerPosition,
        crate::submit::alpaca::BrokerPositionValuation,
    )>,
    registry: &Registry,
) -> (Vec<PositionView>, Vec<String>) {
    let mut skipped = Vec::new();
    let views = raw
        .into_iter()
        .filter_map(|(p, v)| {
            let symbol = p.symbol.clone();
            let view = map_one(p, v, registry);
            if view.is_none() {
                skipped.push(symbol);
            }
            view
        })
        .collect();
    (views, skipped)
}

fn map_one(
    p: crate::submit::alpaca::BrokerPosition,
    v: crate::submit::alpaca::BrokerPositionValuation,
    registry: &Registry,
) -> Option<PositionView> {
    let opt = |d: Option<Decimal>| d.map(|d| d.to_string());
    let Some(instrument_id) =
        registry.resolve_broker("alpaca", &p.symbol, p.asset_class.as_deref())
    else {
        tracing::warn!(symbol = %p.symbol, "list_positions: unmapped alpaca symbol; skipping");
        metrics::counter!("bot_positions_unmapped_total").increment(1);
        return None;
    };
    let qty = Decimal::from_str(&p.qty).ok()?;
    let avg_price = Decimal::from_str(&p.avg_entry_price).ok()?;
    Some(PositionView {
        instrument_id: instrument_id.to_string(),
        qty: qty.to_string(),
        avg_price: avg_price.to_string(),
        side: v.side,
        market_value: opt(v.market_value),
        cost_basis: opt(v.cost_basis),
        unrealized_pl: opt(v.unrealized_pl),
        unrealized_plpc: opt(v.unrealized_plpc),
        current_price: opt(v.current_price),
    })
}

/// Validate + normalize the account snapshot's decimal fields. `None` on a
/// non-decimal field (vendor garbage) — the caller degrades to a 502, never
/// a silently-wrong equity number.
pub(crate) fn map_equity(acct: crate::submit::alpaca::BrokerAccount) -> Option<EquityView> {
    let equity = Decimal::from_str(&acct.equity).ok()?;
    let last_equity = Decimal::from_str(&acct.last_equity).ok()?;
    Some(EquityView {
        equity: equity.to_string(),
        last_equity: last_equity.to_string(),
    })
}

/// Total: the SDK has already refused a non-decimal money field, so a bad
/// frame fails the whole `get_account_summary` call instead of reaching here.
pub(crate) fn map_account_summary(
    s: crate::submit::alpaca::BrokerAccountSummary,
) -> AccountSummaryView {
    let opt = |d: Option<Decimal>| d.map(|d| d.to_string());
    AccountSummaryView {
        status: s.status,
        crypto_status: s.crypto_status,
        currency: s.currency,
        equity: s.equity.to_string(),
        last_equity: s.last_equity.to_string(),
        cash: s.cash.to_string(),
        buying_power: s.buying_power.to_string(),
        regt_buying_power: opt(s.regt_buying_power),
        daytrading_buying_power: opt(s.daytrading_buying_power),
        non_marginable_buying_power: opt(s.non_marginable_buying_power),
        multiplier: s.multiplier,
        shorting_enabled: s.shorting_enabled,
        pattern_day_trader: s.pattern_day_trader,
        daytrade_count: s.daytrade_count,
        trading_blocked: s.trading_blocked,
        account_blocked: s.account_blocked,
        transfers_blocked: s.transfers_blocked,
        trade_suspended_by_user: s.trade_suspended_by_user,
    }
}

async fn positions(State(st): State<SubmitState>) -> axum::response::Response {
    match st.client.list_positions_valued().await {
        Ok(raw) => {
            let (views, skipped) = map_positions_reporting(raw, &st.registry);
            let mut resp = (StatusCode::OK, Json(views)).into_response();
            // Broker symbols are [A-Z0-9./]; anything a header cannot carry
            // still counts, as "?".
            let names: Vec<&str> = skipped
                .iter()
                .map(|s| {
                    if s.bytes().all(|b| b.is_ascii_graphic() && b != b',') {
                        s.as_str()
                    } else {
                        "?"
                    }
                })
                .collect();
            if let Ok(v) = axum::http::HeaderValue::from_str(&names.join(",")) {
                resp.headers_mut().insert(UNMAPPED_HEADER, v);
            }
            resp
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("list_positions: {e}")),
    }
}

/// `GET /positions/ledger` — read-only. Every instrument with a non-zero net
/// filled position in the OMS ledger.
///
/// `db::net_positions` already excludes zero nets in SQL (`HAVING ... <> 0`),
/// so a flat book returns `[]`, not a list of zeros. Additive: a new route
/// over a function the admin flatten-all sweep already uses. No migration.
async fn ledger_positions(State(st): State<SubmitState>) -> axum::response::Response {
    match db::net_positions(&st.pool).await {
        Ok(rows) => (StatusCode::OK, Json(map_ledger_positions(rows))).into_response(),
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("net_positions: {e}"),
        ),
    }
}

async fn account_equity(State(st): State<SubmitState>) -> axum::response::Response {
    match st.client.get_account().await {
        Ok(acct) => match map_equity(acct) {
            Some(view) => (StatusCode::OK, Json(view)).into_response(),
            None => err(
                StatusCode::BAD_GATEWAY,
                "get_account: non-decimal equity fields".into(),
            ),
        },
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("get_account: {e}")),
    }
}

/// `GET /account/summary` — see [`AccountSummaryView`]. A broker failure is a
/// 502, never zeros or "not blocked".
async fn account_summary(State(st): State<SubmitState>) -> axum::response::Response {
    match st.client.get_account_summary().await {
        Ok(s) => (StatusCode::OK, Json(map_account_summary(s))).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("get_account: {e}")),
    }
}

/// `GET /account/pnl` — the provenance behind the account panel's headline
/// figures (`F-14`): realized P&L per instrument, plus the un-attributable
/// broker costs already being recorded.
///
/// Reads the LEDGER, not the vendor. Every fill that moved this account is
/// already in `oms_orders` — externally placed orders included, which migration
/// `0015` keeps as `origin = 3` precisely because they moved it — so this makes
/// no outbound broker call and costs no rate-limit budget. See
/// `crate::account_pnl` for why paging Alpaca's `FILL` activities instead would
/// be a second source of truth for facts we hold.
///
/// A read failure is a 500 carrying the reason, never an empty breakdown: an
/// empty account and an unreadable one must not render identically (SP3 B5).
async fn account_pnl(State(st): State<SubmitState>) -> axum::response::Response {
    match crate::account_pnl::fetch(&st.pool).await {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("account_pnl: {e}"),
        ),
    }
}

/// `GET /account/portfolio-history?period=&timeframe=` — proxies Alpaca's
/// `GET /v2/account/portfolio/history` verbatim. Display-only chart telemetry;
/// the vendor JSON is passed through as-is rather than parsed into decimals
/// (money is never a float, and this is never an execution input).
#[derive(Debug, serde::Deserialize)]
struct PortfolioHistoryQuery {
    period: Option<String>,
    timeframe: Option<String>,
}

async fn portfolio_history(
    State(st): State<SubmitState>,
    axum::extract::Query(q): axum::extract::Query<PortfolioHistoryQuery>,
) -> axum::response::Response {
    match st
        .client
        .get_portfolio_history(q.period.as_deref(), q.timeframe.as_deref())
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("portfolio_history: {e}")),
    }
}

/// Symbol-scoped cancel: `POST /positions/{instrument_id}/cancel-orders`
/// touches ONLY that one instrument's resting orders. The mechanics live in
/// `submit::cancel_scope`, shared with the admin panic sweep so the two can
/// never drift — read that module's doc before changing anything here,
/// especially the slashed-vs-slashless symbol rule.
///
/// Returns **200 even when `failed > 0`**: the operator needs the counts, and a
/// partial cancel is not a server error. A non-zero `failed` is an error state
/// for the caller to render.
/// Cancel every open order for one instrument, and forget any protective stop
/// among them so the sweep re-arms the position it guarded.
///
/// Extracted from [`cancel_orders_for_instrument`] so `close_position` can use
/// the SAME implementation for its pre-close cancel. Two copies would be two
/// chances to forget the `clear_canceled_protection` half — and forgetting it
/// leaves a live position with a recorded-but-dead stop and nothing looking for
/// it, which is worse than not cancelling at all.
///
/// Returns the full tally, `failed` included — web-ui's
/// `trading::cancel` destructures BOTH fields and treats a response missing
/// either as unparseable, so this is part of the route's contract and not an
/// internal detail. The caller decides what a failure means: the route reports
/// it, the close path refuses to continue.
async fn cancel_orders_for_symbol(
    st: &SubmitState,
    instrument_id: &str,
) -> Result<crate::submit::cancel_scope::CancelTally, String> {
    let inst = st
        .registry
        .instrument(instrument_id)
        .ok_or_else(|| format!("unknown instrument {instrument_id}"))?;
    let alpaca_venue = inst
        .venues
        .get("alpaca")
        .ok_or_else(|| format!("no alpaca venue for {instrument_id}"))?;
    let symbol = crate::submit::cancel_scope::cancel_scope_symbol(alpaca_venue);

    let (tally, canceled_ids) = crate::submit::cancel_scope::cancel_open_orders_for_symbol(
        &st.client,
        &symbol,
        instrument_id,
    )
    .await
    .map_err(|e| format!("list_open_orders_for_symbol: {e}"))?;

    // If any of those was a protective stop, forget it, so the sweep re-arms
    // the position it was guarding. Cancelling a stop and closing a position
    // are separate steps that fail independently -- and for crypto the exit
    // MUST cancel first (R-BL10), so a close that then fails would otherwise
    // leave a live position with a recorded-but-dead stop and nothing looking
    // for it.
    //
    // Best-effort: a failure here does not fail the cancel, which the broker
    // has already performed. Logged rather than swallowed, because the
    // consequence is a position the sweep cannot see.
    match crate::submit::protect::db::clear_canceled_protection(&st.pool, &canceled_ids).await {
        Ok(n) if n > 0 => tracing::info!(
            instrument_id = %instrument_id,
            rearmed = n,
            "protective stop cancelled; position re-armed for the sweep"
        ),
        Ok(_) => {}
        Err(e) => tracing::error!(
            error = %e,
            instrument_id = %instrument_id,
            "could not clear cancelled protective orders; a position may be \
             unprotected AND invisible to the sweep"
        ),
    }
    if tally.failed > 0 {
        tracing::warn!(
            instrument_id = %instrument_id,
            failed = tally.failed,
            "some open orders could not be cancelled"
        );
    }
    Ok(tally)
}

async fn cancel_orders_for_instrument(
    State(st): State<SubmitState>,
    Path(instrument_id): Path<String>,
) -> axum::response::Response {
    match cancel_orders_for_symbol(&st, &instrument_id).await {
        Ok(tally) => (
            StatusCode::OK,
            Json(json!({
                "instrument_id": instrument_id,
                "canceled": tally.canceled,
                "failed": tally.failed,
            })),
        )
            .into_response(),
        // An unknown instrument and a broker failure are different things, and
        // the caller can tell them apart by the message; both are refusals to
        // have cancelled anything.
        Err(e) if e.starts_with("unknown instrument") || e.starts_with("no alpaca venue") => {
            err(StatusCode::NOT_FOUND, e)
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// `POST /orders`. An optional caller-supplied `client_order_id` makes the
/// submission idempotent (`submit::client_id`); a malformed one is rejected
/// up front rather than silently replaced by a server-minted id, because a
/// caller that believes it holds the key would otherwise never be able to
/// replay safely. `close_position` takes an optional key the same way and
/// answers a replay by the same rule ([`replay_answer`]); the admin flatten
/// path deliberately keeps passing `None` — it has no caller to mint a key.
///
/// Every refusal a request can earn on its own terms runs before the
/// overnight gap gate, which reads the account and a quote and counts what
/// it finds (`F-22`); the numbered steps in the body give the order. A
/// same-key replay of a row that is not `failed` is answered from that row
/// before all of them, with no broker read and no counter.
async fn place(
    State(st): State<SubmitState>,
    user: Option<axum::Extension<crate::auth::session::AuthedUser>>,
    Json(mut req): Json<OrderRequest>,
) -> axum::response::Response {
    // DECISIONS 20 / PLAN A3: an authenticated human operator may open an
    // equity outside instruments.yaml while SUBMIT_DYNAMIC_EQUITIES is on.
    // DECISIONS 23: the service principal may open one only if it is a
    // followed equity and BOT_FOLLOWED_EQUITIES is armed. Decided from the
    // principal, never from wire metadata. The risk engine then requires the
    // broker's own "tradable" before anything opens.
    let role = user.as_ref().map(|u| u.role.as_str());
    let followed = if is_service_role(role)
        && st.bot_followed_equities
        && st.registry.provenance(&req.instrument_id)
            == Some(contracts::registry::Provenance::Synthetic)
    {
        // One primary-key read. A failed read refuses the open (fail closed).
        Some(
            crate::followed::db::get(&st.pool, &req.instrument_id)
                .await
                .map(|row| row.is_some())
                .map_err(|e| {
                    tracing::warn!(error = %e, instrument_id = %req.instrument_id, "followed-equity read failed; a bot's open is refused");
                }),
        )
    } else {
        None
    };
    req.synthetic_open = synthetic_open_rule(
        role,
        st.dynamic_equities,
        st.bot_followed_equities,
        followed,
    );
    // Extended hours is operator-requested, per order. This is the ONLY place
    // the caller's identity is known: `risk::validate` is deliberately blind to
    // it (it judges the order, not who sent it), and `strategy_id` is metadata
    // a bot could simply omit. Rejected, never silently unset — a caller that
    // thinks it queued an extended-hours order and did not learns from a missed
    // fill.
    if req.extended_hours && !may_request_extended_hours(user.as_ref().map(|u| u.role.as_str())) {
        return err(
            StatusCode::FORBIDDEN,
            "extended_hours may only be requested by an authenticated operator".into(),
        );
    }

    // Validated BEFORE the gap check below, which reads the account and a
    // quote, queries twice, and logs or counts what it finds. On 2026-09-11
    // an operator order with a malformed key logged "exceeds the overnight
    // gap budget; allowed" and was then rejected here, so the warning counted
    // an order that never went anywhere. A request that is already dead must
    // not reach anything that records it.
    let supplied_id = match client_id::validate_optional(req.client_order_id.as_deref()) {
        Ok(id) => id,
        Err(message) => return bad_client_order_id("order", message),
    };
    // B8: a malformed idea link is a caller bug, refused like an orphan
    // strategy_version rather than stored as an id nothing could name.
    if req
        .idea_id
        .as_deref()
        .is_some_and(|id| !crate::ideas::db::is_idea_id(id))
    {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idea_id must be an idea id (idea_<32 hex>)".into(),
        );
    }

    // A same-key replay is answered from its stored row HERE, as
    // `write_ahead`'s `Duplicate` arm would answer it, and before anything
    // below reads the broker or counts: nothing below can change a stored
    // row, so nothing below should spend on it. It matters most to the gap
    // gate, which adds the order's quantity to the ledger: a placed order's
    // fill is already IN the ledger, so the gate would count it twice and
    // could refuse (and count as refused) an order that was placed and
    // filled. A `failed` row is a real retry (#82): nothing was placed, so it
    // falls through to every check and to `reclaim_failed`. A read error
    // falls through too; `write_ahead` still deduplicates. A new key finds
    // no row, so its refusals keep the order below, for every principal.
    if let Some(replayed) = replay_answer(&st, supplied_id.as_deref(), Some(&req)).await {
        return replayed;
    }

    // The order of what follows (F-22). Every check that can refuse a request
    // on its own terms runs BEFORE the overnight gap gate, which reads the
    // account and a quote and counts what it finds: a request that is already
    // dead must not reach anything that records it (the 2026-09-11 lesson
    // above, carried to every refusal).
    //
    // 1. The extended-session conversion first, so a converted entry is
    //    priced at the limit it is actually sent with. Its counter counts
    //    conversions, not placements.
    let req = route_entry_to_extended_session(&st, req, &user).await;

    // 2. #90: a bot's MARKET entry that could not become an extended-session
    //    limit must not be forwarded while the regular session is shut. The
    //    broker accepts it and queues it; it fills at the next open, hours
    //    later, on a decision made from yesterday's last bar — and a GTC entry
    //    keeps it alive past any session. Refused, not rewritten: the bot's
    //    decision is stale, and there is no shape of it worth placing. A
    //    human's un-ticked market order still queues, because the ticket
    //    asked them.
    if is_service(&user) {
        if let Some(inst) = st.registry.instrument(&req.instrument_id) {
            let asset_class = inst.asset_class;
            if asset_class == AssetClass::UsEquity {
                let phase = session_phase_now(&st).await;
                if queues_for_next_open(&req, asset_class, phase) {
                    metrics::counter!("out_of_hours_bot_entries_refused_total").increment(1);
                    return err(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        format!(
                            "market_closed_for_entry: {} {} market entry would queue for the \
                             next regular session (session phase {phase:?}); a bot's \
                             out-of-hours entry must be an extended-session limit or nothing",
                            req.side, req.instrument_id
                        ),
                    );
                }
            }
        }
    }

    // 3. The refusals `submit_order` would make before writing anything: an
    //    orphan strategy_version and an unusable protective_stop_px.
    if let Some((code, message)) = pre_submit_refusal(&req, &st.registry) {
        return err(code, message);
    }

    // 3b. Principle 6, enforced here rather than trusted to bot-runtime: a
    //     bot's sized entry must name its broker-held protection, as an
    //     attached `stop_loss` leg or as a `protective_stop_px` for the fill
    //     trigger to place. Before this, nothing in the order path required
    //     it — an entry that omitted both was accepted, filled, and recorded
    //     with no level, so the protection sweep (which enumerates recorded
    //     levels) could never find the position it left naked. Judged on the
    //     principal, like extended hours and the gap gate: `strategy_id` is
    //     metadata a caller could omit. A notional (dollar) buy is the DCA
    //     shape, which accumulates under the interpreter's take-profit with
    //     no stop by design; it passes, counted, so the exemption is visible.
    //     So does an order that REDUCES the position (`F-28`'s sense: smaller,
    //     same side or flat): it is an exit, and the exposure it leaves is
    //     already under whatever protects it. A flip is not a reduction. The
    //     ledger is read only when the answer could refuse.
    if is_service(&user) {
        match service_entry_protection(&req) {
            ServiceEntryProtection::Protected => {}
            ServiceEntryProtection::NotionalBuy => {
                metrics::counter!("service_entries_unprotected_total", "shape" => "notional")
                    .increment(1);
            }
            ServiceEntryProtection::Missing if unknown_reduces(&st, &req).await => {
                metrics::counter!("service_entries_unprotected_total", "shape" => "reduces")
                    .increment(1);
            }
            ServiceEntryProtection::Missing => {
                metrics::counter!("unprotected_bot_entries_refused_total").increment(1);
                return err(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!(
                        "unprotected_bot_entry: a service principal's {} {} {} entry names \
                         no broker-held protection; send a `stop_loss` leg or a \
                         `protective_stop_px` (principle 6)",
                        req.side, req.instrument_id, req.order_type
                    ),
                );
            }
        }
    }

    // 4. Overnight gap budget (F-11, F-22). Sits beside the extended_hours
    //    check and on the same principle: this reads the AUTHENTICATED
    //    PRINCIPAL, not `strategy_id`, because strategy_id is wire-settable
    //    metadata a bot could simply omit. The risk engine judges the order;
    //    this judges the caller.
    //
    //    A bot (or no principal) is refused. The operator is warned and
    //    allowed through: they can see the figures and decide, which a bot
    //    cannot.
    //
    //    The verdict values the shares the order keeps at the market and only
    //    its own at its limit or stop (`gap_gate::price_position`, F-27).
    //
    //    An order that REDUCES the position (`gap_gate::reduces`: smaller, on
    //    the same side or flat) is allowed from every principal, warned and
    //    counted (F-28). Its verdict is about the remainder, which can still
    //    breach, but refusing it would keep the larger position. A flip is
    //    not a reduction.
    //
    //    Unknown is NOT a refusal. Failing closed would block every instrument
    //    the stats job has not measured yet. It is allowed and counted by
    //    reason -- never silently (operator, 2026-10-10).
    let (gate, prefetched) = overnight_gap_gate(&st, &req).await;
    match &gate {
        GateOutcome::Verdict {
            verdict,
            price,
            source,
            reduces,
            held,
        } => {
            metrics::counter!("overnight_gap_priced_total", "source" => source.as_str())
                .increment(1);
            // F-27: held shares with no current market price were valued at
            // the order's own price, as before. Still judged, but degraded.
            if matches!(held, crate::submit::gap_gate::HeldPrice::Unpriced { .. }) {
                metrics::counter!(
                    "overnight_gap_degraded",
                    "reason" => "held_priced_at_order_price",
                )
                .increment(1);
            }
            if let crate::risk::overnight_gap::GapVerdict::Breach(b)
            | crate::risk::overnight_gap::GapVerdict::WithinBudget(b) = verdict
            {
                // #106: a short priced on the downside tail because its row
                // predates `p99_gap_pct`. Still checked, but on the wrong
                // tail -- counted so a stats job that was never rerun shows
                // up rather than persisting.
                if b.tail == crate::risk::overnight_gap::GapTail::DownsideStandInForShort {
                    metrics::counter!(
                        "overnight_gap_degraded",
                        "reason" => "short_priced_on_downside_tail",
                    )
                    .increment(1);
                }
            }
            if let crate::risk::overnight_gap::GapVerdict::Breach(b) = verdict {
                if *reduces {
                    metrics::counter!(
                        "overnight_gap_breach_allowed_total",
                        "reason" => "reduces_position",
                    )
                    .increment(1);
                    tracing::warn!(
                        instrument_id = %req.instrument_id,
                        side = %req.side,
                        size = %crate::submit::gap_gate::size_label(&req),
                        worst_case = %b.worst_case,
                        budget = %b.budget,
                        price = %price,
                        price_source = source.as_str(),
                        held = %held.describe(),
                        "order reduces a position already over the overnight gap budget; allowed"
                    );
                } else if !may_request_extended_hours(user.as_ref().map(|u| u.role.as_str())) {
                    metrics::counter!("overnight_gap_refused_total", "reason" => "Breach")
                        .increment(1);
                    return err(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        format!(
                            "overnight_gap_exceeds_daily_kill: {} {} would carry overnight \
                             gap risk of {} against a daily-loss budget of {}, priced at {} ({}){}",
                            crate::submit::gap_gate::size_label(&req),
                            req.instrument_id,
                            b.worst_case,
                            b.budget,
                            price,
                            source.as_str(),
                            held.describe()
                        ),
                    );
                } else {
                    tracing::warn!(
                        instrument_id = %req.instrument_id,
                        size = %crate::submit::gap_gate::size_label(&req),
                        worst_case = %b.worst_case,
                        budget = %b.budget,
                        price = %price,
                        price_source = source.as_str(),
                        held = %held.describe(),
                        "operator order exceeds the overnight gap budget; allowed"
                    );
                }
            }
        }
        GateOutcome::Unknown(why) => {
            // If the stats job stops, every instrument decays to Unknown and
            // the cap silently stops applying to everything. This counter is
            // how that becomes visible rather than becoming the new normal.
            metrics::counter!("overnight_gap_unknown", "reason" => why.label()).increment(1);
            // D2: a bot's entry on a followed equity fails closed.
            let opens_followed = req.synthetic_open.is_allowed()
                && st.registry.provenance(&req.instrument_id)
                    == Some(contracts::registry::Provenance::Synthetic);
            let human = may_request_extended_hours(role);
            // The ledger is read only when the answer could refuse.
            let reduces = !human && opens_followed && unknown_reduces(&st, &req).await;
            if unknown_gap_refuses(human, opens_followed, reduces) {
                metrics::counter!(
                    "overnight_gap_refused_total",
                    "reason" => "unknown_on_followed_equity",
                )
                .increment(1);
                return err(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!(
                        "overnight_gap_unknown_on_followed_equity: {} {} has no usable overnight gap \
                         statistic ({}); a bot may not open a followed equity without one (DECISIONS 23)",
                        crate::submit::gap_gate::size_label(&req),
                        req.instrument_id,
                        why.label()
                    ),
                );
            }
        }
        GateOutcome::NotApplicable => {}
    }

    // 5. Write-ahead, context (reusing the gate's quote), risk, submit.
    submit_order_with(&st, req, supplied_id, prefetched).await
}

/// Whether an order the gap gate could not price shrinks the position
/// without flipping it (`gap_gate::reduces`). Only a share count can be
/// projected without a price; a dollar amount, or a ledger that cannot be
/// read, counts as not reducing, so D2 fails closed. The protection rule for
/// a service principal's entry (`place`, step 3b) asks the same question of
/// the same ledger, and fails closed the same way.
async fn unknown_reduces(st: &SubmitState, req: &OrderRequest) -> bool {
    use crate::submit::gap_gate;
    let Ok(gap_gate::OrderSize::Qty(q)) = gap_gate::order_size(req) else {
        return false;
    };
    match db::net_position(&st.pool, &req.instrument_id).await {
        Ok(current) => gap_gate::reduces(current, gap_gate::net_after(current, req, q)),
        Err(e) => {
            tracing::warn!(error = %e, instrument_id = %req.instrument_id, "net_position read failed; an unpriced order counts as an entry");
            false
        }
    }
}

/// The answer to a same-key replay, from the row stored under the key, or
/// `None` to carry on: no key, no row, a `failed` row (#82: nothing was
/// placed, so the retry is real and goes through every check), or a row that
/// cannot be read (`write_ahead` still deduplicates). The rule
/// `submit_order`'s `Duplicate` arm applies, asked first by both `place` and
/// `close_position`, so a replay is answered before anything reads the
/// broker, counts, prices or cancels.
/// `req` is the caller's body, when the caller sent one: `place` holds a
/// replay to the order it claims to repeat. A close passes `None` — its order
/// is server-built from the position, so the key alone names it.
async fn replay_answer(
    st: &SubmitState,
    supplied_id: Option<&str>,
    req: Option<&OrderRequest>,
) -> Option<axum::response::Response> {
    let id = supplied_id?;
    match db::submission_status(&st.pool, id).await {
        Ok(Some(row)) if row.status != "failed" => {
            let Some(req) = req else {
                return Some(duplicate_response(row));
            };
            if db::same_request(&row, req) {
                Some(duplicate_response(row))
            } else if may_be_session_conversion(&row, req) {
                // A bot's market entry is rewritten into an extended-session
                // limit BEFORE its row is written, so its raw retry never
                // matches the echo. Judged after that conversion instead, in
                // `submit_order_with`'s `Duplicate` arm. The gate below will
                // read and count for it once more; a retry across the
                // session boundary is the one case that pays that.
                None
            } else {
                Some(key_reused_for_a_different_order(id))
            }
        }
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(
                error = %e,
                client_order_id = id,
                "replay check: submission row read failed; left to write_ahead"
            );
            None
        }
    }
}

fn is_service(user: &Option<axum::Extension<crate::auth::session::AuthedUser>>) -> bool {
    is_service_role(user.as_ref().map(|u| u.role.as_str()))
}

/// What protection a service principal's `POST /orders` body names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceEntryProtection {
    /// An attached `stop_loss` leg or a `protective_stop_px`: the broker will
    /// hold a stop for this position (`submit::db::derive_protection`).
    Protected,
    /// A dollar-sized buy with neither: the DCA interpreter's shape
    /// (`spec-engine::dca`, `build_buy_body_tagged` in bot-runtime). Allowed,
    /// counted.
    NotionalBuy,
    /// A share-sized entry with neither. Refused.
    Missing,
}

/// Principle 6 at the boundary. Every shape bot-runtime's sink sends through
/// `POST /orders` is an ENTRY (its exits use `POST /positions/{id}/close`),
/// so a sized body here with no protection is a naked position in waiting.
fn service_entry_protection(req: &OrderRequest) -> ServiceEntryProtection {
    if db::derive_protection(req).is_some() {
        ServiceEntryProtection::Protected
    } else if req.qty.is_none() && req.notional.is_some() && req.side == "buy" {
        ServiceEntryProtection::NotionalBuy
    } else {
        ServiceEntryProtection::Missing
    }
}

/// Would this order sit at the broker until the next regular session? True for
/// an equity MARKET ENTRY — it carries a protective stop, as a bracket or as
/// `protective_stop_px` for core-api to place — outside the regular session.
///
/// Exits are deliberately not in this set: a bot's market exit out of hours
/// reduces a position that is still protected at the broker, and queuing it
/// is the conservative outcome. Crypto has no session.
fn queues_for_next_open(
    req: &OrderRequest,
    asset_class: AssetClass,
    phase: common::session::UsSessionPhase,
) -> bool {
    let is_entry = req.order_class == "bracket" || req.protective_stop_px.is_some();
    asset_class == AssetClass::UsEquity
        && req.order_type == "market"
        && is_entry
        && phase != common::session::UsSessionPhase::Regular
}

/// The US equity session phase now: the broker's (half days, holidays), or the
/// fixed Eastern windows when the broker cannot say — counted, never silent.
async fn session_phase_now(st: &SubmitState) -> common::session::UsSessionPhase {
    st.client
        .us_session_phase_or_fixed(common::time::now_unix_ns())
        .await
}

/// The risk quote the gap gate read, handed to `build_market_context` so the
/// order path makes that paced read once (`F-22`). Used only for the same
/// instrument.
pub(crate) struct PrefetchedQuote {
    pub instrument_id: String,
    pub rq: crate::submit::quote_view::RiskQuote,
}

/// One `instrument_gap_stats` row as the gate reads it: p1, p99, the sample
/// count and the row's age in seconds.
type GapStatRow = (Decimal, Option<Decimal>, i32, f64);

/// `OVERNIGHT_GAP_BAR_READ_TIMEOUT_MS`'s default: how long the gate waits for
/// the stored 1m close before answering `NoPrice`/`StalePrice`. Far shorter
/// than the display route's bound (`gap_check::BAR_READ_TIMEOUT`): this read
/// sits on the order path, and an Unknown is allowed anyway.
const DEFAULT_OVERNIGHT_GAP_BAR_READ_TIMEOUT_MS: u64 = 500;

/// The overnight gap gate for one order (`F-11`, `F-22`): the async half of
/// `submit::gap_gate`, which holds the pricing rules, the labels and their
/// tests.
///
/// The reads run in this order, and each stops at the first thing that makes
/// a verdict impossible, so nothing is read that could not be used:
///
/// 1. the registry: an unknown instrument is `UnknownInstrument`;
/// 2. crypto is `NotApplicable` before any I/O (it trades continuously);
/// 3. no marketdata pool is `MarketdataUnavailable`;
/// 4. the statistic, through its TTL cache: anything but Known ends here,
///    with no account or quote read;
/// 5. the ledger's net position, then the order's size: its quantity, else
///    its notional, whose shares are `notional / price` at step 7's price
///    (`F-29`; neither size is `NoSize`);
/// 6. the account's equity, one paced call, read BEFORE the quote so the
///    quote the order path reuses is as fresh as possible;
/// 7. the price: the order's limit, else `quote_view::risk_quote` (one paced
///    call, which `build_market_context` then reuses through the returned
///    [`PrefetchedQuote`]), else the newest stored 1m close under
///    `OVERNIGHT_GAP_BAR_READ_TIMEOUT_MS`;
/// 8. `overnight_gap::evaluate` on the RESULTING position.
///
/// A bot's market entry with a Known statistic that goes on to be judged by
/// the risk engine therefore makes the same paced calls as before `F-22`
/// (account, quote, clock, place); crypto and an equity without a Known
/// statistic make one fewer (no account read). The quote is read before
/// `write_ahead`, so an order that `submit_order_with` answers without
/// building its market context throws it away: a same-key retry of a
/// `failed` row that ends in a 409 or finds a racing retry's row, and a
/// `write_ahead` error, each spend one paced quote read more than before
/// `F-22`. A same-key replay of any other row does not get here: `place`
/// answers it from its row first, with no read at all (only a failed read of
/// that row lets it through, to `write_ahead`'s own `Duplicate` answer).
async fn overnight_gap_gate(
    st: &SubmitState,
    req: &OrderRequest,
) -> (GateOutcome, Option<PrefetchedQuote>) {
    use crate::risk::gap_stats::{GapRow, GapStat};
    use crate::submit::gap_gate;
    use std::sync::atomic::{AtomicBool, Ordering};

    let unknown = |why| (GateOutcome::Unknown(why), None);
    let Some(instrument) = st.registry.instrument(&req.instrument_id) else {
        // The risk engine refuses it on its own terms.
        return unknown(GateUnknown::UnknownInstrument);
    };
    if instrument.asset_class == AssetClass::Crypto {
        return (GateOutcome::NotApplicable, None);
    }
    let Some(md) = st.marketdata_pool.clone() else {
        return unknown(GateUnknown::MarketdataUnavailable);
    };

    // A failed read is not a missing row: it is told apart here, because
    // `get_or_fetch` folds both into `NoRow` (and caches neither).
    let read_failed = AtomicBool::new(false);
    let failed = &read_failed;
    let instrument_id = req.instrument_id.clone();
    let stats_md = md.clone();
    let stat = st
        .gap_stats
        .get_or_fetch(&req.instrument_id, false, || async move {
            let row: Result<Option<GapStatRow>, _> = sqlx::query_as(
                "SELECT p1_gap_pct, p99_gap_pct, sample_count, \
                        EXTRACT(EPOCH FROM (now() - computed_at))::float8 \
                 FROM instrument_gap_stats WHERE instrument_id = $1",
            )
            .bind(&instrument_id)
            .fetch_optional(&stats_md)
            .await;
            match row {
                Ok(row) => row.map(|(p1, p99, samples, age_secs)| GapRow {
                    p1_gap_pct: p1,
                    p99_gap_pct: p99,
                    sample_count: samples,
                    age: std::time::Duration::from_secs_f64(age_secs.max(0.0)),
                }),
                Err(e) => {
                    tracing::warn!(error = %e, instrument_id, "overnight gap statistics read failed");
                    failed.store(true, Ordering::Relaxed);
                    None
                }
            }
        })
        .await;
    match &stat {
        GapStat::Known { .. } => {}
        GapStat::Unknown(_) if read_failed.load(Ordering::Relaxed) => {
            return unknown(GateUnknown::MarketdataUnavailable)
        }
        GapStat::Unknown(r) => return unknown(GateUnknown::Stat(*r)),
        GapStat::NotApplicable => return (GateOutcome::NotApplicable, None),
    }

    let Ok(current) = db::net_position(&st.pool, &req.instrument_id).await else {
        return unknown(GateUnknown::LedgerUnavailable);
    };
    let size = match gap_gate::order_size(req) {
        Ok(size) => size,
        Err(why) => return unknown(why),
    };
    // A share count projects the position now. A dollar amount's shares
    // depend on the price (F-29), so its position waits for the price below.
    let qty_after = match size {
        gap_gate::OrderSize::Qty(q) => Some(gap_gate::net_after(current, req, q)),
        gap_gate::OrderSize::Notional(_) => None,
    };

    let equity = match st.client.get_account().await {
        Ok(account) => Decimal::from_str_exact(account.equity.trim()).ok(),
        Err(e) => {
            tracing::warn!(error = %e, "overnight gap: account read failed");
            None
        }
    };
    let Some(equity) = equity else {
        return unknown(GateUnknown::AccountUnavailable);
    };

    // Each price source is read only when the one before it cannot price;
    // `gap_gate::price_position` then decides from what was read. A limit
    // prices the order's own shares, but shares already held and kept are
    // worth the market (F-27), so the market is read for those too.
    let mut prefetched = None;
    let mut quote = None;
    let mut bar = None;
    let mut now_ns = common::time::now_unix_ns();
    // A notional's kept shares are unknown until priced: read the market.
    let keeps = qty_after.is_none_or(|n| !gap_gate::split_position(current, n).0.is_zero());
    if gap_gate::limit_price(req).is_none() || keeps {
        let rq = crate::submit::quote_view::risk_quote(st, &req.instrument_id).await;
        now_ns = common::time::now_unix_ns();
        quote = rq.touch.clone();
        if gap_gate::held_price(quote.as_ref(), None, now_ns).is_none() {
            let wait = std::time::Duration::from_millis(common::config::env_parse(
                "OVERNIGHT_GAP_BAR_READ_TIMEOUT_MS",
                DEFAULT_OVERNIGHT_GAP_BAR_READ_TIMEOUT_MS,
            ));
            bar = match tokio::time::timeout(
                wait,
                crate::submit::quote_view::last_bar(&md, &req.instrument_id, now_ns),
            )
            .await
            {
                Ok(Ok(b)) => b.map(|b| (b.close, b.ts_open_ns)),
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "overnight gap: last bar read failed");
                    None
                }
                Err(_) => {
                    tracing::warn!(?wait, "overnight gap: last bar read timed out");
                    None
                }
            };
        }
        prefetched = Some(PrefetchedQuote {
            instrument_id: req.instrument_id.clone(),
            rq,
        });
    }
    let net_after = match qty_after {
        Some(n) => n,
        None => match gap_gate::gap_price(req, quote.as_ref(), bar, now_ns) {
            Ok((price, _)) => gap_gate::net_after(current, req, gap_gate::shares(size, price)),
            Err(why) => return (GateOutcome::Unknown(why), prefetched),
        },
    };
    let outcome =
        match gap_gate::price_position(req, current, net_after, quote.as_ref(), bar, now_ns) {
            Ok(priced) => GateOutcome::priced(
                crate::risk::overnight_gap::evaluate_exposure(
                    net_after < Decimal::ZERO,
                    priced.exposure,
                    &stat,
                    equity,
                    st.overnight_gap_kill_pct,
                ),
                priced,
                gap_gate::reduces(current, net_after),
            ),
            Err(why) => GateOutcome::Unknown(why),
        };
    (outcome, prefetched)
}

/// Can this order shape become an extended-hours limit at all?
///
/// Pure, and separately tested, so the three refusals are pinned independently
/// of the async plumbing around them — the same posture `orphan_strategy_version`
/// takes. Each is a refusal to produce a rejection or overwrite an intent:
/// a bracket/oco/oto is refused by the broker with `extended_hours` outright, a
/// non-market order already carries a price the caller chose, and an order that
/// already set `extended_hours` was placed by someone who asked for it.
fn is_extended_convertible_shape(req: &OrderRequest) -> bool {
    req.order_type == "market" && req.order_class.is_empty() && !req.extended_hours
}

/// Give a bot's order a shape the broker accepts in an extended session.
///
/// `bot-runtime` emits `market` orders. Alpaca refuses `market` with
/// `extended_hours`, and WITHOUT the flag a market order sent at 05:00 simply
/// queues for the 09:30 open — so the strategy's 05:00 decision would execute
/// four and a half hours later at a price it never saw. That is not the order
/// the spec asked for, and it is silently wrong rather than loudly wrong.
///
/// So an equity order from a caller entitled to the extended session becomes a
/// LIMIT priced THROUGH the touch, which is the only shape the venue accepts out
/// there. Identical treatment, and the identical helper, to the close path
/// (`extended_session_price`) — the difference between an entry and an exit
/// is not one the venue makes.
///
/// **This is a conversion, not a coercion the audit trail hides.** The rewritten
/// request is what `write_ahead` echoes into `order_submissions.request`, so the
/// stored row shows `extended_hours: true`, the limit and the derived price —
/// the thing finding `I4` says a silent rewrite must never fail to do.
///
/// Deliberately narrow. It declines unless every one of these holds:
///
/// - the order is a plain `market` (an `order_class` of bracket/oco/oto is
///   refused with `extended_hours` outright, so converting one would produce a
///   rejection instead of an order);
/// - `extended_hours` was not already set (an operator asking by hand is
///   already handled, and their explicit price must not be overwritten);
/// - `extended_session_price` returns a price, which itself requires an
///   equity, an extended session, an entitled principal, and a usable touch.
///
/// `time_in_force` becomes `day`. Alpaca accepts `day` OR `gtc` here, and
/// `day` is the shorter leash — a `gtc` entry that missed would rest for days.
///
/// **`day` is not, however, a session bound, and this is the trap.** A `day`
/// order placed at 05:00 is not bounded by the pre-market session it was
/// decided in; nothing in Alpaca's documentation says it is cancelled at the
/// 09:30 open, and this account's history holds no naturally expired extended
/// order to settle it either way. So an unfilled entry could reach the regular
/// session and fill on a four-hour-old decision — the stale-decision failure
/// `F-8` cost us once already. The bound the venue does not give us is enforced
/// by `submit::extended_expiry`, which cancels this order once its age or its
/// trading phase runs out. Read that module before widening the TIF here.
async fn route_entry_to_extended_session(
    st: &SubmitState,
    req: OrderRequest,
    user: &Option<axum::Extension<crate::auth::session::AuthedUser>>,
) -> OrderRequest {
    // SERVICE principals only. A bot cannot set `extended_hours` on the wire by
    // design, so core-api must derive it or the capability cannot exist. A HUMAN
    // can: the order ticket carries an explicit checkbox, so their un-ticked
    // market order means what it says — queue it for the open — and rewriting it
    // would be exactly the silent coercion this codebase treats as a defect.
    if user.as_ref().map(|u| u.role.as_str()) != Some(crate::auth::session::ROLE_SERVICE) {
        return req;
    }
    if !is_extended_convertible_shape(&req) {
        return req;
    }
    let Some(inst) = st.registry.instrument(&req.instrument_id) else {
        return req;
    };
    // Anything but a price leaves the market order as it was: unconverted, it is
    // refused by #90 below when it carries a protective stop.
    let ExtendedPrice::Limit(px) =
        extended_session_price(st, &req.instrument_id, inst.asset_class, &req.side, user).await
    else {
        return req;
    };
    tracing::info!(
        instrument_id = %req.instrument_id,
        side = %req.side,
        limit_price = %px,
        "extended session: routing a market order as a marketable limit"
    );
    metrics::counter!("extended_session_entries_routed_total").increment(1);
    OrderRequest {
        order_type: "limit".into(),
        limit_price: Some(px.to_string()),
        time_in_force: "day".into(),
        extended_hours: true,
        ..req
    }
}

/// Who may set `extended_hours`. Any authenticated human principal; never the
/// service token, which `agent-runner` and `bot-runtime` hold; and never an
/// absent principal, which is what `AUTH_ENABLED=false` produces — with no
/// principal there is no operator, and "the operator asked for it" is the
/// whole premise of the flag.
fn may_request_extended_hours(role: Option<&str>) -> bool {
    matches!(role, Some(r) if r != crate::auth::session::ROLE_SERVICE)
}

/// Same principal rule as extended hours: an authenticated caller that is
/// not the service principal. No principal (auth off) is not a human.
fn may_open_unregistered_equity(role: Option<&str>) -> bool {
    matches!(role, Some(r) if r != crate::auth::session::ROLE_SERVICE)
}

/// The service principal: what `agent-runner` and `bot-runtime` hold.
fn is_service_role(role: Option<&str>) -> bool {
    role == Some(crate::auth::session::ROLE_SERVICE)
}

/// Who may open an equity outside `instruments.yaml`, and why not.
///
/// - An authenticated human operator, while `SUBMIT_DYNAMIC_EQUITIES` is on
///   (DECISIONS 20).
/// - The service principal, only where `BOT_FOLLOWED_EQUITIES` is armed and
///   only on a followed equity (DECISIONS 23). `followed` is the set's
///   answer for the order's instrument: `None` when it was not asked, which
///   for a bot refuses like a failed read.
/// - Nobody else: no principal (auth off) is not an operator.
///
/// Only consulted for an equity outside the registry, and never for an exit
/// (`risk::validate::well_formed`).
fn synthetic_open_rule(
    role: Option<&str>,
    dynamic_equities: bool,
    bot_followed_equities: bool,
    followed: Option<Result<bool, ()>>,
) -> SyntheticOpen {
    if is_service_role(role) {
        if !bot_followed_equities {
            return SyntheticOpen::Refused(SyntheticRefusal::BotNotArmed);
        }
        return match followed {
            Some(Ok(true)) => SyntheticOpen::Allowed,
            Some(Ok(false)) => SyntheticOpen::Refused(SyntheticRefusal::BotNotFollowed),
            Some(Err(())) | None => SyntheticOpen::Refused(SyntheticRefusal::BotFollowedUnreadable),
        };
    }
    if dynamic_equities && may_open_unregistered_equity(role) {
        SyntheticOpen::Allowed
    } else {
        SyntheticOpen::Refused(SyntheticRefusal::OperatorOnly)
    }
}

/// D2 (DECISIONS 23): whether an unpriced gap verdict refuses this order.
/// A bot's ENTRY on a followed equity it was allowed to open needs a known
/// statistic: the loader measures every followed equity (#257), so a missing
/// one is a fault, not a stock nobody has looked at yet. Everything else
/// keeps the rule `place` documents: Unknown is allowed and counted. An
/// order that reduces the position is never refused here (`F-28`).
fn unknown_gap_refuses(human: bool, opens_followed: bool, reduces: bool) -> bool {
    !human && opens_followed && !reduces
}

/// How long a Close waits for a protective placement on the same instrument to
/// finish before answering 503. Longer than one broker call's timeout
/// (`alpaca::DEFAULT_HTTP_TIMEOUT_SECS`, 15s), so a slow-but-healthy placement
/// never turns a Close into a 503.
const DEFAULT_CLOSE_INSTRUMENT_LOCK_WAIT_MS: u64 = 20_000;

async fn close_position(
    State(st): State<SubmitState>,
    Path(instrument_id): Path<String>,
    user: Option<axum::Extension<crate::auth::session::AuthedUser>>,
    // MUST be last: a body-consuming extractor. `Option<Json<_>>` makes the
    // body genuinely optional (axum 0.8 `OptionalFromRequest`).
    body: Option<Json<CloseRequest>>,
) -> axum::response::Response {
    let (supplied_raw, cancel_resting) = body.map_or((None, false), |Json(b)| {
        (b.client_order_id, b.cancel_resting)
    });
    let supplied_id = match client_id::validate_optional(supplied_raw.as_deref()) {
        Ok(id) => id,
        Err(message) => return bad_client_order_id("close", message),
    };
    // A same-key replay is answered from its stored row FIRST, as `place`
    // answers one. Nothing below may see a replay of a close that was placed:
    // the pricing would read the quote again and could refuse it
    // (`close_unpriced`, "Nothing was sent") about an order that WAS sent, and
    // while that close rests it reserves the shares, so the
    // `balance_is_reserved` branch would cancel it as the resting order in the
    // way. Only a supplied key can name an earlier attempt; without one the
    // close mints a new key in `submit_order`.
    // No body to hold the replay to: a close's order is built by core-api
    // from the position, so the key alone names "that close".
    if let Some(replayed) = replay_answer(&st, supplied_id.as_deref(), None).await {
        return replayed;
    }

    let ledger = match db::net_position(&st.pool, &instrument_id).await {
        Ok(n) => n,
        Err(e) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("net_position: {e}"),
            )
        }
    };
    let Some(inst) = st.registry.instrument(&instrument_id) else {
        return err(
            StatusCode::NOT_FOUND,
            format!("unknown instrument {instrument_id}"),
        );
    };
    let asset_class = inst.asset_class;
    let Some(alpaca_venue) = inst.venues.get("alpaca") else {
        return err(
            StatusCode::NOT_FOUND,
            format!("no alpaca venue for {instrument_id}"),
        );
    };
    let position_symbol = position_lookup_symbol(alpaca_venue);

    // #79. Held from this position read until the close order is sent, and
    // taken by the protection sweep for each READ EPOCH -- its broker read and
    // the decisions made on it, up to and including one placement (#125).
    // Without it the sweep can read the position after the cancel below, lose
    // the race to this close filling, and rest a stop on a flat account --
    // which, on a shortable equity, opens a short when it triggers. Waited for
    // (bounded): a sweep epoch is capped by `SWEEP_LOCK_EPOCH_MS` plus the one
    // mutation that ends it, and the sweep yields between epochs.
    let wait = std::time::Duration::from_millis(common::config::env_parse(
        "CLOSE_INSTRUMENT_LOCK_WAIT_MS",
        DEFAULT_CLOSE_INSTRUMENT_LOCK_WAIT_MS,
    ));
    let _instrument_lock =
        match crate::submit::protect::db::lock_instrument(&st.pool, &instrument_id, wait).await {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                return err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "protection is being placed for this instrument; retry the close".into(),
                )
            }
            Err(e) => {
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("instrument lock: {e}"),
                )
            }
        };

    // Outside regular hours, a market order is not an exit — the broker refuses
    // `market` with `extended_hours`, and without the flag it simply queues for
    // the next open, which is not what anyone pressing Close after an earnings
    // gap intends. So an equity close in the extended window becomes a limit
    // priced THROUGH the touch, which is the only shape the venue accepts.
    //
    // Priced HERE, before the position read and any pre-close cancel, so an
    // operator's close that cannot be priced is refused with nothing touched:
    // the position keeps its broker-held protection, and the operator reads
    // why. A service principal's is not refused (`unpriced_close`): it is sent
    // as the ordinary market order, which queues for the next open, because
    // bot-runtime does not retry a refused exit. After the lock, not before
    // it, because the lock can wait seconds and the offset is sized for a
    // touch read moments before the send (re-read after a pre-close cancel,
    // below). The side is the ledger's, as `closeable_side_qty` decides it
    // below.
    //
    // This path is an EXIT and can never create an unguarded position: it
    // reduces one whose broker-held protection stays in place, and that stop
    // cannot fire out here anyway (stops trigger on regular-session prints
    // only). Extended-hours ENTRIES exist too, and are guarded differently —
    // by the PostFill shape rather than a bracket, since Alpaca refuses
    // `bracket`/`oco`/`oto` with `extended_hours`. They enter through
    // `route_entry_to_extended_session`, not through here.
    let extended_px = match close::close_side(ledger) {
        None => None,
        Some(side) => {
            match extended_session_price(&st, &instrument_id, asset_class, side, &user).await {
                ExtendedPrice::NotApplicable => None,
                ExtendedPrice::Limit(px) => Some(px),
                ExtendedPrice::Unpriced(reason) => {
                    match unpriced_close(user.as_ref().map(|u| u.role.as_str())) {
                        UnpricedClose::Refuse => {
                            return close_unpriced(
                                &st,
                                &instrument_id,
                                ledger,
                                side,
                                reason,
                                supplied_id.as_deref(),
                            )
                            .await
                        }
                        // Counted and logged already, as
                        // `extended_limit_refused_total{reason}`.
                        UnpricedClose::QueueForOpen => {
                            tracing::warn!(
                                instrument_id = %instrument_id,
                                reason,
                                "service close has no extended-session price; sent as a \
                                 market order that queues for the next open"
                            );
                            None
                        }
                    }
                }
            }
        }
    };

    // The snapshot, not `position_qty_available`: a 404 (the broker holds
    // nothing) and a fully reserved balance both read 0 there, and the cancel
    // below must only ever fire for the second (#91).
    let mut broker_avail = match st.client.position_snapshot(&position_symbol).await {
        Ok(snapshot) => snapshot.map(|p| p.qty_available),
        Err(e) => return err(StatusCode::BAD_GATEWAY, format!("position: {e}")),
    };
    // Whether either pre-close cancel below ran, so the extended price is
    // re-read before the send.
    let mut cancelled_first = false;

    // #168. The caller asked for the pre-close cancel to happen HERE, under the
    // lock, rather than as its own unlocked request. That is the whole point:
    // the cancel clears `protective_order_id` and releases the reservation, and
    // between those and the close there must be no moment the protection sweep
    // can take an epoch in.
    //
    // Unconditional for such a caller, unlike the `balance_is_reserved` branch
    // below — a bot exit means to clear the symbol's resting orders whatever
    // `qty_available` currently reads, which is what its own `/cancel-orders`
    // call did before. Still gated on the broker HOLDING something (#136): a
    // close against no position cancels nothing, because a 404 and a fully
    // reserved balance are indistinguishable downstream and cancelling on the
    // former would reach orders no position backs.
    //
    // A failed cancel REFUSES the close. The balance is still reserved so the
    // close could not do anything anyway, and stopping here leaves the stop
    // resting — the position stays protected and the caller's next bar retries.
    if cancel_resting && broker_avail.is_some() {
        match cancel_orders_for_symbol(&st, &instrument_id).await {
            // A non-zero `failed` is NOT success. `cancel_open_orders_for_symbol`
            // reserves its `Err` for a failure of the LISTING and counts
            // individual cancel refusals in the tally instead, so reading only
            // the `Err` arm here would press on with the balance still reserved
            // and refuse further down as `409 nothing closeable` -- a true
            // statement that names the wrong cause. Whoever is looking at this
            // needs to know an order would not cancel.
            Ok(tally) if tally.failed > 0 => {
                return err(
                    StatusCode::BAD_GATEWAY,
                    format!(
                        "pre-close cancel could not cancel {} of {} resting orders, \
                         position left protected",
                        tally.failed,
                        tally.canceled + tally.failed
                    ),
                )
            }
            Ok(tally) => tracing::info!(
                instrument_id = %instrument_id,
                canceled = tally.canceled,
                "pre-close cancel done under the instrument lock"
            ),
            Err(e) => {
                return err(
                    StatusCode::BAD_GATEWAY,
                    format!("pre-close cancel failed, position left protected: {e}"),
                )
            }
        }
        // Re-read, so the `balance_is_reserved` branch below sees the truth
        // AFTER this cancel and does not fire. Cancelling twice is what broke
        // the equity exit on 2026-08-20 (`16bf4e4`), and a stale zero here
        // would walk straight back into it.
        broker_avail = match st.client.position_snapshot(&position_symbol).await {
            Ok(snapshot) => snapshot.map(|p| p.qty_available),
            Err(e) => return err(StatusCode::BAD_GATEWAY, format!("position: {e}")),
        };
        cancelled_first = true;
    }
    // A resting crypto protective stop reserves the WHOLE position, so
    // `qty_available` reads 0 and the close below finds nothing to sell — about
    // a position that is plainly there. `bot-runtime` cancels before it exits
    // for exactly this reason; until 2026-08-17 this handler did not, so a bot
    // could exit a protected crypto position and the operator's Close button
    // could not, failing with "nothing closeable" and no hint that the fix was
    // to cancel first.
    //
    // Symbol-scoped, never account-wide, and only when the symptom is present.
    //
    // This comment used to claim that an attached EQUITY bracket leaves `avail`
    // non-zero and would therefore be left alone. That is false, and was never
    // tested: a resting sell order against the whole position takes
    // `qty_available` to 0 for equities exactly as a crypto stop_limit does —
    // measured on the live paper account 2026-08-20 (`SOXL` qty 9,
    // qty_available 0, one resting sell stop). So this branch fires for both
    // asset classes, which is correct: whoever closes must release the
    // reservation first.
    //
    // The position is briefly unprotected between the cancel and the close.
    // That window is why the cancel is not attempted speculatively, and why a
    // failed cancel stops here rather than pressing on — leaving the stop
    // resting is the safe failure. If the CLOSE then fails, the cancel path has
    // already cleared `protective_order_id`, so the reconcile sweep re-arms
    // protection rather than losing sight of it.
    let avail = if close::balance_is_reserved(ledger, broker_avail) {
        tracing::info!(
            instrument_id = %instrument_id,
            ledger = %ledger,
            "position is fully reserved by a resting order; cancelling it before closing"
        );
        metrics::counter!("close_reserved_balance_recoveries_total").increment(1);
        match cancel_orders_for_symbol(&st, &instrument_id).await {
            Ok(tally) => tracing::info!(
                instrument_id = %instrument_id,
                canceled = tally.canceled,
                failed = tally.failed,
                "pre-close cancel done"
            ),
            Err(e) => {
                return err(
                    StatusCode::BAD_GATEWAY,
                    format!("pre-close cancel failed, position left protected: {e}"),
                )
            }
        }
        cancelled_first = true;
        // Re-read: the whole point is that availability changes once the
        // reservation is released. Reusing the stale value would cancel the
        // protection and then still refuse to close — the worst of both, an
        // unprotected position and no exit.
        match st.client.position_qty_available(&position_symbol).await {
            Ok(a) => a,
            Err(e) => return err(StatusCode::BAD_GATEWAY, format!("position: {e}")),
        }
    } else {
        broker_avail.unwrap_or(Decimal::ZERO)
    };

    let Some((side, close_qty)) = close::closeable_side_qty(ledger, avail) else {
        let detail = if broker_avail.is_none() {
            "nothing closeable: the broker holds no position (ledger shows one)"
        } else {
            "nothing closeable"
        };
        return err(StatusCode::CONFLICT, detail.into());
    };
    let tif = if asset_class == AssetClass::Crypto {
        "gtc"
    } else {
        "day"
    };

    // The extended price was read before the position and the cancel, and
    // every broker call since is paced (`REST_MIN_INTERVAL_MS`, 300 ms by
    // default: the list, each cancel, the re-read), so its touch can be
    // seconds old by now, and the offset assumes one read moments before the
    // send. Read again. A re-read
    // that prices nothing keeps the earlier price rather than refusing: the
    // protection is already cancelled, and a refusal now would leave the
    // position with neither its stop nor an exit. A queued market order has
    // no price to go stale and is not re-read.
    let extended_px = match extended_px {
        Some(priced) if cancelled_first => {
            let reread =
                extended_limit_reread(&st, &instrument_id, &alpaca_venue.symbol, asset_class, side)
                    .await;
            Some(limit_after_cancel(priced, reread))
        }
        other => other,
    };

    let close_req = close::close_order_request(&instrument_id, side, close_qty, tif, extended_px);
    submit_order(&st, close_req, supplied_id).await
}

/// The limit a close is sent at after a pre-close cancel: the re-read's when
/// it priced one, otherwise the price read before the cancel. Never a
/// refusal: by now the protection is cancelled.
fn limit_after_cancel(priced: Decimal, reread: Option<Decimal>) -> Decimal {
    reread.unwrap_or(priced)
}

/// A fresh extended-hours limit for `side`, from a new touch, or `None` when
/// it prices nothing. Only the touch is read again: the session and the
/// caller's entitlement were settled moments ago by
/// [`extended_session_price`], and a re-read that finds no price is not a
/// refusal ([`limit_after_cancel`]), so nothing is counted.
async fn extended_limit_reread(
    st: &SubmitState,
    instrument_id: &str,
    alpaca_symbol: &str,
    asset_class: AssetClass,
    side: &str,
) -> Option<Decimal> {
    let touch = extended_touch(st, instrument_id, alpaca_symbol, asset_class).await?;
    let px = close::extended_close_limit_px(
        side,
        touch.bid,
        touch.ask,
        close::extended_close_offset_bps(),
        close::extended_close_max_spread_bps(),
    );
    if px.is_none() {
        tracing::warn!(
            instrument_id,
            bid = %touch.bid,
            ask = %touch.ask,
            "extended close re-read after the pre-close cancel priced nothing; \
             keeping the price read before it"
        );
    }
    px
}

/// What an extended-session close with no reliable price does, by principal
/// (operator choice 2026-10-12, PLAN "No unannounced market close").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnpricedClose {
    /// Refused with nothing sent ([`close_unpriced`]). An operator pressing
    /// Close reads why, and chooses: close in the regular session, or place
    /// an extended-hours limit by hand. "We don't really want market orders"
    /// was said about this Close.
    Refuse,
    /// The ordinary market order, which queues for the next open, as every
    /// unpriced close did before. A service principal's exit is not retried
    /// when refused: a halt sends one exit per symbol
    /// (`bot-runtime/src/driver.rs`), the interpreter stops tracking a
    /// position once it has exited it, and a crossover exit fires only on the
    /// bar that crosses. So a refused exit may never be asked for again, with
    /// no one watching to press Close.
    QueueForOpen,
}

/// Pure and separately tested, so the rule is stated in one place.
fn unpriced_close(role: Option<&str>) -> UnpricedClose {
    if role == Some(crate::auth::session::ROLE_SERVICE) {
        UnpricedClose::QueueForOpen
    } else {
        UnpricedClose::Refuse
    }
}

/// What an extended-hours order may be priced at ([`extended_session_price`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtendedPrice {
    /// No extended session applies: crypto, the regular session, no session at
    /// all, or a caller who may not act out here. The ordinary market order is
    /// right.
    NotApplicable,
    /// A limit through the touch.
    Limit(Decimal),
    /// An extended session the caller may trade in, and no reliable price for
    /// it. The label says why, and is the `reason` of
    /// `extended_limit_refused_total`: `no_quote`, `stale_quote` (older than
    /// `CLOSE_EXTENDED_MAX_QUOTE_AGE_SECS`, `F-34`), `no_usable_touch`, or
    /// `spread` (a stub side, `F-31`).
    Unpriced(&'static str),
}

/// The limit price for an extended-hours order, if this is an extended session
/// the caller may trade in.
///
/// Every condition here is a reason NOT to do something unusual, so each is
/// stated rather than folded together:
///
/// - crypto has no session and its market orders work at any hour;
/// - inside regular hours the ordinary path is correct;
/// - outside the pre/post sessions there is no extended session to trade in,
///   and a market order queues for the next open. Which session it is comes
///   from the broker (`session_phase_now`), so a half day's 13:00 close starts
///   post-market and a holiday has none (#93);
/// - and the caller must be allowed to act out here at all.
///
/// Past those, the answer is a price or [`ExtendedPrice::Unpriced`]: an
/// extended order has no market fallback, and the market order a caller would
/// otherwise be left with waits for the next open and fills at whatever that
/// is. An operator's close refuses on `Unpriced` (operator choice
/// 2026-10-12: "we don't really want market orders"), and a service
/// principal's is sent as that market order, because bot-runtime does not
/// retry a refused exit ([`UnpricedClose`]); an entry is left a market order,
/// which #90 refuses for a bot.
async fn extended_session_price(
    st: &SubmitState,
    instrument_id: &str,
    asset_class: AssetClass,
    side: &str,
    user: &Option<axum::Extension<crate::auth::session::AuthedUser>>,
) -> ExtendedPrice {
    if asset_class == AssetClass::Crypto {
        return ExtendedPrice::NotApplicable;
    }
    match session_phase_now(st).await {
        common::session::UsSessionPhase::PreMarket
        | common::session::UsSessionPhase::AfterHours => {}
        common::session::UsSessionPhase::Regular | common::session::UsSessionPhase::Closed => {
            return ExtendedPrice::NotApplicable
        }
    }
    if !may_close_in_extended_session(st, instrument_id, user).await {
        return ExtendedPrice::NotApplicable;
    }
    let Some(alpaca_symbol) = st
        .registry
        .instrument(instrument_id)
        .and_then(|inst| inst.venues.get("alpaca").map(|v| v.symbol.clone()))
    else {
        return ExtendedPrice::NotApplicable;
    };
    let unpriced = |reason: &'static str| {
        metrics::counter!("extended_limit_refused_total", "reason" => reason).increment(1);
        ExtendedPrice::Unpriced(reason)
    };
    let Some(touch) = extended_touch(st, instrument_id, &alpaca_symbol, asset_class).await else {
        tracing::warn!(
            instrument_id,
            "extended session: no quote; no extended limit"
        );
        return unpriced("no_quote");
    };
    // F-34: nothing downstream bounds the touch's age (a close is reduce-only,
    // and out of hours the freshness gate is skipped for every order), so it
    // is bounded here.
    let now_ns = common::time::now_unix_ns();
    let max_age_ns = close::extended_close_max_quote_age_ns();
    if !close::touch_is_fresh(touch.ts_ns, now_ns, max_age_ns) {
        tracing::warn!(
            instrument_id,
            quote_age_secs = now_ns.saturating_sub(touch.ts_ns) / 1_000_000_000,
            max_age_secs = max_age_ns / 1_000_000_000,
            "extended session: the newest quote is too old; no extended limit"
        );
        return unpriced("stale_quote");
    }
    let max_spread = close::extended_close_max_spread_bps();
    let px = close::extended_close_limit_px(
        side,
        touch.bid,
        touch.ask,
        close::extended_close_offset_bps(),
        max_spread,
    );
    if let Some(px) = px {
        return ExtendedPrice::Limit(px);
    }
    match close::touch_spread_bps(touch.bid, touch.ask) {
        // F-31: one side of this touch is a stub, not a market.
        Some(spread) if spread > max_spread => {
            tracing::warn!(
                instrument_id,
                bid = %touch.bid,
                ask = %touch.ask,
                spread_bps = %spread.round_dp(0),
                max_spread_bps = %max_spread,
                "extended session: the touch is not a market; no extended limit"
            );
            unpriced("spread")
        }
        _ => {
            tracing::warn!(
                instrument_id,
                bid = %touch.bid,
                ask = %touch.ask,
                "extended session: no usable touch; no extended limit"
            );
            unpriced("no_usable_touch")
        }
    }
}

/// The touch an extended-hours price is built from: the fresher of the REST
/// quote and the cache.
///
/// Not retried here: the SDK already makes up to three attempts at a failed
/// read (a 5xx, a timeout, a 429: the first and two retries, with backoff),
/// so a miss that reaches this function is the answer, and another round
/// would only hold the instrument lock longer.
async fn extended_touch(
    st: &SubmitState,
    instrument_id: &str,
    alpaca_symbol: &str,
    asset_class: AssetClass,
) -> Option<crate::risk::context::Touch> {
    let rest = match st.client.latest_quote(alpaca_symbol, asset_class).await {
        Ok(touch) => touch,
        Err(e) => {
            tracing::warn!(instrument_id, error = %e, "extended session: quote read failed");
            None
        }
    };
    let cached = match &st.quote_cache {
        Some(conn) => quote_cache::read(conn, instrument_id).await,
        None => None,
    };
    quote_cache::freshest(rest, cached)
}

/// The 422 for a close in an extended session that has no reliable price.
///
/// Sent before anything is touched: no write-ahead row, no pre-close cancel,
/// no order. The body has the risk engine's rejection shape so the operator's
/// Close shows the reason, and the action's fate is known (nothing placed).
///
/// Recorded in `order_rejections` (BACKLOG `F-34`), so the blotter's
/// Rejected tab lists it like a risk rejection, under the caller's key or a
/// fresh one. The echo is the close that could not be priced: an
/// extended-hours limit `side` of the ledger's whole position. There is no
/// `order_submissions` row: nothing was submitted. A failed write is logged
/// and the refusal still answered: losing the record must not turn a refusal
/// into anything else.
async fn close_unpriced(
    st: &SubmitState,
    instrument_id: &str,
    ledger: Decimal,
    side: &str,
    reason: &'static str,
    supplied_id: Option<&str>,
) -> axum::response::Response {
    let why = match reason {
        "no_quote" => "no quote could be read",
        "stale_quote" => "the newest quote is too old to price from",
        "spread" => "one side of the quote is not a market (a stub)",
        _ => "the quote has no usable bid or ask",
    };
    tracing::warn!(
        instrument_id,
        reason,
        "close refused: an extended-session close needs a reliable price"
    );
    metrics::counter!("close_refused_total", "reason" => reason).increment(1);
    let message = format!(
        "No reliable price to close {instrument_id} outside the regular session: \
         {why}. Nothing was sent, and the position and its protective orders are \
         unchanged. Close in the regular session, or place an extended-hours limit \
         from the order ticket after cancelling any resting order that reserves the \
         shares, which the broker refuses until then."
    );
    let client_order_id = supplied_id
        .map(str::to_string)
        .unwrap_or_else(crate::submit::order::new_client_order_id);
    let echo = close_unpriced_echo(instrument_id, ledger, side);
    if let Err(e) = db::record_rejection(
        &st.pool,
        &client_order_id,
        &echo,
        &["close_unpriced"],
        &json!([message]),
        common::time::now_unix_ns(),
    )
    .await
    {
        tracing::warn!(
            error = %e,
            instrument_id,
            client_order_id,
            "close refused, but its rejection row could not be written"
        );
    }
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "client_order_id": client_order_id,
            "status": "rejected",
            "violations": [{
                "code": "close_unpriced",
                "message": message,
            }],
        })),
    )
        .into_response()
}

/// What an unpriced close's rejection row echoes (`F-34`): the
/// extended-hours limit close that could not be priced, for the ledger's
/// whole position. Pure, so the row's shape is tested rather than described.
fn close_unpriced_echo(instrument_id: &str, ledger: Decimal, side: &str) -> OrderRequest {
    OrderRequest {
        instrument_id: instrument_id.to_string(),
        side: side.to_string(),
        order_type: "limit".into(),
        qty: Some(ledger.abs().normalize().to_string()),
        time_in_force: "day".into(),
        extended_hours: true,
        ..Default::default()
    }
}

/// Who may act in an extended session — gates both the extended CLOSE and the
/// extended entry routing (`route_entry_to_extended_session`).
///
/// A human principal may, for the same reason they may set `extended_hours` on
/// an order they place by hand: they asked.
///
/// A SERVICE principal may only when an active strategy covering this
/// instrument declares `schedule.sessions: extended`. Activation is
/// admin-gated and is therefore the operator's request — which is what "only
/// if I request" means for a bot. No principal at all fails closed, as
/// everywhere else.
async fn may_close_in_extended_session(
    st: &SubmitState,
    instrument_id: &str,
    user: &Option<axum::Extension<crate::auth::session::AuthedUser>>,
) -> bool {
    let Some(role) = user.as_ref().map(|u| u.role.as_str()) else {
        return false;
    };
    if role != crate::auth::session::ROLE_SERVICE {
        return true;
    }
    match crate::strategy_registry::db::active_extended_sessions_covering(&st.pool, instrument_id)
        .await
    {
        Ok(allowed) => allowed,
        Err(e) => {
            // Fail closed: an unreadable registry is not permission.
            tracing::warn!(error = %e, instrument_id, "extended close authorization read failed");
            false
        }
    }
}

/// A `strategy_version` with no `strategy_id` names nothing: the attribution
/// key is `(id, version)`, so a version alone is unaddressable and would be
/// stored as an orphan no key could ever reach. Pure and separately tested so
/// the rule is pinned independently of the handler plumbing around it, the same
/// posture `client_id::validate_optional` takes — reject, never normalize.
fn orphan_strategy_version(req: &OrderRequest) -> bool {
    req.strategy_version.is_some() && req.strategy_id.is_none()
}

/// F-18. Shapes of `protective_stop_px` the fill trigger would act on
/// wrongly, refused at the boundary like an unparseable level (this field
/// stays out of risk evaluation by design; see `risk::request`):
///
/// - on a CRYPTO `sell`: a post-fill row is protected as an entry, on the
///   opposite side, and crypto cannot be short, so every crypto sell reduces
///   a long and the "stop" would BUY back what was sold;
/// - on the wrong side of a known entry price (a buy's stop at or above its
///   limit, a sell's at or below): the fill trigger treats a stop through the
///   market as a reason to CLOSE the new position at market right after it
///   fills (`protect::plan::through_action`), so a typo is a round trip.
///
/// A market entry has no price to compare; the sweep and broker still bound it.
pub(crate) fn protective_stop_refusal(
    req: &OrderRequest,
    stop: Decimal,
    asset_class: Option<AssetClass>,
) -> Option<String> {
    if stop <= Decimal::ZERO {
        return Some("protective_stop_px must be positive".into());
    }
    if req.side == "sell" && asset_class == Some(AssetClass::Crypto) {
        return Some(
            "protective_stop_px is refused on a crypto sell: crypto cannot be short, so the \
             protective order would buy back what was sold"
                .into(),
        );
    }
    let price = |p: Option<&str>| {
        p.and_then(|p| Decimal::from_str(p).ok())
            .filter(|p| *p > Decimal::ZERO)
    };
    // A stop_limit can fill anywhere between its trigger and its limit, so
    // the stop is judged against the tighter of the two: the lower for a
    // buy, the higher for a sell (F-18 review).
    let entry = match req.order_type.as_str() {
        "limit" => price(req.limit_price.as_deref()),
        "stop" => price(req.stop_price.as_deref()),
        "stop_limit" => match (
            price(req.stop_price.as_deref()),
            price(req.limit_price.as_deref()),
        ) {
            (Some(s), Some(l)) if req.side == "buy" => Some(s.min(l)),
            (Some(s), Some(l)) => Some(s.max(l)),
            (one, other) => one.or(other),
        },
        _ => None,
    }?;
    let wrong_side = match req.side.as_str() {
        "buy" => stop >= entry,
        "sell" => stop <= entry,
        _ => false,
    };
    wrong_side.then(|| {
        format!(
            "protective_stop_px {stop} is on the wrong side of the {} entry {entry}",
            req.side
        )
    })
}

/// The refusals the shared place path makes before it writes or reads
/// anything, as one pure function: an orphan `strategy_version`, and a
/// `protective_stop_px` that does not parse or that `protective_stop_refusal`
/// refuses. `place` runs it before the overnight gap gate, so a request it
/// refuses never reaches the gate's reads or counters (`F-22`);
/// `submit_order_with` runs it for every caller (close and flatten included),
/// before a client_order_id is minted, so a rejected request never reserves
/// an idempotency key it will not go on to use.
pub(crate) fn pre_submit_refusal(
    req: &OrderRequest,
    registry: &Registry,
) -> Option<(StatusCode, String)> {
    if orphan_strategy_version(req) {
        return Some((
            StatusCode::BAD_REQUEST,
            "strategy_version requires strategy_id".into(),
        ));
    }
    // R-BL9. Rejected here rather than dropped later: this level becomes the
    // position's only broker-held protection, so a caller that sends an
    // unparseable one must be told, not silently left unprotected.
    if let Some(raw) = req.protective_stop_px.as_deref() {
        let Ok(stop) = Decimal::from_str(raw) else {
            return Some((
                StatusCode::BAD_REQUEST,
                "protective_stop_px must be a decimal string".into(),
            ));
        };
        let asset_class = registry
            .instrument(&req.instrument_id)
            .map(|i| i.asset_class);
        if let Some(reason) = protective_stop_refusal(req, stop, asset_class) {
            return Some((StatusCode::BAD_REQUEST, reason));
        }
    }
    None
}

/// Shared place path: write-ahead → context → risk → submit. Close and the
/// admin flatten come in here with no prefetched quote.
pub(crate) async fn submit_order(
    st: &SubmitState,
    req: OrderRequest,
    supplied_id: Option<String>,
) -> axum::response::Response {
    submit_order_with(st, req, supplied_id, None).await
}

/// [`submit_order`], reusing the risk quote the gap gate already read for
/// this instrument (`F-22`), so a bot's market entry pays for one paced quote
/// read, not two.
async fn submit_order_with(
    st: &SubmitState,
    req: OrderRequest,
    supplied_id: Option<String>,
    prefetched: Option<PrefetchedQuote>,
) -> axum::response::Response {
    if let Some((code, message)) = pre_submit_refusal(&req, &st.registry) {
        return err(code, message);
    }

    let client_order_id = supplied_id.unwrap_or_else(order::new_client_order_id);

    match db::write_ahead(
        &st.pool,
        &client_order_id,
        &req,
        req.strategy_id.as_deref(),
        req.strategy_version,
    )
    .await
    {
        Ok(db::WriteAhead::Inserted) => {}
        // Two callers supply their own client_order_id: web-ui's order
        // ticket (`order::state::review` mints, `begin_submit` replays it on
        // a same-id retry) and web-ui's positions panel (`trading::action::arm`
        // mints, `begin` replays it on a "Retry (same key)"). Both are
        // deliberate replays of a byte-identical request, which is what the
        // `Duplicate` arms below answer with the PRIOR row. Until 2026-12-11
        // nothing checked that the replay WAS byte-identical: a key reused
        // with a different body got a 200 describing the earlier order while
        // the new one was silently never placed. Now every `Duplicate` is
        // judged against the stored echo (`order_submissions.request`,
        // `RequestEcho`), the way `reclaim_failed` always judged a `failed`
        // row's retry: the same order is answered from its row, a different
        // one is a 409. The comparison is `serde_json::Value` equality on the
        // echo the row was written with, so it is order-insensitive over keys
        // and exact over values; the two callers above still match because
        // they resend the same bytes.
        // #82. `failed` means the broker positively holds no order under this
        // key (#78), so a same-key retry is a real retry: send it again.
        Ok(db::WriteAhead::Duplicate(prior)) if prior.status == "failed" => {
            match db::reclaim_failed(&st.pool, &client_order_id, &req).await {
                Ok(true) => tracing::info!(
                    client_order_id = %client_order_id,
                    "same-key retry of a submission that never reached the broker; re-sending"
                ),
                Ok(false) => {
                    return match db::submission_status(&st.pool, &client_order_id).await {
                        // Still `failed`: the body differs from the stored order.
                        Ok(Some(row)) if row.status == "failed" => err(
                            StatusCode::CONFLICT,
                            "client_order_id was already used for a different order; \
                             mint a new id for a changed order"
                                .into(),
                        ),
                        // A racing retry reclaimed it first: report its row.
                        Ok(Some(row)) => duplicate_response(row),
                        Ok(None) => err(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "submission row vanished during retry".into(),
                        ),
                        Err(e) => err(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("submission_status: {e}"),
                        ),
                    };
                }
                Err(e) => {
                    return err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("reclaim_failed: {e}"),
                    )
                }
            }
        }
        Ok(db::WriteAhead::Duplicate(prior)) => {
            return if db::same_request(&prior, &req) {
                duplicate_response(prior)
            } else {
                key_reused_for_a_different_order(&client_order_id)
            };
        }
        Err(e) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("write_ahead: {e}"),
            )
        }
    }

    let ctx = build_market_context(st, &req, prefetched).await;
    let now_ns = common::time::now_unix_ns();

    match evaluate(&req, &ctx, &st.registry) {
        Decision::Accept => {}
        Decision::Reject(violations) => {
            let codes: Vec<&str> = violations
                .iter()
                .map(|v| reject::code_str(v.code))
                .collect();
            let messages = json!(violations
                .iter()
                .map(|v| v.message.clone())
                .collect::<Vec<_>>());
            if let Err(e) =
                db::record_rejection(&st.pool, &client_order_id, &req, &codes, &messages, now_ns)
                    .await
            {
                tracing::error!(error = %e, client_order_id = %client_order_id, "failed to persist rejection audit");
            }
            let ev = reject::build_rejection_event(&client_order_id, &req, &violations, now_ns);
            if let Err(e) = st.producer.send(&ev).await {
                tracing::warn!(error = %e, "failed to fan out rejection");
            }
            let _ = db::mark_status(&st.pool, &client_order_id, "rejected", 422).await;
            metrics::counter!("submit_rejections_total").increment(1);
            let body = json!({ "client_order_id": client_order_id, "status": "rejected",
                "violations": violations.iter().map(|v| json!({"code": reject::code_str(v.code), "message": v.message})).collect::<Vec<_>>() });
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
        }
    }

    let mut body = match order::build_alpaca_order(&req, &st.registry) {
        Ok(b) => b,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("map: {e}")),
    };
    // The caller-minted idempotency key. Typed now, rather than punched into a
    // JSON object after the fact.
    body.client_order_id = Some(client_order_id.clone());

    // `place_order` invalidates the open-orders cache itself, whatever it
    // returns (#154).
    match st.client.place_order(&body).await {
        Ok(placed) => {
            let _ =
                db::mark_submitted(&st.pool, &client_order_id, &placed.broker_order_id, 202).await;
            metrics::counter!("submit_orders_total").increment(1);
            // B8: the order is placed whatever happens here. Marking the idea
            // is best-effort audit; an idea already submitted, dismissed or
            // expired just stays as it is.
            if let Some(idea_id) = req.idea_id.as_deref() {
                match crate::ideas::db::mark_submitted(&st.pool, idea_id).await {
                    Ok(_) => tracing::info!(idea_id, %client_order_id, "idea marked submitted"),
                    Err(e) => {
                        tracing::warn!(idea_id, %client_order_id, error = %e, "idea not marked submitted")
                    }
                }
            }
            (
                StatusCode::ACCEPTED,
                Json(json!({ "client_order_id": client_order_id, "broker_order_id": placed.broker_order_id, "status": "submitted" })),
            ).into_response()
        }
        Err(e) => {
            metrics::counter!("submit_vendor_errors_total").increment(1);
            resolve_place_error(st, &client_order_id, e).await
        }
    }
}

/// A `place_order` error does not mean nothing was placed (#78). Alpaca can
/// accept an order and still answer 5xx, the call can time out after the order
/// landed (#77), and the SDK's same-key retry is then refused as a duplicate.
/// So ask the broker, by the key we minted, what actually exists:
///
/// - an order under the key, in any status: it WAS placed -- record it and
///   answer as a success;
/// - positively none (404): nothing was placed -- `failed`, which a same-key
///   retry may re-send;
/// - the question cannot be answered: the outcome is UNKNOWN -- leave the row
///   `pending` for reconcile to resolve against broker truth, and say so.
async fn resolve_place_error(
    st: &SubmitState,
    client_order_id: &str,
    place_err: crate::submit::alpaca::VendorError,
) -> axum::response::Response {
    match st.client.order_by_client_order_id(client_order_id).await {
        Ok(Some(found)) => {
            tracing::warn!(
                client_order_id,
                broker_order_id = %found.id,
                broker_status = ?found.status,
                error = %place_err,
                "place_order errored but the broker holds the order; recorded as submitted"
            );
            metrics::counter!("submit_place_error_recovered_total").increment(1);
            let _ = db::mark_submitted(&st.pool, client_order_id, &found.id, 202).await;
            (
                StatusCode::ACCEPTED,
                Json(
                    json!({ "client_order_id": client_order_id, "broker_order_id": found.id,
                             "status": "submitted" }),
                ),
            )
                .into_response()
        }
        Ok(None) => {
            let _ = db::mark_status(&st.pool, client_order_id, "failed", 502).await;
            err(
                StatusCode::BAD_GATEWAY,
                format!(
                    "place_order: {place_err}; the broker holds no order under this \
                     client_order_id, so nothing was placed"
                ),
            )
        }
        Err(lookup_err) => {
            tracing::warn!(
                client_order_id,
                error = %place_err,
                lookup_error = %lookup_err,
                "place_order outcome unknown; left pending for reconcile"
            );
            metrics::counter!("submit_place_outcome_unknown_total").increment(1);
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": format!("place_order: {place_err}; could not confirm with the broker: {lookup_err}"),
                    "client_order_id": client_order_id,
                    "status": "pending",
                    "outcome": "unknown",
                })),
            )
                .into_response()
        }
    }
}

/// The 200 a same-key replay gets: the earlier attempt's row.
/// The stored row for this key describes a different order than the one just
/// sent. Nothing is placed, nothing is changed: the key names the first order
/// for good, and a changed order needs a new one. Counted, because a client
/// doing this has a bug the 409 alone might not surface.
fn key_reused_for_a_different_order(client_order_id: &str) -> axum::response::Response {
    metrics::counter!("idempotency_key_conflicts_total").increment(1);
    tracing::warn!(
        client_order_id,
        "client_order_id reused with a different order body; refused, nothing placed"
    );
    err(
        StatusCode::CONFLICT,
        "client_order_id was already used for a different order; \
         mint a new id for a changed order"
            .into(),
    )
}

/// Whether a stored row that does not match a raw retry could be the server's
/// own `route_entry_to_extended_session` rewrite of that same request: the
/// row says `extended_hours`, the retry does not, and both name the same
/// instrument and side. Only then is the mismatch judged AFTER the conversion
/// (in `submit_order_with`) rather than refused here.
fn may_be_session_conversion(row: &db::SubmissionRow, req: &OrderRequest) -> bool {
    let Some(stored) = row.request.as_ref() else {
        return false;
    };
    !req.extended_hours
        && stored.get("extended_hours").and_then(|v| v.as_bool()) == Some(true)
        && stored.get("instrument_id").and_then(|v| v.as_str()) == Some(req.instrument_id.as_str())
        && stored.get("side").and_then(|v| v.as_str()) == Some(req.side.as_str())
}

fn duplicate_response(prior: db::SubmissionRow) -> axum::response::Response {
    (
        StatusCode::OK,
        Json(
            json!({ "client_order_id": prior.client_order_id, "status": prior.status,
                     "broker_order_id": prior.broker_order_id, "duplicate": true }),
        ),
    )
        .into_response()
}

/// Build the MarketContext from inline REST. A quote-fetch error degrades to
/// no-quote (risk still enforces size caps); it must never block the order.
///
/// `prefetched` is the gap gate's own `risk_quote` read for this order
/// (`F-22`), used when it is for the same instrument: the same read in the
/// same order, made moments earlier, so the order path does not pay for it
/// twice. A failed read is reused as failed, exactly as a failed read here
/// would have been.
async fn build_market_context(
    st: &SubmitState,
    req: &OrderRequest,
    prefetched: Option<PrefetchedQuote>,
) -> MarketContext {
    let inst_owned = st.registry.instrument(&req.instrument_id);
    let inst = inst_owned.as_deref();
    let asset_class = inst.map(|i| i.asset_class).unwrap_or(AssetClass::UsEquity);
    let alpaca_symbol = inst.and_then(|i| i.venues.get("alpaca").map(|v| v.symbol.clone()));

    // The same choice the ticket's quote strip shows
    // (`GET /market/quote/{id}`): one paced REST quote, then the cache, the
    // fresher wins.
    let rq = match prefetched {
        Some(p) if p.instrument_id == req.instrument_id => p.rq,
        _ => crate::submit::quote_view::risk_quote(st, &req.instrument_id).await,
    };
    let used_cache = rq.source == Some(crate::submit::quote_view::QuoteSource::Stream);
    let quote = rq.touch;
    if let Some(q) = quote.as_ref() {
        // Which source won, and how old it is. Without this a stale-quote
        // rejection gives the operator no way to tell a genuinely quiet market
        // from a cache that is not being written.
        tracing::debug!(
            instrument_id = %req.instrument_id,
            source = if used_cache { "lvc" } else { "alpaca_rest" },
            age_ns = common::time::now_unix_ns().saturating_sub(q.ts_ns).max(0),
            "risk quote selected"
        );
    }
    let clock_open = if asset_class == AssetClass::Crypto {
        Some(true)
    } else {
        st.client.clock_open().await.unwrap_or(None)
    };
    let mut ctx = context::build_context(
        quote,
        asset_class,
        clock_open,
        common::time::now_unix_ns(),
        st.limits.clone(),
        st.max_quote_age_ns,
    );
    // Shortability gate inputs are needed only for a `sell` (the sole gated
    // side — a buy never opens a short), so we skip the extra broker/DB reads
    // otherwise. If the net-position read fails we leave the gate OFF (skip it)
    // rather than risk blocking a legitimate exit during a DB blip — the
    // broker's own submit-time rejection is the backstop.
    if req.side == "sell" {
        match db::net_position(&st.pool, &req.instrument_id).await {
            Ok(net) => {
                ctx.net_position = net;
                if let Some(sym) = &alpaca_symbol {
                    ctx.shortable = st
                        .assets
                        .get_or_fetch(sym, || st.client.fetch_asset(sym))
                        .await
                        .and_then(|f| f.shortable);
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, instrument_id = %req.instrument_id, "net_position read failed; skipping shortability gate");
            }
        }
    }
    // The listing is read only where the opening gate needs it: an allowed
    // caller's non-exit order on an unregistered equity (PLAN A3). Exits and
    // registry instruments never pay for it, and never depend on it.
    let opening_synthetic = req.synthetic_open.is_allowed()
        && !(req.is_emergency || req.is_reduce_only_close)
        && st.registry.provenance(&req.instrument_id)
            == Some(contracts::registry::Provenance::Synthetic);
    if opening_synthetic {
        if let Some(sym) = &alpaca_symbol {
            ctx.listing = st
                .assets
                .get_or_fetch(sym, || st.client.fetch_asset(sym))
                .await
                .map(|f| f.listing);
        }
    }
    ctx
}

fn err(code: StatusCode, msg: String) -> axum::response::Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

/// The 422 both `place` and `close_position` return for a malformed
/// caller-supplied `client_order_id`.
///
/// `context` is the log's subject ("order" / "close") — the only thing that
/// differs between the two call sites, which is why this is one function
/// rather than two near-identical blocks.
///
/// Deliberately writes no `order_rejections` audit row and emits no rejection
/// event: `client_order_id` is the primary key of both, and there is no valid
/// id to key on here — the caller's supplied value failed validation before any
/// `client_order_id` could be established.
fn bad_client_order_id(context: &'static str, message: &'static str) -> axum::response::Response {
    tracing::warn!(
        code = "bad_client_order_id",
        context,
        "rejected: malformed caller-supplied client_order_id"
    );
    // Labelled distinctly from the risk-rejection path so a malformed-id reject
    // doesn't hide inside the same bare series on a dashboard. The bare
    // `submit_rejections_total` used by the risk-rejection path is untouched.
    metrics::counter!("submit_rejections_total", "reason" => "bad_client_order_id").increment(1);
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "client_order_id": serde_json::Value::Null,
            "status": "rejected",
            "violations": [{
                "code": "bad_client_order_id",
                "message": message,
            }],
        })),
    )
        .into_response()
}

/// The symbol to use for Alpaca POSITION lookups. Alpaca keys crypto positions
/// by the slashless form (`BTCUSD`) even though order submission uses the
/// slashed `BTC/USD`; equities use their plain symbol. Prefer the registry's
/// `order_stream_symbol` (the slashless form), falling back to `symbol`.
pub(crate) fn position_lookup_symbol(venue: &contracts::registry::Venue) -> String {
    venue
        .order_stream_symbol
        .clone()
        .unwrap_or_else(|| venue.symbol.clone())
}

#[cfg(test)]
mod tests {

    /// Principle 6 at the boundary: a bot's sized entry names its protection
    /// or is refused; the DCA dollar buy is the one counted exemption.
    #[test]
    fn service_entry_protection_shapes() {
        use super::{service_entry_protection as judge, ServiceEntryProtection as P};
        let base = |qty: Option<&str>, notional: Option<&str>| super::OrderRequest {
            instrument_id: "BTC-USD.X".into(),
            side: "buy".into(),
            order_type: "market".into(),
            qty: qty.map(Into::into),
            notional: notional.map(Into::into),
            ..Default::default()
        };

        // The defect: a sized entry with neither leg nor level.
        assert_eq!(judge(&base(Some("0.01"), None)), P::Missing);
        // A short entry without protection is just as naked.
        let mut short = base(Some("3"), None);
        short.side = "sell".into();
        assert_eq!(judge(&short), P::Missing);
        // A notional SELL is not the DCA shape: refused.
        assert_eq!(judge(&short_notional()), P::Missing);

        // Post-fill level (crypto): protected.
        let mut post_fill = base(Some("0.01"), None);
        post_fill.protective_stop_px = Some("57000".into());
        assert_eq!(judge(&post_fill), P::Protected);
        // Attached leg (equity bracket / oto): protected.
        let mut attached = base(Some("3"), None);
        attached.stop_loss = Some(crate::risk::request::StopLoss {
            stop_price: "180".into(),
            limit_price: None,
        });
        assert_eq!(judge(&attached), P::Protected);
        // An unparseable level is NOT protection (pre_submit_refusal refuses
        // it first; this is the belt to that brace).
        let mut garbage = base(Some("0.01"), None);
        garbage.protective_stop_px = Some("not-a-price".into());
        assert_eq!(judge(&garbage), P::Missing);

        // The DCA buy: dollars, no stop, by design. Counted, not refused.
        assert_eq!(judge(&base(None, Some("100.00"))), P::NotionalBuy);
        // Both sizes set is a shape risk refuses as BadSize; here it is at
        // least not mistaken for the DCA exemption.
        assert_eq!(judge(&base(Some("1"), Some("100"))), P::Missing);

        fn short_notional() -> super::OrderRequest {
            super::OrderRequest {
                instrument_id: "AAPL.US".into(),
                side: "sell".into(),
                order_type: "market".into(),
                notional: Some("100".into()),
                ..Default::default()
            }
        }
    }

    /// Fix 3: a same-key replay is answered from the stored row only when it
    /// IS the stored order; a changed body under an old key is a conflict.
    /// The one mismatch judged later is the server's own extended-session
    /// conversion, which rewrites a bot's market entry before the row is
    /// written, so the raw retry never matches the stored echo.
    #[test]
    fn a_replay_matches_only_the_same_body_and_tolerates_session_routing() {
        use super::super::db::{request_echo, same_request, SubmissionRow};
        let req = super::OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            qty: Some("3".into()),
            time_in_force: "day".into(),
            strategy_id: Some("s".into()),
            ..Default::default()
        };
        let row = |request: Option<serde_json::Value>| SubmissionRow {
            client_order_id: "capy-1".into(),
            status: "submitted".into(),
            broker_order_id: Some("b-1".into()),
            request,
        };

        // Byte-identical retry: the same echo.
        assert!(same_request(&row(Some(request_echo(&req))), &req));
        // A changed quantity under the same key is a different order.
        let mut bigger = req.clone();
        bigger.qty = Some("30".into());
        assert!(!same_request(&row(Some(request_echo(&req))), &bigger));
        // A row with no stored echo can vouch for nothing.
        assert!(!same_request(&row(None), &req));

        // The stored row is what `route_entry_to_extended_session` made of
        // this exact request; the raw retry is still the same order.
        let converted = super::OrderRequest {
            order_type: "limit".into(),
            limit_price: Some("190.15".into()),
            time_in_force: "day".into(),
            extended_hours: true,
            ..req.clone()
        };
        let stored = row(Some(request_echo(&converted)));
        assert!(!same_request(&stored, &req));
        assert!(super::may_be_session_conversion(&stored, &req));
        // But not when the retry already asked for the session itself, or
        // names another instrument or side: those are changed orders.
        assert!(!super::may_be_session_conversion(&stored, &converted));
        let mut other = req.clone();
        other.instrument_id = "SPY.US".into();
        assert!(!super::may_be_session_conversion(&stored, &other));
        let mut flipped = req.clone();
        flipped.side = "sell".into();
        assert!(!super::may_be_session_conversion(&stored, &flipped));
        // A stored row that was never converted offers no such excuse.
        assert!(!super::may_be_session_conversion(
            &row(Some(request_echo(&req))),
            &bigger
        ));
    }

    /// F-18: the protective-stop shapes the fill trigger would act on wrongly.
    #[test]
    fn protective_stop_refusals() {
        use contracts::registry::AssetClass::{Crypto, UsEquity};
        use rust_decimal::Decimal;
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        let req = |side: &str, order_type: &str, limit: Option<&str>| super::OrderRequest {
            side: side.into(),
            order_type: order_type.into(),
            limit_price: limit.map(Into::into),
            ..Default::default()
        };

        // A crypto sell would make the protective order a rebuy.
        let crypto_sell = req("sell", "market", None);
        assert!(super::protective_stop_refusal(&crypto_sell, d("70000"), Some(Crypto)).is_some());
        // A crypto buy (the bots' post-fill entry) passes.
        assert!(super::protective_stop_refusal(
            &req("buy", "market", None),
            d("50000"),
            Some(Crypto)
        )
        .is_none());
        // An equity sell is a short entry: its buy-to-close stop protects it.
        assert!(super::protective_stop_refusal(
            &req("sell", "limit", Some("190")),
            d("200"),
            Some(UsEquity)
        )
        .is_none());

        // Wrong side of a known entry.
        assert!(super::protective_stop_refusal(
            &req("buy", "limit", Some("190")),
            d("195"),
            Some(UsEquity)
        )
        .is_some());
        assert!(super::protective_stop_refusal(
            &req("buy", "limit", Some("190")),
            d("185"),
            Some(UsEquity)
        )
        .is_none());
        assert!(super::protective_stop_refusal(
            &req("sell", "limit", Some("190")),
            d("185"),
            Some(UsEquity)
        )
        .is_some());
        let stop_entry = super::OrderRequest {
            side: "buy".into(),
            order_type: "stop".into(),
            stop_price: Some("200".into()),
            ..Default::default()
        };
        assert!(super::protective_stop_refusal(&stop_entry, d("201"), Some(UsEquity)).is_some());
        // stop_limit: judged against the tighter of trigger and limit.
        let stop_limit = |side: &str, stop: &str, limit: &str| super::OrderRequest {
            side: side.into(),
            order_type: "stop_limit".into(),
            stop_price: Some(stop.into()),
            limit_price: Some(limit.into()),
            ..Default::default()
        };
        assert!(super::protective_stop_refusal(
            &stop_limit("buy", "200", "205"),
            d("202"),
            Some(UsEquity)
        )
        .is_some());
        assert!(super::protective_stop_refusal(
            &stop_limit("buy", "200", "205"),
            d("199"),
            Some(UsEquity)
        )
        .is_none());
        assert!(super::protective_stop_refusal(
            &stop_limit("sell", "100", "99"),
            d("99.5"),
            Some(UsEquity)
        )
        .is_some());
        assert!(super::protective_stop_refusal(
            &stop_limit("sell", "100", "99"),
            d("101"),
            Some(UsEquity)
        )
        .is_none());
        // A market entry has no price to compare.
        assert!(super::protective_stop_refusal(
            &req("buy", "market", None),
            d("999"),
            Some(UsEquity)
        )
        .is_none());
        // Zero or negative is never a stop.
        assert!(super::protective_stop_refusal(
            &req("buy", "market", None),
            d("0"),
            Some(UsEquity)
        )
        .is_some());
    }

    #[test]
    fn only_an_authenticated_human_may_open_an_unregistered_equity() {
        assert!(may_open_unregistered_equity(Some("admin")));
        assert!(may_open_unregistered_equity(Some("viewer_trader")));
        assert!(!may_open_unregistered_equity(Some(
            crate::auth::session::ROLE_SERVICE
        )));
        assert!(!may_open_unregistered_equity(None));
    }

    // ---- DECISIONS 23: who may open an equity outside the registry ----

    const SERVICE: &str = crate::auth::session::ROLE_SERVICE;

    #[test]
    fn an_operator_keeps_decision_20s_rule() {
        use super::{SyntheticOpen, SyntheticRefusal};
        // The bot flag and the followed set are not the operator's business.
        for (armed, followed) in [(false, None), (true, Some(Ok(false))), (true, None)] {
            assert_eq!(
                synthetic_open_rule(Some("admin"), true, armed, followed),
                SyntheticOpen::Allowed
            );
            assert_eq!(
                synthetic_open_rule(Some("admin"), false, armed, followed),
                SyntheticOpen::Refused(SyntheticRefusal::OperatorOnly)
            );
        }
        // No principal (auth off) is nobody.
        assert_eq!(
            synthetic_open_rule(None, true, true, Some(Ok(true))),
            SyntheticOpen::Refused(SyntheticRefusal::OperatorOnly)
        );
    }

    #[test]
    fn a_bot_opens_only_a_followed_equity_and_only_where_armed() {
        use super::{SyntheticOpen, SyntheticRefusal};
        let bot =
            |dynamic, armed, followed| synthetic_open_rule(Some(SERVICE), dynamic, armed, followed);
        assert_eq!(bot(false, true, Some(Ok(true))), SyntheticOpen::Allowed);
        assert_eq!(
            bot(false, true, Some(Ok(false))),
            SyntheticOpen::Refused(SyntheticRefusal::BotNotFollowed)
        );
        assert_eq!(
            bot(false, true, Some(Err(()))),
            SyntheticOpen::Refused(SyntheticRefusal::BotFollowedUnreadable),
            "a failed read fails closed"
        );
        assert_eq!(
            bot(false, true, None),
            SyntheticOpen::Refused(SyntheticRefusal::BotFollowedUnreadable),
            "an unasked set is not a yes"
        );
        // The operator's flag does not arm a bot, and disarmed beats followed.
        for dynamic in [false, true] {
            assert_eq!(
                bot(dynamic, false, Some(Ok(true))),
                SyntheticOpen::Refused(SyntheticRefusal::BotNotArmed)
            );
        }
    }

    /// D2: an unpriced verdict refuses only a bot's entry on a followed
    /// equity; a reduction, an operator and everything else keep F-11's
    /// "allowed and counted".
    #[test]
    fn an_unknown_gap_refuses_only_a_bots_entry_on_a_followed_equity() {
        assert!(unknown_gap_refuses(false, true, false));
        assert!(!unknown_gap_refuses(false, true, true), "reduces (F-28)");
        assert!(!unknown_gap_refuses(true, true, false), "an operator");
        assert!(
            !unknown_gap_refuses(false, false, false),
            "registry, or not allowed to open"
        );
    }

    fn ctx_tradable() -> crate::risk::context::MarketContext {
        use crate::risk::context::{MarketContext, RiskLimits, Touch};
        use rust_decimal::Decimal;
        MarketContext {
            quote: Some(Touch {
                bid: Decimal::from(100),
                ask: Decimal::from(101),
                ts_ns: 1_000,
            }),
            market_open: true,
            now_ns: 1_500,
            limits: RiskLimits {
                max_notional: Decimal::from(1_000_000),
                max_qty: Some(Decimal::from(10_000)),
            },
            max_quote_age_ns: 1_000,
            shortable: None,
            net_position: Decimal::from(50),
            // The broker says tradable, so only the caller rule can refuse.
            listing: Some(crate::risk::asset::Listing::Tradable),
        }
    }

    proptest::proptest! {
        /// The risk engine, fed what `place` decides: a bot opens an equity
        /// outside the registry only when armed AND the equity is followed;
        /// an operator only with SUBMIT_DYNAMIC_EQUITIES; and no exit
        /// (reduce-only close, flatten, panic) is ever refused by the rule.
        #[test]
        fn only_an_armed_bot_on_a_followed_equity_or_an_operator_opens_one(
            role in proptest::sample::select(vec![None, Some("admin"), Some("viewer_trader"), Some(SERVICE)]),
            dynamic in proptest::bool::ANY,
            armed in proptest::bool::ANY,
            answer in proptest::sample::select(vec![Ok(true), Ok(false), Err(())]),
            synthetic in proptest::bool::ANY,
            exit in 0u8..3,
        ) {
            use crate::risk::decision::ViolationCode;
            let registry = contracts::registry::Registry::load_default().unwrap();
            let instrument = if synthetic { "NVDA.US" } else { "AAPL.US" };
            // `place` asks the set only for a bot, armed, on a stock outside
            // the registry.
            let followed = (role == Some(SERVICE) && armed && synthetic).then_some(answer);
            let mut req = super::OrderRequest {
                instrument_id: instrument.into(),
                side: "sell".into(),
                order_type: "market".into(),
                qty: Some("10".into()),
                time_in_force: "day".into(),
                ..Default::default()
            };
            req.synthetic_open = synthetic_open_rule(role, dynamic, armed, followed);
            req.is_reduce_only_close = exit == 1;
            req.is_emergency = exit == 2;
            let refused = crate::risk::validate::evaluate(&req, &ctx_tradable(), &registry)
                .codes()
                .contains(&ViolationCode::NotTradable);

            let human = matches!(role, Some(r) if r != SERVICE);
            let allowed = (human && dynamic) || (role == Some(SERVICE) && armed && answer == Ok(true));
            if synthetic && exit == 0 {
                proptest::prop_assert_eq!(refused, !allowed);
            } else {
                proptest::prop_assert!(!refused, "an exit or a registry instrument is never refused by the rule");
            }
            if role == Some(SERVICE) && synthetic && exit == 0 && !refused {
                proptest::prop_assert!(armed && answer == Ok(true));
            }
        }
    }
    /// #90: a bot's out-of-hours equity market ENTRY queues for the open and
    /// is refused; everything that does not queue on a stale decision passes.
    #[test]
    fn only_an_out_of_hours_equity_market_entry_queues_for_the_open() {
        use common::session::UsSessionPhase as P;
        use contracts::registry::AssetClass;
        let entry = super::OrderRequest {
            order_type: "market".into(),
            protective_stop_px: Some("100".into()),
            ..Default::default()
        };
        for phase in [P::Closed, P::PreMarket, P::AfterHours] {
            assert!(
                super::queues_for_next_open(&entry, AssetClass::UsEquity, phase),
                "{phase:?}"
            );
        }
        let bracket = super::OrderRequest {
            order_type: "market".into(),
            order_class: "bracket".into(),
            ..Default::default()
        };
        assert!(super::queues_for_next_open(
            &bracket,
            AssetClass::UsEquity,
            P::Closed
        ));

        assert!(
            !super::queues_for_next_open(&entry, AssetClass::UsEquity, P::Regular),
            "regular session"
        );
        assert!(
            !super::queues_for_next_open(&entry, AssetClass::Crypto, P::Closed),
            "crypto has no session"
        );
        let routed = super::OrderRequest {
            order_type: "limit".into(),
            extended_hours: true,
            ..entry.clone()
        };
        assert!(
            !super::queues_for_next_open(&routed, AssetClass::UsEquity, P::AfterHours),
            "extended limit"
        );
        let exit = super::OrderRequest {
            order_type: "market".into(),
            side: "sell".into(),
            ..Default::default()
        };
        assert!(
            !super::queues_for_next_open(&exit, AssetClass::UsEquity, P::Closed),
            "an exit"
        );
    }

    /// Only a plain market order converts. A bracket is refused by the broker
    /// with `extended_hours` outright, so converting one would manufacture a
    /// rejection; a limit already carries a price the caller chose; and an order
    /// that already set the flag was placed by someone who asked.
    #[test]
    fn only_a_plain_market_order_converts_to_an_extended_limit() {
        let market = OrderRequest {
            order_type: "market".into(),
            ..Default::default()
        };
        assert!(is_extended_convertible_shape(&market));

        for (label, req) in [
            (
                "bracket",
                OrderRequest {
                    order_class: "bracket".into(),
                    ..market.clone()
                },
            ),
            (
                "limit",
                OrderRequest {
                    order_type: "limit".into(),
                    ..market.clone()
                },
            ),
            (
                "already extended",
                OrderRequest {
                    extended_hours: true,
                    ..market.clone()
                },
            ),
        ] {
            assert!(
                !is_extended_convertible_shape(&req),
                "{label} must not be converted"
            );
        }
    }
    use super::*;
    use contracts::registry::Registry;

    #[test]
    fn crypto_position_lookup_uses_slashless_stream_symbol() {
        let reg = Registry::load_default().unwrap();
        let v = reg.get("BTC-USD.X").unwrap().venues.get("alpaca").unwrap();
        assert_eq!(v.symbol, "BTC/USD");
        assert_eq!(position_lookup_symbol(v), "BTCUSD");
    }

    #[test]
    fn equity_position_lookup_falls_back_to_plain_symbol() {
        let reg = Registry::load_default().unwrap();
        let v = reg.get("AAPL.US").unwrap().venues.get("alpaca").unwrap();
        assert_eq!(position_lookup_symbol(v), "AAPL");
    }

    #[test]
    fn map_positions_resolves_alpaca_symbol_to_canonical_instrument_id() {
        let reg = Registry::load_default().unwrap();
        let raw = vec![crate::submit::alpaca::BrokerPosition {
            symbol: "AAPL".to_string(),
            qty: "10".to_string(),
            avg_entry_price: "150.25".to_string(),
            asset_class: Some("us_equity".to_string()),
        }];
        let views = map_positions(unvalued(raw), &reg);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].instrument_id, "AAPL.US");
        assert_eq!(views[0].qty, "10");
        assert_eq!(views[0].avg_price, "150.25");
    }

    fn unvalued(
        raw: Vec<crate::submit::alpaca::BrokerPosition>,
    ) -> Vec<(
        crate::submit::alpaca::BrokerPosition,
        crate::submit::alpaca::BrokerPositionValuation,
    )> {
        raw.into_iter().map(|p| (p, Default::default())).collect()
    }

    /// Gap #25: the broker's figures pass through at their wire scale, and an
    /// omitted one is JSON null, never "0".
    #[test]
    fn map_positions_carries_the_broker_valuation_and_nulls_what_it_omits() {
        let reg = Registry::load_default().unwrap();
        let d = |s: &str| Some(s.parse::<Decimal>().unwrap());
        let v = crate::submit::alpaca::BrokerPositionValuation {
            side: Some("long".into()),
            market_value: d("14.672674"),
            cost_basis: d("14.66533"),
            unrealized_pl: d("0.007344"),
            unrealized_plpc: d("0.0005"),
            current_price: None,
        };
        let views = map_positions(vec![(bp("BTCUSD", "0.00022948", Some("crypto")), v)], &reg);
        let j = serde_json::to_value(&views[0]).unwrap();
        assert_eq!(j["instrument_id"], "BTC-USD.X");
        assert_eq!(j["market_value"], "14.672674");
        assert_eq!(j["cost_basis"], "14.66533");
        assert_eq!(j["unrealized_pl"], "0.007344");
        assert_eq!(j["unrealized_plpc"], "0.0005");
        assert_eq!(j["side"], "long");
        assert!(j["current_price"].is_null(), "omitted is null, not \"0\"");

        let bare = map_positions(unvalued(vec![bp("AAPL", "1", Some("us_equity"))]), &reg);
        let j = serde_json::to_value(&bare[0]).unwrap();
        for k in [
            "side",
            "market_value",
            "cost_basis",
            "unrealized_pl",
            "unrealized_plpc",
            "current_price",
        ] {
            assert!(j[k].is_null(), "{k}");
        }
    }

    #[test]
    fn map_positions_reports_what_it_skipped() {
        let reg = Registry::load_default().unwrap();
        let (views, skipped) = map_positions_reporting(
            unvalued(vec![
                bp("WOOFUSD", "1", Some("crypto")),
                bp("AAPL", "not-a-number", Some("us_equity")),
                bp("BTCUSD", "0.5", Some("crypto")),
            ]),
            &reg,
        );
        assert_eq!(views.len(), 1);
        assert_eq!(skipped, vec!["WOOFUSD".to_string(), "AAPL".to_string()]);
    }

    fn bp(symbol: &str, qty: &str, class: Option<&str>) -> crate::submit::alpaca::BrokerPosition {
        crate::submit::alpaca::BrokerPosition {
            symbol: symbol.to_string(),
            qty: qty.to_string(),
            avg_entry_price: "100".to_string(),
            asset_class: class.map(str::to_string),
        }
    }

    #[test]
    fn map_positions_keeps_an_unregistered_equity_under_its_synthetic_id() {
        // DECISIONS 20 / PLAN A2: before, an equity outside instruments.yaml
        // was dropped from the account-wide view (principle 9 says it must
        // show account-wide).
        let reg = Registry::load_default().unwrap();
        let views = map_positions(
            unvalued(vec![
                bp("F", "3", Some("us_equity")),
                bp("AAPL", "5", Some("us_equity")),
            ]),
            &reg,
        );
        let ids: Vec<&str> = views.iter().map(|v| v.instrument_id.as_str()).collect();
        assert_eq!(ids, ["F.US", "AAPL.US"]);
    }

    #[test]
    fn map_positions_skips_an_unmapped_symbol_rather_than_failing_the_batch() {
        // An unknown crypto pair, or a position with no asset class, still
        // cannot be filed under any id.
        let reg = Registry::load_default().unwrap();
        let raw = vec![
            bp("WOOFUSD", "1", Some("crypto")),
            bp("NOPE", "1", None),
            bp("AAPL", "5", Some("us_equity")),
        ];
        let views = map_positions(unvalued(raw), &reg);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].instrument_id, "AAPL.US");
    }

    #[test]
    fn map_positions_skips_a_non_decimal_qty_rather_than_failing_the_batch() {
        let reg = Registry::load_default().unwrap();
        let raw = vec![crate::submit::alpaca::BrokerPosition {
            symbol: "AAPL".to_string(),
            qty: "not-a-number".to_string(),
            avg_entry_price: "100".to_string(),
            asset_class: Some("us_equity".to_string()),
        }];
        assert!(map_positions(unvalued(raw), &reg).is_empty());
    }

    #[test]
    fn map_equity_parses_both_fields() {
        let acct = crate::submit::alpaca::BrokerAccount {
            equity: "103508.771929824".to_string(),
            last_equity: "100000".to_string(),
        };
        let view = map_equity(acct).unwrap();
        assert_eq!(view.equity, "103508.771929824");
        assert_eq!(view.last_equity, "100000");
    }

    fn summary() -> crate::submit::alpaca::BrokerAccountSummary {
        crate::submit::alpaca::BrokerAccountSummary {
            status: "ACTIVE".into(),
            crypto_status: Some("ACTIVE".into()),
            currency: Some("USD".into()),
            equity: "103508.771929824".parse().unwrap(),
            last_equity: "100000".parse().unwrap(),
            cash: "32318.81".parse().unwrap(),
            buying_power: "64637.62".parse().unwrap(),
            regt_buying_power: None,
            daytrading_buying_power: None,
            non_marginable_buying_power: Some("32318.81".parse().unwrap()),
            multiplier: "4".into(),
            shorting_enabled: true,
            pattern_day_trader: None,
            daytrade_count: None,
            trading_blocked: false,
            account_blocked: false,
            transfers_blocked: false,
            trade_suspended_by_user: false,
        }
    }

    #[test]
    fn map_account_summary_keeps_decimal_scale_and_absent_fields() {
        let v = map_account_summary(summary());
        assert_eq!(v.equity, "103508.771929824");
        assert_eq!(v.buying_power, "64637.62");
        assert_eq!(v.non_marginable_buying_power.as_deref(), Some("32318.81"));
        assert_eq!(v.regt_buying_power, None);
        assert!(!v.trading_blocked);
    }

    #[test]
    fn an_absent_pdt_flag_serializes_as_null_never_false() {
        let json = serde_json::to_value(map_account_summary(summary())).unwrap();
        assert!(json["pattern_day_trader"].is_null(), "{json}");
        assert!(json["daytrade_count"].is_null(), "{json}");
        assert!(
            json["buying_power"].is_string(),
            "money is a string: {json}"
        );
    }

    #[test]
    fn map_equity_rejects_a_non_decimal_field() {
        let acct = crate::submit::alpaca::BrokerAccount {
            equity: "garbage".to_string(),
            last_equity: "100000".to_string(),
        };
        assert!(map_equity(acct).is_none());
    }

    #[test]
    fn map_ledger_positions_renders_decimals_as_strings_verbatim() {
        let rows = vec![
            ("AAPL.US".to_string(), Decimal::from_str("10").unwrap()),
            ("BTC-USD.X".to_string(), Decimal::from_str("0.001").unwrap()),
            ("SOXL.US".to_string(), Decimal::from_str("-5").unwrap()),
        ];
        let views = map_ledger_positions(rows);
        assert_eq!(views.len(), 3);
        assert_eq!(views[0].instrument_id, "AAPL.US");
        assert_eq!(views[0].net_qty, "10");
        assert_eq!(views[1].net_qty, "0.001");
        // A short is a negative net, not an absent row.
        assert_eq!(views[2].net_qty, "-5");
    }

    #[test]
    fn map_ledger_positions_preserves_scale_rather_than_normalizing() {
        // "0.50" and "0.5" are the same number but not the same string. The
        // wire carries the ledger's own rendering; the UI compares as Decimal
        // (never as a string) and displays verbatim.
        let rows = vec![("AAPL.US".to_string(), Decimal::from_str("0.50").unwrap())];
        assert_eq!(map_ledger_positions(rows)[0].net_qty, "0.50");
    }

    #[test]
    fn map_ledger_positions_on_a_flat_book_is_empty_not_an_error() {
        assert!(map_ledger_positions(Vec::new()).is_empty());
    }

    #[test]
    fn the_mcp_servers_empty_object_body_still_deserializes() {
        // services/mcp-server/src/server.rs:307-313 posts `json!({})` with a JSON
        // content-type. If `client_order_id` were required, that call would start
        // 400ing -- a live regression in a shipped tool. DO NOT make the field
        // required.
        let parsed: CloseRequest = serde_json::from_str("{}").expect("{} must deserialize");
        assert_eq!(parsed.client_order_id, None);
    }

    #[test]
    fn a_supplied_close_client_order_id_deserializes() {
        let parsed: CloseRequest = serde_json::from_str(
            r#"{"client_order_id":"capy-1f9a2c3d-4e5b-6a7b-8c9d-0e1f2a3b4c5d"}"#,
        )
        .expect("a supplied id must deserialize");
        assert_eq!(
            parsed.client_order_id.as_deref(),
            Some("capy-1f9a2c3d-4e5b-6a7b-8c9d-0e1f2a3b4c5d")
        );
    }

    // ---- T-BL3: the EXTRACTOR, not just serde -------------------------
    //
    // The three tests above exercise `serde_json::from_str`. None of them
    // touches `Option<Json<CloseRequest>>`, which is what actually decides
    // whether a request with no body — or no `Content-Type` — reaches the
    // handler at all. That path was covered only by live curl.
    //
    // **The contract these pin: the body is genuinely optional, and that is
    // deliberate.** The tolerance was originally an accommodation for
    // `web/src/api/orders.ts`, which sent neither body nor content type and
    // was deleted with `web/` in SP5 — so it briefly had no caller at all, and
    // the open question was whether to tighten it. It is being **kept**, for
    // two reasons that do not depend on who calls it today: `POST
    // /positions/{id}/close` is a public authenticated route that a runbook or
    // an operator's `curl` can reach, and "no body" has an unambiguous meaning
    // here (no caller-minted idempotency key) which the handler already
    // implements. Tightening would trade a tolerance that is now tested for a
    // rejection that would not be.

    /// A router with the real extractor, echoing what it received. No state,
    /// no database — this is about the extractor and nothing else.
    fn close_extractor_router() -> axum::Router {
        async fn probe(body: Option<Json<CloseRequest>>) -> String {
            match body {
                None => "none".to_string(),
                Some(Json(b)) => format!("some:{}", b.client_order_id.unwrap_or_default()),
            }
        }
        axum::Router::new().route("/close", axum::routing::post(probe))
    }

    async fn post_close(content_type: Option<&str>, body: &'static str) -> (StatusCode, String) {
        use tower::ServiceExt;
        let mut req = axum::http::Request::builder().method("POST").uri("/close");
        if let Some(ct) = content_type {
            req = req.header("content-type", ct);
        }
        let resp = close_extractor_router()
            .oneshot(req.body(axum::body::Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn a_close_with_no_body_and_no_content_type_reaches_the_handler() {
        // THE branch that had no automated coverage in any language. If this
        // ever 415s or 400s instead, every body-less caller breaks.
        let (status, body) = post_close(None, "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, "none");
    }

    #[tokio::test]
    async fn a_close_with_a_json_body_delivers_the_supplied_key() {
        let (status, body) =
            post_close(Some("application/json"), r#"{"client_order_id":"capy-1"}"#).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, "some:capy-1");
    }

    #[tokio::test]
    async fn the_mcp_servers_empty_object_reaches_the_handler_through_the_extractor() {
        // The serde test above proves `{}` deserializes; this proves it also
        // gets past the extractor, which is what mcp-server actually depends on.
        let (status, body) = post_close(Some("application/json"), "{}").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, "some:");
    }

    #[tokio::test]
    async fn a_malformed_json_body_is_rejected_rather_than_silently_treated_as_absent() {
        // The one case where "optional" must NOT mean "ignore it". A caller
        // that meant to send a key and garbled it must be told, not quietly
        // given a server-minted one -- that is how a retry loses its dedup.
        let (status, _) = post_close(Some("application/json"), "{not json").await;
        assert!(
            status.is_client_error(),
            "a malformed body must be a client error, got {status}"
        );
    }

    #[test]
    fn an_unknown_field_in_a_close_body_is_ignored_not_fatal() {
        // Lenient here is correct: this is not the strategy spec (which stays
        // strict per CLAUDE.md). A future caller adding a field must not 400 an
        // older core-api mid-rollout.
        let parsed: CloseRequest = serde_json::from_str(r#"{"client_order_id":null,"note":"hi"}"#)
            .expect("must deserialize");
        assert_eq!(parsed.client_order_id, None);
    }

    /// `F-22`: what `place` now refuses before the gap gate, and
    /// `submit_order_with` still refuses for close and flatten. Pure, so a
    /// refusal costs no read.
    #[test]
    fn pre_submit_refusals_need_no_read() {
        let registry = Registry::load_default().unwrap();
        let entry = |px: Option<&str>| OrderRequest {
            instrument_id: "SOXL.US".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            qty: Some("1".into()),
            limit_price: Some("100".into()),
            protective_stop_px: px.map(str::to_string),
            ..Default::default()
        };
        assert_eq!(pre_submit_refusal(&entry(None), &registry), None);
        assert_eq!(pre_submit_refusal(&entry(Some("95")), &registry), None);
        let orphan = OrderRequest {
            strategy_version: Some(2),
            ..entry(None)
        };
        assert_eq!(
            pre_submit_refusal(&orphan, &registry),
            Some((
                StatusCode::BAD_REQUEST,
                "strategy_version requires strategy_id".to_string()
            ))
        );
        assert_eq!(
            pre_submit_refusal(&entry(Some("ninety")), &registry),
            Some((
                StatusCode::BAD_REQUEST,
                "protective_stop_px must be a decimal string".to_string()
            ))
        );
        // Through the entry: refused by `protective_stop_refusal`.
        let (code, why) = pre_submit_refusal(&entry(Some("101")), &registry).unwrap();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(why.contains("wrong side"), "{why}");
        // A crypto sell's post-fill stop would buy back what was sold.
        let crypto_sell = OrderRequest {
            instrument_id: "BTC-USD.X".into(),
            side: "sell".into(),
            order_type: "market".into(),
            limit_price: None,
            ..entry(Some("60000"))
        };
        assert!(pre_submit_refusal(&crypto_sell, &registry).is_some());
    }

    /// A `strategy_version` with no `strategy_id` is a caller bug: it would
    /// store an orphan that no attribution key can ever name. Rejected at the
    /// boundary rather than normalized — the posture `client_id::validate` also
    /// takes. The two legal shapes on either side of it must stay legal: an id
    /// with no version is what a file-mode bot boot sends, and neither field is
    /// what every manual order sends.
    #[test]
    fn a_strategy_version_without_an_id_is_an_orphan_and_nothing_else_is() {
        let orphan = OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            strategy_version: Some(3),
            ..Default::default()
        };
        assert!(orphan_strategy_version(&orphan), "version with no id");

        let paired = OrderRequest {
            strategy_id: Some("btc-reversion-v1".into()),
            ..orphan.clone()
        };
        assert!(
            !orphan_strategy_version(&paired),
            "both set is the bot shape"
        );

        let manual = OrderRequest {
            strategy_version: None,
            ..orphan.clone()
        };
        assert!(!orphan_strategy_version(&manual), "neither set is manual");

        let id_only = OrderRequest {
            strategy_id: Some("btc-reversion-v1".into()),
            strategy_version: None,
            ..orphan
        };
        assert!(
            !orphan_strategy_version(&id_only),
            "an id with no version is the file-mode bot shape and must stay legal"
        );
    }

    /// Extended hours is the operator's to request and nobody else's. The
    /// decision (2026-08-16) was "only if I request", so the discriminator is
    /// the authenticated principal — NOT `strategy_id`, which is wire-settable
    /// metadata a caller can simply omit, and which `OrderRequest` documents as
    /// something that must never influence the order sent to the broker.
    #[test]
    fn only_a_human_principal_may_request_extended_hours() {
        assert!(may_request_extended_hours(Some(
            crate::auth::session::ROLE_ADMIN
        )));
        assert!(may_request_extended_hours(Some("operator")));
    }

    #[test]
    fn the_service_token_may_not_request_extended_hours() {
        // agent-runner and bot-runtime hold this token. A bot that sets the
        // flag is told so; it is never quietly stripped, because a caller that
        // believes it queued an extended-hours order and did not would find
        // out from a missed fill.
        assert!(!may_request_extended_hours(Some(
            crate::auth::session::ROLE_SERVICE
        )));
    }

    #[test]
    fn no_principal_at_all_may_not_request_extended_hours() {
        // `AUTH_ENABLED=false` mounts no `require_auth`, so there is no
        // `AuthedUser` to read. Fail closed, exactly as `strategy_registry`'s
        // guard does: with no principal we cannot establish that a human asked
        // for this, and "the operator asked" is the entire premise.
        assert!(!may_request_extended_hours(None));
    }

    /// An extended-session close with no reliable price is refused for a
    /// person and sent as a market order for the next open for a service:
    /// an operator can read the refusal and choose, and a bot does not retry
    /// a refused exit. No principal fails closed, sending nothing (it never
    /// gets this far: no principal may act in the extended session at all).
    #[test]
    fn only_a_service_close_without_a_price_queues_for_the_open() {
        assert_eq!(
            unpriced_close(Some(crate::auth::session::ROLE_SERVICE)),
            UnpricedClose::QueueForOpen
        );
        assert_eq!(unpriced_close(Some("operator")), UnpricedClose::Refuse);
        assert_eq!(
            unpriced_close(Some(crate::auth::session::ROLE_ADMIN)),
            UnpricedClose::Refuse
        );
        assert_eq!(unpriced_close(None), UnpricedClose::Refuse);
    }

    /// After a pre-close cancel the close is sent at the re-read's limit when
    /// there is one, and otherwise at the price read before the cancel: never
    /// refused once the protection is gone.
    #[test]
    fn a_close_after_a_cancel_takes_the_fresh_limit_or_keeps_its_own() {
        let d = |s: &str| Decimal::from_str_exact(s).unwrap();
        assert_eq!(
            limit_after_cancel(d("335.52"), Some(d("335.40"))),
            d("335.40")
        );
        assert_eq!(limit_after_cancel(d("335.52"), None), d("335.52"));
    }
}
