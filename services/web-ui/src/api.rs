//! The `#[server]` functions web-ui's screens call. Each one is a thin proxy
//! to core-api: on the server they forward the browser's session cookie via
//! `server::proxy` and relay core-api's response; on the client the
//! `#[server]` macro generates the network-calling stub automatically. web-ui
//! never validates a password, mints a session, or otherwise decides auth —
//! core-api does (CLAUDE.md principle #1).

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// The authenticated user, as returned by core-api's `GET /auth/me`.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct UserView {
    pub username: String,
    pub role: String,
}

/// One row of core-api's `GET /leaderboard`, mirrored verbatim
/// (`services/core-api/src/leaderboard.rs::LeaderboardEntry`). A strategy
/// with no backtest yet is still listed, with `rank`/`score` and every metric
/// `None` — it must be shown, not filtered out. `realized_pnl` is a decimal
/// string that is real FIFO-attributed realized P&L (see
/// `services/core-api/src/leaderboard.rs` module doc and
/// `docs/superpowers/specs/2026-07-27-live-pnl-fifo-attribution-design.md`).
/// Every numeric field here is a `String` on the wire (money is never a
/// float, CLAUDE.md principle #4) and must render verbatim, never parsed to
/// `f64`.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct LeaderboardEntry {
    pub rank: Option<u32>,
    pub id: String,
    pub sharpe: Option<String>,
    pub total_return_pct: Option<String>,
    pub max_drawdown_pct: Option<String>,
    pub num_trades: Option<i64>,
    pub realized_pnl: String,
    pub score: Option<String>,
}

/// Classify a `reqwest::Error` into a safe, static summary for server-side
/// logs. Deliberately never interpolates the error's `Display` — for a
/// connect/timeout failure that can embed `CORE_API_URL` (an internal
/// host:port), which must never cross into a log line, let alone the
/// browser-facing error this classification feeds alongside.
#[cfg(feature = "server")]
fn safe_error_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timeout"
    } else if e.is_connect() {
        "connect"
    } else if e.is_decode() {
        "decode"
    } else if e.is_body() {
        "body"
    } else if e.is_request() {
        "request"
    } else {
        "other"
    }
}

/// Proxy `POST /auth/login` to core-api. Never logs `username`/`password`/
/// `totp` — only the boolean success result crosses back to the browser.
#[server]
pub async fn login(
    username: String,
    password: String,
    totp: Option<String>,
) -> Result<bool, ServerFnError> {
    // Layer one: this call must have come from our own page. core-api cannot
    // help here — `POST /auth/login` is a public route, never wrapped by
    // `require_auth`, so it carries no CSRF check of its own.
    crate::server::origin::require_same_origin("login")?;

    // The body core-api's `POST /auth/login` expects. `code` is core-api's
    // TOTP field name (`LoginReq.code` in
    // `services/core-api/src/auth/http.rs`); core-api always requires MFA,
    // so an absent `totp` is forwarded as an empty string rather than
    // omitted — core-api will then fail the request with its own `invalid
    // credentials` response, exactly as if a human typed nothing into the
    // code field. web-ui does not decide this; it forwards. Declared local
    // to this function (not module-level) so it only exists in the
    // server-only body the `#[server]` macro compiles behind
    // `cfg(feature = "server")` — never in the client's WASM bundle.
    #[derive(Serialize)]
    struct LoginBody<'a> {
        username: &'a str,
        password: &'a str,
        code: &'a str,
    }

    let code = totp.as_deref().unwrap_or("");
    let body = LoginBody {
        username: &username,
        password: &password,
        code,
    };

    let resp = crate::server::proxy::forward_post_json("/auth/login", &body)
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/auth/login",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    // Any non-2xx (bad credentials, missing/incorrect TOTP, rate limited,
    // MFA not enrolled) is reported as "did not succeed", not an error --
    // the caller doesn't get to distinguish *why* login failed, matching
    // core-api's own anti-enumeration posture.
    Ok(resp.status().is_success())
}

/// Proxy `GET /auth/me` to core-api using the forwarded session cookie.
/// `Ok(None)` on 401 (unauthenticated); `Ok(Some(user))` on success.
#[server]
pub async fn current_user() -> Result<Option<UserView>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/auth/me")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/auth/me",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(ServerFnError::new(format!(
            "core-api returned {}",
            resp.status()
        )));
    }

    let user: UserView = resp.json().await.map_err(|e| {
        tracing::warn!(
            path = "/auth/me",
            kind = safe_error_kind(&e),
            "failed to parse core-api response"
        );
        ServerFnError::new("could not reach core-api")
    })?;
    Ok(Some(user))
}

/// Fetch this session's CSRF token from core-api's `GET /auth/csrf`.
///
/// The token is a *synchronizer* token — core-api checks it against the
/// session row, not against a cookie — so it is safe to hand to the page and
/// pass back as an argument to a mutating server function. It is NOT safe for
/// a mutating server function to call this itself on the caller's behalf:
/// that would supply the correct token for a forged request and core-api's
/// check could never fail (spec finding C1). Fetch it here, pass it in there.
#[server]
pub async fn csrf_token() -> Result<String, ServerFnError> {
    #[derive(Deserialize)]
    struct CsrfResp {
        csrf_token: String,
    }

    let resp = crate::server::proxy::forward_get("/auth/csrf")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/auth/csrf",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("csrf token unavailable"));
    }

    // Never logged, never rendered — it goes into page state and comes back
    // as a server-fn argument.
    Ok(resp
        .json::<CsrfResp>()
        .await
        .map_err(|_| ServerFnError::new("csrf response was not understood"))?
        .csrf_token)
}

/// core-api's `GET /capabilities` (`services/core-api/src/capabilities.rs`).
/// `mode` is `"paper"` or `"live"`, derived server-side from the configured
/// broker base URL — never from anything the browser supplies. Treat any
/// other value as unknown, not as paper.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct CapabilitiesView {
    pub submit_enabled: bool,
    pub admin_available: bool,
    pub mode: String,
}

/// Proxy `GET /capabilities` to core-api using the forwarded session cookie.
/// Errors are deliberately *not* softened into a default here: the caller
/// must be able to tell "core-api says paper" from "we do not know", because
/// rendering an unknown deployment as paper would reassure an operator who
/// might be pointed at live.
#[server]
pub async fn capabilities() -> Result<CapabilitiesView, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/capabilities")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/capabilities",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("capabilities unavailable"));
    }

    resp.json::<CapabilitiesView>()
        .await
        .map_err(|_| ServerFnError::new("capabilities response was not understood"))
}

/// Proxy `GET /leaderboard` to core-api using the forwarded session cookie.
/// Auth-required on core-api's side; `RequireAuth` (the guarded route this
/// is mounted behind) already ensures a session exists before this runs, but
/// a 401 here (e.g. a session that expired between the guard's check and
/// this call) is still surfaced as an error rather than an empty list, so
/// the screen can show it instead of silently rendering nothing.
#[server]
pub async fn leaderboard() -> Result<Vec<LeaderboardEntry>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/leaderboard")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/leaderboard",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new(format!(
            "core-api returned {}",
            resp.status()
        )));
    }

    let entries: Vec<LeaderboardEntry> = resp.json().await.map_err(|e| {
        tracing::warn!(
            path = "/leaderboard",
            kind = safe_error_kind(&e),
            "failed to parse core-api response"
        );
        ServerFnError::new("could not reach core-api")
    })?;
    Ok(entries)
}

/// A historical 1m candle for the dashboard chart, read directly from
/// TimescaleDB via `marketdata-store` — the documented market-data
/// exception (the same direct-Timescale read `mcp-server`'s `get_bars` tool
/// uses); this keeps core-api lean and is unrelated to the order path
/// (CLAUDE.md principle #2 governs orders, not market-data reads). OHLCV
/// fields are decimal strings on the wire (money is never a float, CLAUDE.md
/// principle #4) — the chart parses them at its own rendering boundary
/// (Task 4), never here.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct BarView {
    pub ts_ns: i64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub volume: String,
}

/// Map a `spec_engine::Bar` (Decimal OHLCV) to the wire view. Mirrors
/// `services/mcp-server/src/bars.rs::bar_to_view` (same shape, same
/// decimal-string posture) — web-ui reads Timescale directly rather than
/// proxying through MCP, so the mapping is duplicated at this call site
/// rather than shared, matching the existing `mcp-server` pattern.
#[cfg(feature = "server")]
fn bar_to_view(b: &spec_engine::Bar) -> BarView {
    BarView {
        ts_ns: b.ts_ns,
        open: b.open.to_string(),
        high: b.high.to_string(),
        low: b.low.to_string(),
        close: b.close.to_string(),
        volume: b.volume.to_string(),
    }
}

/// Hard cap on bars returned by one `bars` call. A 1m chart doesn't need
/// unbounded history; this keeps a mistaken or huge `[from_ns, to_ns)`
/// window from blowing up the response payload.
#[cfg(feature = "server")]
const MAX_BARS: usize = 5000;

/// Classify a `marketdata_store::MarketDataStoreError` into a safe, static
/// summary for server-side logs. Both variants wrap an inner `sqlx::Error`
/// whose `Display` can embed connection details (host/DSN fragments on some
/// driver-level failures); this never touches the inner error, only the
/// variant tag, so a DB host can never leak into a log line.
#[cfg(feature = "server")]
fn safe_store_error_kind(e: &marketdata_store::MarketDataStoreError) -> &'static str {
    match e {
        marketdata_store::MarketDataStoreError::Query(_) => "query",
        marketdata_store::MarketDataStoreError::Row(_) => "row",
    }
}

/// Read 1m candles for `instrument_id` in `[from_ns, to_ns)` directly from
/// TimescaleDB via `marketdata-store`. A per-call connect is acceptable at
/// dev scale (mirrors `mcp-server`'s pattern); any failure — connect or
/// query — is logged server-side as a safe kind tag only (never the raw
/// error, which can embed the DB host) and surfaced to the browser as a
/// generic message, matching the SP1 posture in `login`/`current_user`
/// above.
#[server]
pub async fn bars(
    instrument_id: String,
    span: String,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<BarView>, ServerFnError> {
    let pool = marketdata_store::connect(&marketdata_store::PgConfig::from_env())
        .await
        .map_err(|_| {
            tracing::warn!(
                path = "bars",
                kind = "connect",
                "marketdata-store connect failed"
            );
            ServerFnError::new("could not load bars")
        })?;

    let raw_bars = marketdata_store::fetch_bars(&pool, &instrument_id, &span, from_ns, to_ns)
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "bars",
                kind = safe_store_error_kind(&e),
                "fetch_bars failed"
            );
            ServerFnError::new("could not load bars")
        })?;

    let mut views: Vec<BarView> = raw_bars.iter().map(bar_to_view).collect();
    if views.len() > MAX_BARS {
        // Keep the most recent MAX_BARS bars (highest ts_ns) — fetch_bars
        // returns rows ordered ascending by ts_open_ns, so the tail is the
        // most recent history, which is what a chart wants when a caller
        // requests a window wider than the cap.
        let excess = views.len() - MAX_BARS;
        views.drain(0..excess);
    }
    Ok(views)
}

/// One row of core-api's `GET /orders`, mirrored field-for-field from
/// `services/core-api/src/submit/orders.rs::OrderView`.
///
/// `order_id` is *our* id — it is the `client_order_id`
/// (`core-api/src/oms/state.rs::order_id_of`) — and `broker_order_id` is
/// Alpaca's, on the same row.
///
/// **`side`/`status`/`origin` use a different vocabulary from the gateway
/// websocket.** This endpoint renders the proto `as_str_name()` constants
/// (`"BUY"`, `"FILLED"`, `"STATUS_UNSPECIFIED"`); the WS renders the gateway's
/// lowercase dotted-event spelling (`"buy"`, `"filled"`). Anything merging the
/// two must collapse them through `contracts::ws::{canonical_side,
/// canonical_status}` — see `crate::trading::blotter`. Every money field is a
/// decimal string and renders verbatim (CLAUDE.md principle #4).
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct OrderView {
    pub order_id: String,
    pub broker_order_id: String,
    pub instrument_id: String,
    pub side: String,
    pub status: String,
    pub origin: String,
    pub qty: String,
    pub filled_qty: String,
    pub avg_fill_px: Option<String>,
    pub limit_px: Option<String>,
    pub reason: String,
    pub ts_ns: i64,
}

/// One row of core-api's `GET /positions` — **broker truth**, a live Alpaca
/// read mapped through the instrument registry
/// (`core-api/src/submit/http.rs::PositionView`). `qty` is negative for a
/// short. This is not the number a Close acts on; see [`LedgerPositionView`].
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct PositionView {
    pub instrument_id: String,
    pub qty: String,
    pub avg_price: String,
}

/// One row of core-api's `GET /positions/ledger` — the Postgres ledger net
/// (`core-api/src/submit/db.rs::net_position`), which is the number
/// `POST /positions/{id}/close` actually acts on (spec finding I3). Zero nets
/// are excluded server-side, so every row here is a live position.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct LedgerPositionView {
    pub instrument_id: String,
    pub net_qty: String,
}

/// Proxy `GET /orders` to core-api using the forwarded session cookie.
///
/// No query string: core-api defaults to the 100 most-recently-updated rows
/// (`submit/orders.rs::list_orders`, hard-capped at 500). Deliberately seeded
/// from HTTP rather than from the WS snapshot — the snapshot rebuilds an
/// unbounded Redis set with N sequential GETs on every subscribe, and the
/// client re-subscribes on every reconnect.
#[server]
pub async fn orders() -> Result<Vec<OrderView>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/orders")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/orders",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("orders unavailable"));
    }

    resp.json::<Vec<OrderView>>()
        .await
        .map_err(|_| ServerFnError::new("orders response was not understood"))
}

/// Proxy `GET /positions` (broker truth) to core-api.
#[server]
pub async fn positions() -> Result<Vec<PositionView>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/positions")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/positions",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("positions unavailable"));
    }

    resp.json::<Vec<PositionView>>()
        .await
        .map_err(|_| ServerFnError::new("positions response was not understood"))
}

/// Proxy `GET /positions/ledger` to core-api. This is the number a Close
/// would act on, so it must never be silently defaulted on error — an empty
/// list and "we could not ask" are different facts and the caller has to be
/// able to tell them apart.
#[server]
pub async fn ledger_positions() -> Result<Vec<LedgerPositionView>, ServerFnError> {
    let resp = crate::server::proxy::forward_get("/positions/ledger")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/positions/ledger",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            ServerFnError::new("could not reach core-api")
        })?;

    if !resp.status().is_success() {
        return Err(ServerFnError::new("ledger positions unavailable"));
    }

    resp.json::<Vec<LedgerPositionView>>()
        .await
        .map_err(|_| ServerFnError::new("ledger positions response was not understood"))
}

/// The `x-csrf-token` value to send for a mutating request.
///
/// `None` becomes the empty string rather than "do not submit". With
/// `AUTH_ENABLED=false` core-api never mounts `/auth/csrf` (`main.rs:197-200`),
/// so [`crate::csrf::use_csrf_token`] returns `None` permanently — and core-api
/// enforces no CSRF check on `POST /orders` in that mode either, so the header
/// is simply ignored. Gating submission on the token's presence would leave
/// mutating controls dead for the lifetime of every dev and CI deployment.
///
/// The server stays the authority: a deployment that *does* require a token
/// answers 403, which reaches the operator as
/// [`crate::order::state::SubmitOutcome::Forbidden`] rather than as a silently
/// disabled button. Sending a request without a token is never itself harmful
/// — `require_same_origin` still runs, and core-api still refuses it wherever
/// it matters.
pub fn csrf_header_value(token: Option<&str>) -> &str {
    token.unwrap_or("")
}

/// Proxy `POST /orders` to core-api. **The only mutating call in this branch.**
///
/// Two independent guards, in this order:
///
/// 1. [`crate::server::origin::require_same_origin`] as the literal first
///    statement, before the body is touched.
///    `dioxus-fullstack-0.7.9/src/magic.rs:542-551` decodes a server-fn body
///    with no `Content-Type` check, so a cross-site
///    `<form enctype="text/plain">` is a CORS-simple, never-preflighted request
///    this function would otherwise parse. `SameSite=Strict` is same-*site*,
///    not same-*origin*, and does not cover it (spec finding C1).
/// 2. core-api's own CSRF check, fed by the token the **page** passes in.
///    This function must never fetch the token itself: doing so would supply
///    the correct token on a forged request's behalf and core-api's check could
///    never fail.
///
/// Errors are classified, not propagated: a transport failure returns
/// `Ok(SubmitOutcome::Unreachable)` rather than `Err`, because the order's fate
/// is genuinely unknown and the operator must be offered a retry with the
/// **same** idempotency key. An `Err` from this function means the *request
/// itself* was refused (the origin guard), which is not retryable.
///
/// Never logs `request`, `csrf_token`, or the response body. Only the status
/// code and a fixed error kind reach the log — core-api's error envelope
/// embeds internal state (`"map: ..."`, `"write_ahead: ..."`,
/// `"place_order: ..."`) that must not be persisted or surfaced.
#[server]
pub async fn place_order(
    request: crate::order::request::OrderRequest,
    csrf_token: Option<String>,
) -> Result<crate::order::state::SubmitOutcome, ServerFnError> {
    // MUST be the first statement, before anything reads the request.
    crate::server::origin::require_same_origin("place_order")?;

    let resp = match crate::server::proxy::forward_post_json_csrf(
        "/orders",
        &request,
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/orders",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            // Not an Err: the request may or may not have reached core-api, so
            // the ticket must be able to offer a same-key retry.
            return Ok(crate::order::state::SubmitOutcome::Unreachable);
        }
    };

    let status = resp.status().as_u16();
    // An unreadable body is not a failure by itself — `classify_place_response`
    // decides what an empty body means for each status (a 202 stays an
    // acceptance).
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(path = "/orders", status, "order submission proxied");
    Ok(crate::order::state::classify_place_response(
        status,
        &body,
        &request.client_order_id,
    ))
}

/// Whether `id` is shaped like a registry instrument id — ASCII
/// alphanumeric, `.`, or `-` only, containing at least one alphanumeric
/// character, and therefore never `""`, `"."`, `".."`, `"..."`, or similar.
///
/// **This is not URL-encoding, and encoding was deliberately rejected as the
/// defence here.** `urlencoding`/`percent-encoding`-style encoders leave
/// RFC 3986 "unreserved" characters — including `.` and `-` — unencoded by
/// design, so an id of `".."` survives percent-encoding as `".."` unchanged
/// and still collapses under URL dot-segment normalization if spliced into a
/// path. Rejecting the *shape* closes that; encoding it does not. Mirrors
/// `services/mcp-server/src/tools/action.rs::is_safe_path_segment`, which
/// guards the same class of hazard on `mcp-server`'s own close-position path
/// — not reused directly (`web-ui` does not depend on `mcp-server`), but
/// intentionally the same rule: charset-restricted, non-empty, and requiring
/// at least one alphanumeric character so no accepted value can be
/// interpreted as a `.`/`..` path segment. Real registry ids (`AAPL.US`,
/// `BTC-USD.X`) always contain one, so this is not a functional restriction.
///
/// Only called from `close_position`/`cancel_orders_for_instrument`'s
/// `#[server]` bodies, which compile solely under the `server` feature —
/// gated the same way as this module's other server-only pure helpers
/// (`safe_error_kind`, `bar_to_view`) so a client-only (`web` feature) build
/// does not warn on an unreachable private fn.
#[cfg(feature = "server")]
fn is_registry_shaped(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && id.chars().any(|c| c.is_ascii_alphanumeric())
}

/// `POST /positions/{instrument_id}/close` — places a real market order to
/// flatten the instrument's ledger position.
///
/// **`client_order_id` is required here, unlike on the wire**, because this app
/// must never let the server mint the key: without a caller-supplied key the
/// dedup cannot fire, and on a SHORT two closes each buy the full short and
/// leave the operator long by the same size (finding B4-C1; see
/// `core-api/src/submit/http.rs::CloseRequest`). The caller mints it once, at
/// arm time (`crate::trading::action::arm`), and reuses it on every retry.
///
/// Returns the same [`crate::order::state::SubmitOutcome`] as [`place_order`]:
/// the close route ends in core-api's shared `submit_order`, so it emits the
/// identical envelope (202 / 200-duplicate / 422 / 409 / 502). One classifier,
/// deliberately.
///
/// A 409 arrives as `SubmitOutcome::Refused { code }` and is the ordinary
/// "nothing closeable" answer — a flat ledger, or a long whose shares the
/// broker already holds against the first close. Not a failure to retry.
///
/// `csrf_token` shadows the module-level `csrf_token` server fn for this
/// function's body, so a bare `csrf_token()` self-fetch call here is a
/// compile error. That only blocks the *accidental* unqualified call — it
/// does not stop a determined caller from writing `crate::api::csrf_token()`
/// or `super::csrf_token()`, both of which still resolve. The guard is
/// against a slip, not a hard language-level block.
///
/// Never logs the token or any response body.
#[server]
pub async fn close_position(
    instrument_id: String,
    client_order_id: String,
    csrf_token: Option<String>,
) -> Result<crate::order::state::SubmitOutcome, ServerFnError> {
    // MUST be the first statement, before anything reads an argument.
    crate::server::origin::require_same_origin("close_position")?;

    let instrument_id = instrument_id.trim();
    if !is_registry_shaped(instrument_id) {
        // A malformed id is a caller bug (this app only ever hands the page a
        // registry-derived row), not a transient condition -- Err, not a
        // retryable Unreachable.
        return Err(ServerFnError::new("invalid instrument id"));
    }

    let path = format!("/positions/{instrument_id}/close");
    let body = serde_json::json!({ "client_order_id": client_order_id });

    let resp = match crate::server::proxy::forward_post_json_csrf(
        &path,
        &body,
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/positions/{}/close",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            // Not an Err: the close may or may not have reached core-api, so
            // the panel must be able to offer a same-key retry.
            return Ok(crate::order::state::SubmitOutcome::Unreachable);
        }
    };

    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(path = "/positions/{}/close", status, "close proxied");
    Ok(crate::order::state::classify_place_response(
        status,
        &body,
        &client_order_id,
    ))
}

/// `POST /positions/{instrument_id}/cancel-orders` — cancels that one
/// instrument's resting orders. Places nothing, so there is no idempotency key:
/// a repeated cancel of an already-cancelled order is harmless.
///
/// **A 200 is not uniformly a success** — core-api answers 200 even when
/// `failed > 0`. See `crate::trading::cancel`.
///
/// `csrf_token` shadows the module-level `csrf_token` server fn for this
/// function's body, so a bare `csrf_token()` self-fetch call here is a
/// compile error. That only blocks the *accidental* unqualified call — it
/// does not stop a determined caller from writing `crate::api::csrf_token()`
/// or `super::csrf_token()`, both of which still resolve. The guard is
/// against a slip, not a hard language-level block.
///
/// Never logs the token or any response body.
#[server]
pub async fn cancel_orders_for_instrument(
    instrument_id: String,
    csrf_token: Option<String>,
) -> Result<crate::trading::cancel::CancelOutcome, ServerFnError> {
    // MUST be the first statement, before anything reads an argument.
    crate::server::origin::require_same_origin("cancel_orders_for_instrument")?;

    let instrument_id = instrument_id.trim();
    if !is_registry_shaped(instrument_id) {
        // Same posture as close_position: a malformed id is a caller bug,
        // not a transient condition -- Err, not a retryable Unreachable.
        return Err(ServerFnError::new("invalid instrument id"));
    }

    let path = format!("/positions/{instrument_id}/cancel-orders");

    let resp = match crate::server::proxy::forward_post_json_csrf(
        &path,
        &serde_json::json!({}),
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/positions/{}/cancel-orders",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(crate::trading::cancel::CancelOutcome::Unreachable);
        }
    };

    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(
        path = "/positions/{}/cancel-orders",
        status,
        "cancel proxied"
    );
    Ok(crate::trading::cancel::classify_cancel_response(
        status, &body,
    ))
}

/// `POST /admin/panic` — the emergency sweep: for each instrument with a
/// position, cancel that instrument's resting orders then close it.
///
/// **A 500 here is not an opaque failure.** The endpoint answers 200 when
/// `errors` is empty and 500 when it is not, carrying the same full body
/// either way, so both are classified into `PanicOutcome::Swept` and the
/// screen reads `unprotected`/`errors` rather than the status. A 409 means a
/// sweep was already running and this request did nothing.
///
/// Same two-guard shape as [`place_order`]/[`close_position`]:
/// `require_same_origin` runs first, and `csrf_token` shadows the
/// module-level `csrf_token` server fn for this function's body, so a bare
/// `csrf_token()` self-fetch call here is a compile error. That only blocks
/// the *accidental* unqualified call — a determined caller could still write
/// `crate::api::csrf_token()`, which still resolves. The guard is against a
/// slip, not a hard language-level block.
///
/// Errors are classified, not propagated: a transport failure returns
/// `Ok(PanicOutcome::Unreachable)` rather than `Err`, because the sweep's
/// fate is genuinely unknown. An `Err` from this function means the *request
/// itself* was refused (the origin guard), which is not retryable.
///
/// Never logs the token or any response body — the panic screen's display
/// exception for core-api error strings (`crate::admin`'s module doc) does
/// not extend to logs, which are not admin-gated.
#[server]
pub async fn admin_panic(
    csrf_token: Option<String>,
) -> Result<crate::admin::panic::PanicOutcome, ServerFnError> {
    // MUST be the first statement.
    crate::server::origin::require_same_origin("admin_panic")?;

    let resp = match crate::server::proxy::forward_post_json_csrf(
        "/admin/panic",
        &serde_json::json!({}),
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/admin/panic",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(crate::admin::panic::PanicOutcome::Unreachable);
        }
    };

    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(path = "/admin/panic", status, "panic sweep proxied");
    Ok(crate::admin::panic::classify_panic_response(status, &body))
}

#[cfg(all(test, feature = "server"))]
mod bars_tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn bar_to_view_renders_ohlcv_as_decimal_strings() {
        let b = spec_engine::Bar {
            open: Decimal::new(100, 0),
            high: Decimal::new(1105, 1),
            low: Decimal::new(99, 0),
            close: Decimal::new(101, 0),
            volume: Decimal::new(5, 0),
            ts_ns: 7,
        };

        let v = bar_to_view(&b);

        assert_eq!(v.ts_ns, 7);
        assert_eq!(v.open, "100");
        assert_eq!(v.high, "110.5");
        assert_eq!(v.low, "99");
        assert_eq!(v.close, "101");
        assert_eq!(v.volume, "5");
    }
}

#[cfg(all(test, feature = "server"))]
mod is_registry_shaped_tests {
    use super::*;

    #[test]
    fn accepts_registry_shaped_ids() {
        assert!(is_registry_shaped("AAPL.US"));
        assert!(is_registry_shaped("BTC-USD.X"));
    }

    #[test]
    fn rejects_the_empty_and_dot_only_shapes_that_collapse_a_url_path() {
        // The exact hazard this function exists for: none of these contain an
        // alphanumeric character, so a percent-encoder would pass them through
        // unchanged (`.`/`-` are RFC 3986 "unreserved") and, spliced into
        // `/positions/{id}/close`, they would collapse under URL dot-segment
        // normalization -- ".." alone collapses `/positions/../close` to
        // `/close`.
        assert!(!is_registry_shaped(""));
        assert!(!is_registry_shaped("."));
        assert!(!is_registry_shaped(".."));
        assert!(!is_registry_shaped("..."));
        assert!(!is_registry_shaped("-"));
    }

    #[test]
    fn rejects_path_metacharacters() {
        assert!(!is_registry_shaped("../admin"));
        assert!(!is_registry_shaped("AAPL/US"));
        assert!(!is_registry_shaped("AAPL US"));
        assert!(!is_registry_shaped("AAPL?US"));
    }
}

#[cfg(test)]
mod place_order_tests {
    use super::*;

    #[test]
    fn a_present_csrf_token_is_forwarded_verbatim() {
        assert_eq!(csrf_header_value(Some("t0k3n")), "t0k3n");
    }

    #[test]
    fn an_absent_csrf_token_forwards_an_empty_header_and_never_blocks_the_request() {
        // Settled decision 5. With AUTH_ENABLED=false core-api never mounts
        // /auth/csrf (main.rs:197-200), so use_csrf_token() returns None
        // FOREVER -- and core-api enforces no CSRF check on POST /orders in
        // that mode either. Refusing to submit without a token would leave the
        // button permanently dead in every dev and CI deployment for a request
        // the server would have accepted. A deployment that DOES require a
        // token answers 403, which surfaces as SubmitOutcome::Forbidden.
        //
        // The return type is `&str`, not `Option<&str>`: there is no "do not
        // send" case to represent.
        assert_eq!(csrf_header_value(None), "");
    }

    /// Serializes the four `*_refuses_without_a_request_context` regression
    /// tests below against each other. Each one pins `CORE_API_URL` to a
    /// guaranteed-unroutable address for its duration (see
    /// [`UnroutableCoreApi`]); `std::env::set_var`/`remove_var` mutate
    /// process-wide state, and `cargo test` runs a crate's tests as parallel
    /// threads inside one process by default, so without this lock two of
    /// these tests could interleave their set/restore calls.
    ///
    /// All four pin the identical value, so an interleaving would not
    /// actually change what any one in-flight call observes -- but leaning on
    /// that would still leave the *restore* step (each puts back whatever was
    /// there before) racing another test's set. The lock removes both
    /// concerns rather than relying on same-value writes being harmless.
    /// Confirmed by grep that no other test in this workspace reads or writes
    /// `CORE_API_URL` (`server/proxy.rs::core_api_base` is its only
    /// reader), so this lock only ever contends with itself.
    static CORE_API_URL_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// RAII pin of `CORE_API_URL` to `http://127.0.0.1:1` — port 1 (TCPMUX)
    /// is a reserved system port below 1024; binding it requires root, so no
    /// unprivileged core-api process (exactly how this repo's local recipe
    /// runs) can ever be listening there. A connection attempt fails
    /// immediately (`ECONNREFUSED`) rather than risking a slow timeout or,
    /// worse, actually reaching something.
    ///
    /// Exists because each `*_refuses_without_a_request_context` test's
    /// entire purpose is to fire when `require_same_origin` regresses -- and
    /// when it does, the call falls through to `forward_post_json_csrf`,
    /// which reads `CORE_API_URL` (default `http://localhost:8080`, exactly
    /// where this repo's documented local core-api recipe listens). Without
    /// this pin, a regressed guard on a developer machine running that recipe
    /// would submit a REAL order -- or, for `close_position`, a REAL market
    /// close flattening a live paper position -- before the test's assertion
    /// ever ran. Holds the lock above for its whole lifetime and restores
    /// whatever value was present on drop (including on panic, since drop
    /// still runs during unwind).
    struct UnroutableCoreApi {
        _lock: std::sync::MutexGuard<'static, ()>,
        prior: Option<String>,
    }

    impl UnroutableCoreApi {
        fn pin() -> Self {
            let lock = CORE_API_URL_GUARD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prior = std::env::var("CORE_API_URL").ok();
            // SAFETY: serialized by `CORE_API_URL_GUARD` above, which is the
            // only writer of this key anywhere in the workspace (confirmed by
            // grep) -- no other thread can observe or race this mutation.
            unsafe { std::env::set_var("CORE_API_URL", "http://127.0.0.1:1") };
            Self { _lock: lock, prior }
        }
    }

    impl Drop for UnroutableCoreApi {
        fn drop(&mut self) {
            // SAFETY: still holding `_lock`; see `pin` above.
            unsafe {
                match &self.prior {
                    Some(v) => std::env::set_var("CORE_API_URL", v),
                    None => std::env::remove_var("CORE_API_URL"),
                }
            }
        }
    }

    #[tokio::test]
    async fn place_order_refuses_without_a_request_context() {
        // Regression pin for the single most security-critical line in this
        // module: `require_same_origin("place_order")?` runs before the
        // network call, ahead of `forward_post_json_csrf`. (This test can only
        // observe *that* ordering, not literal source-line position -- an
        // argument read inserted above the guard, that itself neither panics
        // nor returns early, would leave this test green too. It is a
        // regression pin for "the guard still runs first", not a proof that
        // no code precedes it.)
        //
        // This test runs with no `FullstackContext` at all (a plain
        // `#[tokio::test]`, not a live server) -- exactly the "no request
        // context" case `require_same_origin` documents. With the guard in
        // place and first, `FullstackContext::current()` is `None`, `check`
        // gets `(None, None, _)`, and the guard denies -> `Err`.
        //
        // DO NOT "fix" this test by making it assert `Ok`. If a future edit
        // moves the guard later in the function, or deletes it, this same
        // call falls through to `forward_post_json_csrf`, which fails to
        // reach any server and returns `Ok(SubmitOutcome::Unreachable)`
        // instead -- proving the guard is gone. An `Ok` here would mean the
        // origin check silently stopped running. `_pin` makes that fallthrough
        // safe to execute: see `UnroutableCoreApi`.
        let _pin = UnroutableCoreApi::pin();
        let request = crate::order::request::OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            order_class: String::new(),
            qty: Some("1".into()),
            notional: None,
            limit_price: None,
            stop_price: None,
            take_profit: None,
            stop_loss: None,
            time_in_force: "day".into(),
            client_order_id: "capy-test-origin-guard-regression".into(),
        };

        let result = place_order(request, None).await;

        assert!(
            result.is_err(),
            "place_order must refuse when there is no request context to \
             prove same-origin -- if this is Ok, require_same_origin is no \
             longer running ahead of the network call (or is missing)"
        );
    }

    #[tokio::test]
    async fn close_position_refuses_without_a_request_context() {
        // Regression pin, same shape as place_order's: require_same_origin
        // runs before the network call. With no FullstackContext the guard
        // denies and this is Err. If a future edit moves the guard behind a
        // non-early-returning read, or deletes it, the call falls through to
        // forward_post_json_csrf, reaches no server, and returns
        // Ok(SubmitOutcome::Unreachable) -- so an Ok here proves the guard no
        // longer runs first. DO NOT "fix" this test by asserting Ok.
        //
        // `_pin` makes that fallthrough safe: without it, a regressed guard
        // on a machine running core-api locally would submit a REAL market
        // close against a live paper position before this assertion runs.
        // See `UnroutableCoreApi`.
        let _pin = UnroutableCoreApi::pin();
        let r = close_position(
            "AAPL.US".into(),
            "capy-1f9a2c3d-4e5b-6a7b-8c9d-0e1f2a3b4c5d".into(),
            None,
        )
        .await;
        assert!(r.is_err(), "the origin guard must refuse without a context");
    }

    #[tokio::test]
    async fn cancel_orders_refuses_without_a_request_context() {
        // See close_position_refuses_without_a_request_context above for the
        // full rationale; `_pin` matters less here (a fallen-through cancel
        // is not a money-losing event the way a close is) but is applied for
        // the same reason and for symmetry.
        let _pin = UnroutableCoreApi::pin();
        let r = cancel_orders_for_instrument("AAPL.US".into(), None).await;
        assert!(r.is_err(), "the origin guard must refuse without a context");
    }

    #[tokio::test]
    async fn admin_panic_refuses_without_a_request_context() {
        // Same regression pin as place_order/close_position: require_same_origin
        // must be the first statement. If it is moved or deleted, this call falls
        // through to the proxy and returns Ok(Unreachable) instead -- so an Ok
        // here proves the guard is gone. DO NOT "fix" this by asserting Ok.
        //
        // `_pin` matters more here than anywhere else in this module: the
        // fallthrough for this endpoint closes every position on the account.
        let _pin = UnroutableCoreApi::pin();
        assert!(admin_panic(None).await.is_err());
    }
}
