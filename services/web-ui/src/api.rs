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

/// Why a login attempt did not succeed, to the extent core-api is willing to
/// say. See the mapping at the end of [`login`] for what is deliberately
/// *not* distinguished — a wrong password and a wrong TOTP code both land on
/// [`LoginOutcome::Invalid`] and must stay that way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LoginOutcome {
    Success,
    /// Bad credentials, a bad or missing TOTP code, or anything else core-api
    /// declines to itemize. Intentionally lossy.
    Invalid,
    /// 403: the password was correct but MFA enrollment was never completed.
    /// The bootstrap runbook's step 5 is the fix, and this is the only signal
    /// pointing there.
    MfaIncomplete,
    /// 429: core-api's login rate limiter is holding this caller off.
    RateLimited,
}

/// Proxy `POST /auth/login` to core-api. Never logs `username`/`password`/
/// `totp` — only the coarse [`LoginOutcome`] crosses back to the browser.
#[server]
pub async fn login(
    username: String,
    password: String,
    totp: Option<String>,
    remember: bool,
) -> Result<LoginOutcome, ServerFnError> {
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
        /// "Keep me signed in". core-api decides what it means
        /// (`remember_ttl_ns`), including nothing when the option is off.
        remember: bool,
    }

    let code = totp.as_deref().unwrap_or("");
    let body = LoginBody {
        username: &username,
        password: &password,
        code,
        remember,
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

    // W-BL2. This used to collapse every non-2xx into one "did not succeed",
    // justified as matching "core-api's own anti-enumeration posture".
    // core-api does not hold that posture: it deliberately answers 403
    // {"error":"mfa enrollment incomplete"} and 429 {"error":"rate limited"}
    // as distinct statuses, and the 403 is reachable only *after*
    // `password::verify` has already succeeded — so surfacing it leaks
    // nothing to anyone who is not already holding the password.
    //
    // SP5 made the collapse actively harmful rather than merely lossy: the
    // `/setup` wizard is gone, `docs/runbooks/operator-bootstrap.md` is now
    // the only enrollment path, and its step 5 tells the reader that a 403 is
    // the signal to go back and finish enrolling. This screen was destroying
    // exactly that signal.
    //
    // Everything else still collapses to `Invalid` — a wrong password and a
    // wrong TOTP code stay indistinguishable, which is the part of the
    // anti-enumeration argument that was always sound.
    Ok(match resp.status().as_u16() {
        s if (200..300).contains(&s) => LoginOutcome::Success,
        403 => LoginOutcome::MfaIncomplete,
        429 => LoginOutcome::RateLimited,
        _ => LoginOutcome::Invalid,
    })
}

/// First-run setup (replaces the curl runbook for a fresh deployment). Whether
/// core-api still has zero accounts, via its public `GET /auth/setup-status`.
#[server]
pub async fn setup_required() -> Result<bool, ServerFnError> {
    #[derive(serde::Deserialize)]
    struct Status {
        setup_required: bool,
    }
    let resp = crate::server::proxy::forward_get("/auth/setup-status")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/auth/setup-status",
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
    let status: Status = resp
        .json()
        .await
        .map_err(|_| ServerFnError::new("unexpected setup-status response"))?;
    Ok(status.setup_required)
}

/// How long core-api keeps a "Keep me signed in" session, in seconds, or
/// `None` when it has the option off. Public, like [`setup_required`]: the
/// sign-in form reads it to label the box with the real length, or leave the
/// box out.
#[server]
pub async fn remember_secs() -> Result<Option<i64>, ServerFnError> {
    #[derive(serde::Deserialize)]
    struct Options {
        remember_secs: Option<i64>,
    }
    let resp = crate::server::proxy::forward_get("/auth/login-options")
        .await
        .map_err(|e| {
            tracing::warn!(
                path = "/auth/login-options",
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
    let options: Options = resp
        .json()
        .await
        .map_err(|_| ServerFnError::new("unexpected login-options response"))?;
    Ok(options.remember_secs)
}

/// What `POST /auth/setup` did. `Created` carries what the operator needs to
/// enrol an authenticator: the otpauth URI rendered as a QR code (an SVG built
/// here, server-side, from core-api's own response -- never from browser
/// input) and the base32 secret for manual entry. Both are shown once.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SetupOutcome {
    Created {
        qr_svg: String,
        secret: String,
    },
    /// 409: an account already exists. The wizard sends the operator to sign in.
    AlreadySetUp,
    RateLimited,
    /// 400/422: core-api rejected the body (e.g. an empty field).
    Rejected,
}

/// Proxy `POST /auth/setup`. Same-origin checked like `login`: it is a public
/// route on core-api, so this page is the only gate in front of it. Never logs
/// the password or the returned secret.
#[server]
pub async fn setup_account(
    username: String,
    password: String,
) -> Result<SetupOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("setup_account")?;
    if username.trim().is_empty() || password.is_empty() {
        return Ok(SetupOutcome::Rejected);
    }
    #[derive(Serialize)]
    struct Body<'a> {
        username: &'a str,
        password: &'a str,
    }
    #[derive(serde::Deserialize)]
    struct Created {
        otpauth_url: String,
        secret_base32: String,
    }
    let resp = crate::server::proxy::forward_post_json(
        "/auth/setup",
        &Body {
            username: username.trim(),
            password: &password,
        },
    )
    .await
    .map_err(|e| {
        tracing::warn!(
            path = "/auth/setup",
            kind = safe_error_kind(&e),
            "core-api proxy request failed"
        );
        ServerFnError::new("could not reach core-api")
    })?;
    match resp.status().as_u16() {
        201 => {
            let created: Created = resp
                .json()
                .await
                .map_err(|_| ServerFnError::new("unexpected setup response"))?;
            let qr_svg = qr_svg(&created.otpauth_url)
                .map_err(|_| ServerFnError::new("could not render the QR code"))?;
            Ok(SetupOutcome::Created {
                qr_svg,
                secret: created.secret_base32,
            })
        }
        409 => Ok(SetupOutcome::AlreadySetUp),
        429 => Ok(SetupOutcome::RateLimited),
        400 | 422 => Ok(SetupOutcome::Rejected),
        other => Err(ServerFnError::new(format!("core-api returned {other}"))),
    }
}

/// The otpauth URI as an SVG QR code. Server-only; pure, so it is unit-tested.
#[cfg(feature = "server")]
pub(crate) fn qr_svg(otpauth_url: &str) -> Result<String, qrcode::types::QrError> {
    use qrcode::render::svg;
    let code = qrcode::QrCode::new(otpauth_url.as_bytes())?;
    Ok(code
        .render::<svg::Color>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .build())
}

/// What `POST /auth/mfa/confirm` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ConfirmOutcome {
    Confirmed,
    /// Wrong password or a wrong/expired code; core-api does not say which.
    Invalid,
    RateLimited,
}

/// Proxy `POST /auth/mfa/confirm`. Never logs the password or the code.
#[server]
pub async fn confirm_account(
    username: String,
    password: String,
    code: String,
) -> Result<ConfirmOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("confirm_account")?;
    #[derive(Serialize)]
    struct Body<'a> {
        username: &'a str,
        password: &'a str,
        code: &'a str,
    }
    let resp = crate::server::proxy::forward_post_json(
        "/auth/mfa/confirm",
        &Body {
            username: username.trim(),
            password: &password,
            code: code.trim(),
        },
    )
    .await
    .map_err(|e| {
        tracing::warn!(
            path = "/auth/mfa/confirm",
            kind = safe_error_kind(&e),
            "core-api proxy request failed"
        );
        ServerFnError::new("could not reach core-api")
    })?;
    Ok(match resp.status().as_u16() {
        s if (200..300).contains(&s) => ConfirmOutcome::Confirmed,
        429 => ConfirmOutcome::RateLimited,
        _ => ConfirmOutcome::Invalid,
    })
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
    /// True when core-api is skipping TOTP verification on login
    /// (`AUTH_DEV_BYPASS_MFA`). `#[serde(default)]` so a build talking to an
    /// older core-api reads it as "not bypassed" rather than failing to
    /// decode the whole payload.
    #[serde(default)]
    pub mfa_bypass: bool,
    /// Risk dependencies core-api failed to connect at boot (gap #47), as
    /// stable codes. `#[serde(default)]` for an older core-api, which reads
    /// as "nothing reported", not as a decode failure that would turn the
    /// whole strip into MODE UNKNOWN.
    #[serde(default)]
    pub risk_degraded: Vec<String>,
    /// The risk dependencies core-api built and probes. `None` from an older
    /// core-api: which were checked is unknown, so "nothing degraded" may
    /// not mean "answering".
    #[serde(default)]
    pub risk_checked: Option<Vec<String>>,
    /// Whether the reconcile loop runs (gap #45). `None` from an older
    /// core-api: unknown, never "off".
    #[serde(default)]
    pub reconcile_enabled: Option<bool>,
}

/// `GET /system/order-path` (gap #45). Kinds are strings so a newer
/// core-api's kind still decodes.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct OrderPathView {
    pub reconcile: ReconcileLiveness,
    pub broker_updates: BrokerUpdatesLiveness,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct ReconcileLiveness {
    pub enabled: bool,
    #[serde(default)]
    pub interval_secs: Option<i64>,
    #[serde(default)]
    pub last_pass_age_secs: Option<i64>,
    #[serde(default)]
    pub last_fetch_ok: Option<bool>,
    #[serde(default)]
    pub last_protect_failed: Option<u64>,
    #[serde(default)]
    pub last_uncovered_instruments: Option<u64>,
    /// The protection sweep could not read its candidates last pass.
    #[serde(default)]
    pub last_protect_read_failed: Option<bool>,
    /// Recovered updates that could not be produced last pass.
    #[serde(default)]
    pub last_produce_errors: Option<u64>,
    /// The stale-pending query failed last pass.
    #[serde(default)]
    pub last_pending_read_failed: Option<bool>,
    /// Pending rows whose resolution could not be written last pass.
    #[serde(default)]
    pub last_pending_write_errors: Option<u64>,
    pub kind: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct BrokerUpdatesLiveness {
    pub ack_grace_secs: i64,
    #[serde(default)]
    pub last_stream_event_age_secs: Option<i64>,
    #[serde(default)]
    pub last_reconcile_event_age_secs: Option<i64>,
    #[serde(default)]
    pub last_submitted_age_secs: Option<i64>,
    pub kind: String,
}

/// `GET /system/health` (gap #46): each service's own `/readyz`, fanned
/// out by core-api. Optional fields default so a newer core-api decodes.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct SystemHealthView {
    pub checked_at_ns: i64,
    pub probe_timeout_ms: u64,
    /// `ok` | `warn` | `bad` | `unconfigured`.
    pub overall: String,
    pub clock_summary: ClockSummaryView,
    pub services: Vec<ServiceHealthRow>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
pub struct ClockSummaryView {
    #[serde(default)]
    pub worst_state: Option<String>,
    #[serde(default)]
    pub max_abs_offset_ms: Option<i64>,
    #[serde(default)]
    pub threshold_ms: Option<i64>,
    #[serde(default)]
    pub any_skew_building: bool,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct ServiceHealthRow {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub reports_dependencies: bool,
    #[serde(default)]
    pub http_status: Option<u16>,
    #[serde(default)]
    pub reported_service: Option<String>,
    #[serde(default)]
    pub name_mismatch: bool,
    #[serde(default)]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub clock: Option<ProbedClockView>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct ProbedClockView {
    pub state: String,
    #[serde(default)]
    pub offset_ms: Option<i64>,
    #[serde(default)]
    pub checked_secs_ago: Option<u64>,
    #[serde(default)]
    pub threshold_ms: Option<i64>,
    #[serde(default)]
    pub skewed_streak: Option<u32>,
    #[serde(default)]
    pub skew_streak_required: Option<u32>,
}

/// Proxy `GET /system/health` (human sessions only at core-api).
#[server]
pub async fn system_health() -> Result<SystemHealthView, ServerFnError> {
    forward_get_json("/system/health", "/system/health", "system health", None).await
}

/// Proxy `GET /system/order-path`. An older core-api 404s: the error state,
/// never a clean bill of health.
#[server]
pub async fn order_path_status() -> Result<OrderPathView, ServerFnError> {
    forward_get_json(
        "/system/order-path",
        "/system/order-path",
        "order-path status",
        None,
    )
    .await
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
    forward_get_json("/leaderboard", "/leaderboard", "leaderboard", None).await
}

/// One row of a scanner board.
///
/// Mirrors `services/scanner/src/rank.rs::ScanRow`. core-api deliberately does
/// NOT redefine it — it passes the stored document through as a `RawValue` —
/// so this is the second and last copy of the shape, not the third.
///
/// Every money field is a decimal string and stays one: rendering is verbatim
/// and the filters compare `rust_decimal` (CLAUDE.md principle 4).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScanRow {
    pub symbol: String,
    pub last: String,
    pub prev_close: String,
    pub gap_pct: String,
    /// Today's official close: after-hours boards only.
    #[serde(default)]
    pub session_close: Option<String>,
    /// The move since today's close, in percent: after-hours boards only,
    /// where it is what the board ranks by (#227).
    #[serde(default)]
    pub chg_vs_close_pct: Option<String>,
    /// Volume traded in the board's window so far; `None` when the vendor has
    /// not published any — unknown, not zero. Named `premkt_vol` on boards
    /// published before #227, hence the alias.
    #[serde(default, alias = "premkt_vol")]
    pub window_vol: Option<u64>,
    #[serde(default)]
    pub vol_frac_prev_day: Option<String>,
    /// The symbol's 20-session average daily volume (#226), as published.
    #[serde(default)]
    pub adv20: Option<String>,
    /// Window volume ÷ ADV20 (#231). Not RVOL: a partial window against a
    /// whole average day.
    #[serde(default)]
    pub vol_x_adv20: Option<String>,
    #[serde(default)]
    pub spread_pct: Option<String>,
    /// Dollars traded in the window so far, estimated as window volume ×
    /// last price (the filter bar, 2026-12-07).
    #[serde(default)]
    pub dollar_vol: Option<String>,
    /// Market cap at the universe facts' close.
    #[serde(default)]
    pub market_cap_usd: Option<String>,
    /// `nano` / `micro` / `small` / `mid` / `large`.
    #[serde(default)]
    pub cap_tier: Option<String>,
    /// The sector its SIC code maps to.
    #[serde(default)]
    pub sector: Option<String>,
    /// A halt today or one still open (#233).
    #[serde(default)]
    pub halt: Option<ScanHalt>,
    /// Which bar the reference close came from (`prev_daily` or `daily`).
    #[serde(default)]
    pub reference: String,
    /// A split taking effect today, as `new:old` (`"1:60"`), when the
    /// scanner put `prev_close` on today's share basis for it (F-41).
    #[serde(default)]
    pub split: Option<String>,
}

/// A row's trading halt, from Nasdaq Trader's halts feed (#233).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScanHalt {
    /// `halted` or `resumed`.
    pub state: String,
    /// Nasdaq's reason code (`LUDP`, `M`, `T1`, `H11`, ...); empty when none.
    #[serde(default)]
    pub code: String,
    pub halted_at_ns: i64,
    #[serde(default)]
    pub resumes_at_ns: Option<i64>,
    #[serde(default)]
    pub halts_today: u32,
}

/// A spec board's own counts (#229).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScanSpecInfo {
    pub name: String,
    pub title: String,
    pub description: String,
    /// Rows that matched before the spec's limit.
    pub matched: usize,
    /// Rows a predicate could not judge because a value was unknown.
    pub unmeasured: usize,
    /// Symbols whose window volume the scanner read this pass.
    pub volume_read_for: usize,
}

/// A published board, with the provenance needed to judge it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScanDocument {
    /// `premarket`, `regular` or `afterhours`; absent on a board published
    /// before #227, which was always pre-market.
    #[serde(default)]
    pub window: String,
    pub generated_at_ns: i64,
    pub feed: String,
    /// False when the scan was built from IEX rather than the consolidated
    /// tape, which carries a small fraction of pre-market volume.
    pub full_tape: bool,
    pub scanned: usize,
    pub ranked: usize,
    pub unrankable: usize,
    /// Warrants, units and rights the scanner left out of its universe
    /// (#225). Absent from a board published before that change, hence the
    /// default.
    #[serde(default)]
    pub dropped_non_equity: usize,
    /// The session the rows' ADV20 was computed to, or `None` when no
    /// universe facts were read (#231).
    #[serde(default)]
    pub facts_as_of: Option<String>,
    /// When the scanner read the halts feed this pass; `None` when halts are
    /// off or the read failed, so a row without a halt was not checked.
    #[serde(default)]
    pub halts_read_at_ns: Option<i64>,
    /// Symbols the feed showed halted at that read.
    #[serde(default)]
    pub halted_now: Option<usize>,
    /// The spec that cut this board (#229); `None` on a window's default
    /// board.
    #[serde(default)]
    pub spec: Option<ScanSpecInfo>,
    pub rows: Vec<ScanRow>,
}

/// `scan: None` means there is genuinely no current board — the normal state
/// outside the window's hours. An unreachable cache is an `Err` instead,
/// because then it is unknown whether anything moved.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScanResponse {
    #[serde(default)]
    pub scan: Option<ScanDocument>,
}

/// Proxy `GET /scanner/{window}` to core-api using the forwarded session
/// cookie. `window` is `premarket`, `regular` or `afterhours`.
///
/// core-api answers `503` when it cannot read the board, which
/// `forward_get_json` turns into an `Err` — so "we could not look" arrives
/// here as a distinct outcome from `Ok(ScanResponse { scan: None })`, and the
/// screen renders them differently.
#[server]
pub async fn scan_board(window: String) -> Result<ScanResponse, ServerFnError> {
    // A fixed path per window: the argument comes from the browser, and must
    // never choose a core-api path itself.
    let path = match window.as_str() {
        "premarket" => "/scanner/premarket",
        "regular" => "/scanner/regular",
        "afterhours" => "/scanner/afterhours",
        _ => return Err(ServerFnError::new("unknown scanner window")),
    };
    forward_get_json(path, path, "scan", None).await
}

/// One spec's board (#229) for `window`. Both arguments come from the
/// browser, so the path is built only from a known window and a compiled-in
/// preset's own name.
#[server]
pub async fn scan_spec_board(window: String, spec: String) -> Result<ScanResponse, ServerFnError> {
    if !matches!(window.as_str(), "premarket" | "regular" | "afterhours") {
        return Err(ServerFnError::new("unknown scanner window"));
    }
    let Some(preset) = contracts::scan::preset(&spec).filter(|p| p.runs_in(&window)) else {
        return Err(ServerFnError::new("unknown scan"));
    };
    let path = format!("/scanner/{window}/{}", preset.name);
    forward_get_json(&path, "/scanner/{window}/{spec}", "scan", None).await
}

/// A historical 1m candle for the dashboard chart, read directly from
/// TimescaleDB via `marketdata-store` — the documented market-data
/// exception (the same direct-Timescale read `mcp-server`'s `get_bars` tool
/// uses); this keeps core-api lean and is unrelated to the order path
/// (CLAUDE.md principle #2 governs orders, not market-data reads). OHLCV
/// fields are decimal strings on the wire (money is never a float, CLAUDE.md
/// principle #4) — the chart parses them at its own rendering boundary
/// (Task 4), never here.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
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
///
/// # Access control (P-BL1)
///
/// This was the one `#[server]` function in this file with **no guard at
/// all** — every other one calls `require_same_origin` — while being the only
/// one that queries a database directly instead of proxying to core-api,
/// which is where auth is normally enforced. It was reachable by anything
/// that could reach the app.
///
/// Two guards now, and the asymmetry between them is deliberate:
///
/// - `require_same_origin` closes the cross-origin path, matching the other
///   twenty call sites.
/// - An explicit `Ok(None)` from `current_user` — core-api answered **401**,
///   meaning auth is enabled and this caller has no valid session — is
///   refused.
///
/// An `Err` from `current_user` is **not** refused, and that is a decision
/// rather than an oversight. `current_user` maps 401 to `Ok(None)` but every
/// other non-2xx to `Err`, and `/auth/me` is not mounted at all when
/// `AUTH_ENABLED=false` (`main.rs`'s `(false, _)` arm), so it 404s → `Err`.
/// Failing closed there would leave the dashboard permanently blank in every
/// auth-disabled deployment, including dev and CI — the same failure mode
/// `csrf::use_csrf_token`'s settled decision 5 exists to prevent. Bars are
/// market data, not account data, so "auth is not configured here" is allowed
/// while "auth is configured and you failed it" is not.
#[server]
pub async fn bars(
    instrument_id: String,
    span: String,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<BarView>, ServerFnError> {
    crate::server::origin::require_same_origin("bars")?;
    if matches!(current_user().await, Ok(None)) {
        tracing::warn!(path = "bars", "refused: no authenticated session");
        return Err(ServerFnError::new("could not load bars"));
    }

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

    let raw_bars = marketdata_store::fetch_bars(
        &pool,
        &instrument_id,
        &span,
        None,
        common::session::Session::Any,
        from_ns,
        to_ns,
    )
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

/// One VWAP reading for the index watch's price chart: the running
/// regular-session VWAP as of the bar starting at `ts_ns`.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct VwapPoint {
    pub ts_ns: i64,
    pub vwap: String,
}

/// One session's price chart for the index watch (operator 2026-12-01:
/// "a chart ... that shows the current pricing action/candlesticks and also
/// vwap information" for SOXX, the ICE Semiconductor Index's tracking fund,
/// and SOXL). **For the operator's eyes only**: nothing here reaches a
/// score, the sweep, the brief or a grade (DECISIONS 45: every input comes
/// from the constituents). Every price is a decimal string.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct WatchChartView {
    pub instrument_id: String,
    /// The latest session with bars, New York date `YYYY-MM-DD`; `None`
    /// when there are no bars at all.
    pub session: Option<String>,
    /// That session's 1m bars, pre-market and after-hours included.
    pub bars: Vec<BarView>,
    /// The regular session's running VWAP, from 09:30 ET.
    pub vwap: Vec<VwapPoint>,
    /// The previous session's last regular-hours close, when held.
    pub prev_close: Option<String>,
}

/// Days of 1m bars read to find the latest session and the one before it:
/// a long weekend plus a holiday still holds two sessions, and five
/// extended days stay under [`MAX_BARS`].
#[cfg(feature = "server")]
const WATCH_CHART_DAYS: i64 = 5;

/// The instruments the price panel may chart. The panel is a fixed pair;
/// anything else is refused rather than read.
pub const WATCH_CHART_INSTRUMENTS: [&str; 2] = ["SOXX.US", "SOXL.US"];

/// Builds the chart from `bars` (oldest first): the latest trading
/// session's bars (night-session bars from the evening before included),
/// its regular-hours running VWAP, and the previous session's last regular
/// close. Pure, so the session and VWAP rules are tested without a database.
#[cfg(feature = "server")]
pub fn build_watch_chart(instrument_id: &str, bars: &[spec_engine::Bar]) -> WatchChartView {
    // The trading date, so a night-session bar (21:00–04:00 ET, on the SIP
    // from 2026-12-06) joins the session it trades into, not the evening
    // it printed on.
    use common::session::{is_us_regular_hours, us_trade_date as us_session_date};
    let latest = bars.iter().filter_map(|b| us_session_date(b.ts_ns)).max();
    let Some(latest) = latest else {
        return WatchChartView {
            instrument_id: instrument_id.into(),
            session: None,
            bars: Vec::new(),
            vwap: Vec::new(),
            prev_close: None,
        };
    };
    let day: Vec<&spec_engine::Bar> = bars
        .iter()
        .filter(|b| us_session_date(b.ts_ns) == Some(latest))
        .collect();
    let regular: Vec<&spec_engine::Bar> = day
        .iter()
        .copied()
        .filter(|b| is_us_regular_hours(b.ts_ns))
        .collect();
    let ohlc: Vec<indicators::Ohlc> = regular
        .iter()
        .map(|b| indicators::Ohlc {
            high: b.high,
            low: b.low,
            close: b.close,
        })
        .collect();
    let volumes: Vec<rust_decimal::Decimal> = regular.iter().map(|b| b.volume).collect();
    let vwap = regular
        .iter()
        .zip(indicators::running_vwap(&ohlc, &volumes))
        .filter_map(|(b, v)| {
            v.map(|v| VwapPoint {
                ts_ns: b.ts_ns,
                vwap: v.round_dp(4).normalize().to_string(),
            })
        })
        .collect();
    let prev_close = bars
        .iter()
        .rfind(|b| {
            us_session_date(b.ts_ns).is_some_and(|d| d < latest) && is_us_regular_hours(b.ts_ns)
        })
        .map(|b| b.close.to_string());
    let session = chrono::NaiveDate::from_num_days_from_ce_opt(latest).map(|d| d.to_string());
    WatchChartView {
        instrument_id: instrument_id.into(),
        session,
        bars: day.into_iter().map(bar_to_view).collect(),
        vwap,
        prev_close,
    }
}

/// The index watch's price chart for one of [`WATCH_CHART_INSTRUMENTS`]:
/// the latest session's 1m bars and its VWAP, read from TimescaleDB like
/// [`bars`], under the same two guards.
#[server]
pub async fn watch_chart(instrument_id: String) -> Result<WatchChartView, ServerFnError> {
    crate::server::origin::require_same_origin("watch_chart")?;
    if matches!(current_user().await, Ok(None)) {
        tracing::warn!(path = "watch_chart", "refused: no authenticated session");
        return Err(ServerFnError::new("could not load the chart"));
    }
    if !WATCH_CHART_INSTRUMENTS.contains(&instrument_id.as_str()) {
        return Err(ServerFnError::new("not a watch chart instrument"));
    }
    let pool = marketdata_store::connect(&marketdata_store::PgConfig::from_env())
        .await
        .map_err(|_| {
            tracing::warn!(
                path = "watch_chart",
                kind = "connect",
                "marketdata-store connect failed"
            );
            ServerFnError::new("could not load the chart")
        })?;
    let now = common::time::now_unix_ns();
    let from = now - WATCH_CHART_DAYS * 24 * 3_600_000_000_000;
    let raw = marketdata_store::fetch_bars(
        &pool,
        &instrument_id,
        "1m",
        None,
        common::session::Session::Any,
        from,
        now,
    )
    .await
    .map_err(|e| {
        tracing::warn!(
            path = "watch_chart",
            kind = safe_store_error_kind(&e),
            "fetch_bars failed"
        );
        ServerFnError::new("could not load the chart")
    })?;
    Ok(build_watch_chart(&instrument_id, &raw))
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
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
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
    /// Attribution from the order's submission row (gap #13). Defaulted so an
    /// older core-api decodes as "not attributed", never as a failure.
    #[serde(default)]
    pub strategy_id: Option<String>,
    #[serde(default)]
    pub strategy_version: Option<i32>,
    #[serde(default)]
    pub idea_id: Option<String>,
}

/// One attempt to place an order from a trade idea, from
/// `GET /ideas/{id}/orders` (gap #13): listed whether or not the broker ever
/// saw it.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct IdeaOrderAttempt {
    pub client_order_id: String,
    /// `pending` | `submitted` | `rejected` | `failed`.
    pub submission_status: String,
    pub ts_submitted_ns: i64,
    pub side: String,
    pub instrument_id: String,
    #[serde(default)]
    pub order: Option<OrderView>,
    #[serde(default)]
    pub protective_legs: Vec<OrderView>,
}

/// Proxy `GET /ideas/{id}/orders`. The id is checked before it is spliced
/// into the path; the log path is the fixed route.
#[server]
pub async fn idea_orders(id: String) -> Result<Vec<IdeaOrderAttempt>, ServerFnError> {
    let id = id.trim();
    if !crate::ideas::is_idea_id(id) {
        return Err(ServerFnError::new("no such idea"));
    }
    forward_get_json(
        &format!("/ideas/{id}/orders"),
        "/ideas/{id}/orders",
        "idea orders",
        None,
    )
    .await
}

/// One recorded emergency sweep, from `GET /admin/actions` (gap #82).
/// `result` is verbatim; [`crate::admin::history::classify`] reads it.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct AdminActionView {
    pub id: i64,
    pub action: String,
    pub username: String,
    pub ts_ns: i64,
    #[serde(default)]
    pub result: serde_json::Value,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct AdminActionList {
    pub total: i64,
    pub actions: Vec<AdminActionView>,
}

/// Proxy `GET /admin/actions` (admin only at core-api).
#[server]
pub async fn admin_actions(limit: u32) -> Result<AdminActionList, ServerFnError> {
    forward_get_json(
        &format!("/admin/actions?limit={}", limit.clamp(1, 200)),
        "/admin/actions",
        "sweep history",
        None,
    )
    .await
}

/// `GET /positions/protection` (gap #1): broker-held stop coverage per
/// position, account-wide.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct PositionProtectionResponse {
    pub checked_at_ns: i64,
    /// core-api reused a pass that may predate this request (a mutation or
    /// fill since, inside its pass interval). Never shown as green.
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub tolerance_pct: String,
    #[serde(default)]
    pub unchecked: Vec<UncheckedView>,
    pub positions: Vec<PositionProtectionView>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct UncheckedView {
    pub broker_symbol: String,
    #[serde(default)]
    pub qty: Option<String>,
    pub reason: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct PositionProtectionView {
    pub instrument_id: String,
    pub qty: String,
    /// `protected` | `partial` | `unprotected` | `arming` | `pending` |
    /// `unknown`.
    pub status: String,
    #[serde(default)]
    pub covered_qty: Option<String>,
    #[serde(default)]
    pub uncovered_qty: Option<String>,
    #[serde(default)]
    pub stops: Vec<StopOrderView>,
    #[serde(default)]
    pub requested: Option<RequestedStopView>,
    #[serde(default)]
    pub alarm: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct StopOrderView {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub stop_price: Option<String>,
    pub qty: String,
    pub order_type: String,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct RequestedStopView {
    /// `bot` | `manual`.
    pub by: String,
    #[serde(default)]
    pub strategy_ids: Vec<String>,
    #[serde(default)]
    pub stop_px: Option<String>,
    pub requested_qty: String,
    #[serde(default)]
    pub pending: bool,
}

/// Proxy `GET /positions/protection`. `fresh`: the trading screen after an
/// order event, which skips core-api's TTL (not its pass interval).
#[server]
pub async fn position_protection(fresh: bool) -> Result<PositionProtectionResponse, ServerFnError> {
    forward_get_json(
        if fresh {
            "/positions/protection?fresh=1"
        } else {
            "/positions/protection"
        },
        "/positions/protection",
        "position protection",
        None,
    )
    .await
}

/// Gap #59: what each market-data feed stored recently, per (stream,
/// source, instrument). Timestamps are i64 ns; never through f64.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct FeedRowView {
    /// `trades` | `quotes` | `crypto_mid`.
    pub stream: String,
    #[serde(default)]
    pub source: Option<String>,
    pub instrument_id: String,
    pub count_in_window: i64,
    #[serde(default)]
    pub last_event_ns: Option<i64>,
    #[serde(default)]
    pub last_recv_ns: Option<i64>,
    #[serde(default)]
    pub last_bar_open_ns: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct FeedStatusView {
    pub as_of_ns: i64,
    pub window_secs: u64,
    pub bar_lookback_secs: u64,
    #[serde(default)]
    pub rows: Vec<FeedRowView>,
}

#[server]
pub async fn feed_status() -> Result<FeedStatusView, ServerFnError> {
    forward_get_json(
        "/marketdata/feeds",
        "/marketdata/feeds",
        "market-data feed status",
        None,
    )
    .await
}

/// Gap #56: feed-handlers' own arming report, passed through core-api.
pub type FeedsView = contracts::feeds::FeedsReport;

#[server]
pub async fn feeds() -> Result<FeedsView, ServerFnError> {
    forward_get_json("/feeds", "/feeds", "feed status", None).await
}

/// Gap #20 part 1: one instrument's overnight-gap statistic, by the order
/// gate's own rules. Unknown is never a 0% gap.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct GapStatView {
    /// `known` | `unknown` | `not_applicable`.
    pub status: String,
    #[serde(default)]
    pub unknown_reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct GapRowView {
    pub p1_pct: String,
    pub p5_pct: String,
    pub p50_pct: String,
    #[serde(default)]
    pub p99_pct: Option<String>,
    pub sample_count: i32,
    pub age_secs: i64,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct GapVerdictView {
    /// `within_budget` | `breach` | `unknown` | `not_applicable`.
    pub verdict: String,
    #[serde(default)]
    pub worst_case: Option<String>,
    #[serde(default)]
    pub budget: Option<String>,
    /// `downside` | `upside` | `downside_stand_in_for_short`.
    #[serde(default)]
    pub tail: Option<String>,
    #[serde(default)]
    pub unknown_reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct GapPositionRow {
    pub instrument_id: String,
    pub net_qty: String,
    #[serde(default)]
    pub price: Option<String>,
    /// `quote` or `last_1m_bar`.
    #[serde(default)]
    pub price_source: Option<String>,
    #[serde(default)]
    pub price_age_secs: Option<i64>,
    pub stat: GapStatView,
    #[serde(default)]
    pub row: Option<GapRowView>,
    pub verdict: GapVerdictView,
}

/// `GET /risk/overnight-gap/positions`: account-wide.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct GapPositionsView {
    pub kill_pct: String,
    #[serde(default)]
    pub equity: Option<String>,
    pub positions: Vec<GapPositionRow>,
    #[serde(default)]
    pub total_worst_case: Option<String>,
    #[serde(default)]
    pub rows_excluded_from_total: u32,
    /// When core-api answered (its clock): every age in the answer is as of
    /// then.
    #[serde(default)]
    pub as_of_ns: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
pub struct GapStatsSummary {
    pub known: u32,
    pub no_row: u32,
    pub too_few_samples: u32,
    pub stale: u32,
    #[serde(default)]
    pub oldest_age_secs: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct GapStatsInstrument {
    pub instrument_id: String,
    pub stat: GapStatView,
    #[serde(default)]
    pub row: Option<GapRowView>,
}

/// `GET /risk/overnight-gap/stats`: every registry US equity.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct GapStatsView {
    /// `connected` | `unavailable`.
    pub marketdata: String,
    pub min_samples: i32,
    pub max_age_secs: u64,
    pub instruments: Vec<GapStatsInstrument>,
    pub summary: GapStatsSummary,
}

#[server]
pub async fn overnight_gap_stats() -> Result<GapStatsView, ServerFnError> {
    forward_get_json(
        "/risk/overnight-gap/stats",
        "/risk/overnight-gap/stats",
        "overnight gap stats",
        None,
    )
    .await
}

#[server]
pub async fn overnight_gap_positions() -> Result<GapPositionsView, ServerFnError> {
    forward_get_json(
        "/risk/overnight-gap/positions",
        "/risk/overnight-gap/positions",
        "overnight gap positions",
        None,
    )
    .await
}

/// One `order_submissions` row from `GET /orders/submissions` (gap #11).
/// Money is the request's own decimal strings, verbatim.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct SubmissionView {
    pub client_order_id: String,
    pub instrument_id: String,
    pub side: String,
    /// `pending` | `failed` (or any status, from an `?ids=` read).
    pub status: String,
    #[serde(default)]
    pub http_status: Option<i64>,
    #[serde(default)]
    pub broker_order_id: Option<String>,
    #[serde(default)]
    pub order_type: Option<String>,
    #[serde(default)]
    pub qty: Option<String>,
    #[serde(default)]
    pub notional: Option<String>,
    #[serde(default)]
    pub limit_price: Option<String>,
    #[serde(default)]
    pub stop_price: Option<String>,
    /// `BOT` | `MANUAL`.
    pub origin: String,
    #[serde(default)]
    pub strategy_id: Option<String>,
    #[serde(default)]
    pub strategy_version: Option<i32>,
    #[serde(default)]
    pub idea_id: Option<String>,
    pub age_ms: i64,
    /// When the row last changed, unix ns: a lookup answer belongs to one
    /// version of the row (a same-key retry re-sends it).
    #[serde(default)]
    pub updated_ns: i64,
    /// Old enough that it is no longer plausibly still being sent.
    pub settled: bool,
    /// The OMS ledger recorded this id from the broker feed: it was placed.
    #[serde(default)]
    pub oms_status: Option<String>,
    #[serde(default)]
    pub oms_filled_qty: Option<String>,
    /// `broker_absent` | `reconcile_absent` on a failed row.
    #[serde(default)]
    pub evidence: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
pub struct SubmissionList {
    pub total: i64,
    pub settle_ms: i64,
    pub submissions: Vec<SubmissionView>,
    /// `?ids=` reads only: the ids core-api has no row for.
    #[serde(default)]
    pub missing_ids: Option<Vec<String>>,
}

/// `GET /orders/submissions/{id}/broker`: one broker read, never a write.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct BrokerLookupView {
    pub client_order_id: String,
    pub submission_status: String,
    pub at_broker: bool,
    #[serde(default)]
    pub broker_order_id: Option<String>,
    #[serde(default)]
    pub broker_status: Option<String>,
    /// Held at the broker, or old enough that "no order" is an answer.
    pub conclusive: bool,
}

/// The `?ids=` path for these keys: well-formed ids only, at most 20 (the
/// server's cap), `None` when none is left. Ids are `capy-` plus a
/// lowercase UUID, so they need no escaping.
pub fn submissions_ids_path(ids: &[String]) -> Option<String> {
    let valid: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| crate::order::id::is_valid_client_order_id(id))
        .take(20)
        .collect();
    if valid.is_empty() {
        None
    } else {
        Some(format!("/orders/submissions?ids={}", valid.join(",")))
    }
}

/// Proxy the account-wide list of pending and recently failed submissions.
#[server]
pub async fn unconfirmed_submissions() -> Result<SubmissionList, ServerFnError> {
    forward_get_json(
        "/orders/submissions?status=pending,failed&limit=50",
        "/orders/submissions",
        "unconfirmed submissions",
        None,
    )
    .await
}

/// What core-api recorded for this browser's outstanding keys.
#[server]
pub async fn submissions_for_keys(ids: Vec<String>) -> Result<SubmissionList, ServerFnError> {
    let Some(path) = submissions_ids_path(&ids) else {
        return Ok(SubmissionList::default());
    };
    forward_get_json(
        &path,
        "/orders/submissions?ids",
        "submissions for keys",
        None,
    )
    .await
}

/// Ask the broker, once, whether it holds an order under this id.
#[server]
pub async fn submission_at_broker(
    client_order_id: String,
) -> Result<BrokerLookupView, ServerFnError> {
    if !crate::order::id::is_valid_client_order_id(&client_order_id) {
        return Err(ServerFnError::new("invalid client_order_id"));
    }
    forward_get_json(
        &format!("/orders/submissions/{client_order_id}/broker"),
        "/orders/submissions/{id}/broker",
        "submission broker lookup",
        Some("no such submission"),
    )
    .await
}

/// One row of core-api's `GET /positions` — **broker truth**, a live Alpaca
/// read mapped through the instrument registry
/// (`core-api/src/submit/http.rs::PositionView`). `qty` is negative for a
/// short. This is not the number a Close acts on; see [`LedgerPositionView`].
///
/// The valuation fields (gap #25) are the broker's own figures at its own
/// last price, as decimal strings; `None` when the broker omitted one, or
/// from a core-api that predates them. Never recomputed here.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PositionView {
    pub instrument_id: String,
    pub qty: String,
    pub avg_price: String,
    /// `long`, `short`, or the broker's newer token.
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub market_value: Option<String>,
    #[serde(default)]
    pub cost_basis: Option<String>,
    #[serde(default)]
    pub unrealized_pl: Option<String>,
    /// A fraction of cost basis (`0.0005` is 0.05%).
    #[serde(default)]
    pub unrealized_plpc: Option<String>,
    #[serde(default)]
    pub current_price: Option<String>,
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

/// **The one forward/log/status/decode block behind every plain GET proxy**
/// (P-BL2), and the single place the error-hygiene convention is decided
/// (F-BL6).
///
/// Six `#[server]` GET proxies had independently written copies of the same
/// four steps, which is how they came to disagree: `strategies` and `strategy`
/// interpolated core-api's status code into a browser-visible message while
/// `strategy_promotions` returned an opaque string, all three added in one
/// commit.
///
/// **The opaque form won.** A status code is only useful to a reader who can
/// act on it, and none of these consumers can — the screens turn any `Err`
/// into the same "could not load" copy either way. Leaking it just puts
/// core-api's internals in front of an operator who has no use for them.
///
/// Three distinct messages, because callers' guard tests assert on message
/// text and must be able to tell the cases apart: `ServerFnError::new` always
/// builds `ServerError { code: 500 }`, so `.is_err()` cannot discriminate and
/// these strings are load-bearing.
///
/// `log_path` is separate from `path` on purpose: a path carrying a strategy
/// id must be logged as a fixed literal, never interpolated. `not_found` is
/// `Some` only where a 404 is a distinct, meaningful state rather than just
/// another failure — today that is `strategy` alone, where "no such strategy"
/// must stay tellable apart from "exists, but we could not read it".
#[cfg(feature = "server")]
async fn forward_get_json<T: serde::de::DeserializeOwned>(
    path: &str,
    log_path: &'static str,
    what: &str,
    not_found: Option<&str>,
) -> Result<T, ServerFnError> {
    let resp = crate::server::proxy::forward_get(path).await.map_err(|e| {
        tracing::warn!(
            path = log_path,
            kind = safe_error_kind(&e),
            "core-api proxy request failed"
        );
        ServerFnError::new("could not reach core-api")
    })?;

    if let Some(message) = not_found {
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(ServerFnError::new(message.to_string()));
        }
    }
    if !resp.status().is_success() {
        return Err(ServerFnError::new(format!("{what} unavailable")));
    }

    resp.json::<T>().await.map_err(|e| {
        // Logged because a decode failure means core-api and this build
        // disagree about a payload shape, which is a deploy-skew bug someone
        // has to see. `safe_error_kind` keeps the body out of the log.
        tracing::warn!(
            path = log_path,
            kind = safe_error_kind(&e),
            "failed to parse core-api response"
        );
        ServerFnError::new(format!("{what} response was not understood"))
    })
}

/// The row caps the blotter offers. core-api hard-caps `limit` at 500
/// (`submit/orders.rs::list_orders`); anything else is clamped into range.
pub const ORDER_LIMITS: [u32; 3] = [100, 250, 500];

/// Clamp a requested blotter row cap to what core-api will honour.
pub fn clamp_order_limit(limit: u32) -> u32 {
    limit.clamp(1, 500)
}

/// Proxy `GET /orders?limit=` to core-api using the forwarded session cookie.
///
/// core-api returns the `limit` most-recently-updated rows (default 100, hard
/// cap 500). Deliberately seeded from HTTP rather than from the WS snapshot —
/// the snapshot rebuilds an unbounded Redis set with N sequential GETs on
/// every subscribe, and the client re-subscribes on every reconnect.
#[server]
pub async fn orders(limit: u32) -> Result<Vec<OrderView>, ServerFnError> {
    let path = format!("/orders?limit={}", clamp_order_limit(limit));
    forward_get_json(&path, "/orders", "orders", None).await
}

/// One order the risk engine refused, from `GET /orders/rejections` (gap
/// #10). Money fields are the request's own decimal strings, verbatim.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct RiskRejectionView {
    pub id: i64,
    pub client_order_id: String,
    pub instrument_id: String,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub order_type: Option<String>,
    #[serde(default)]
    pub qty: Option<String>,
    #[serde(default)]
    pub notional: Option<String>,
    #[serde(default)]
    pub limit_price: Option<String>,
    #[serde(default)]
    pub stop_price: Option<String>,
    /// `None` is a manual order (ticket, MCP, close, flatten).
    #[serde(default)]
    pub strategy_id: Option<String>,
    #[serde(default)]
    pub strategy_version: Option<i32>,
    pub violations: Vec<crate::order::state::Violation>,
    pub ts_ns: i64,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct RiskRejectionList {
    /// Every rejection matching the filter, not only this page.
    pub total: i64,
    pub rejections: Vec<RiskRejectionView>,
}

/// Proxy `GET /orders/rejections`: what the risk engine refused, newest
/// first, account-wide or for one strategy. The log path is the fixed
/// route, never the interpolated id.
#[server]
pub async fn order_rejections(
    strategy_id: Option<String>,
    limit: u32,
) -> Result<RiskRejectionList, ServerFnError> {
    let limit = clamp_order_limit(limit);
    let path = match strategy_id.as_deref().map(str::trim) {
        None => format!("/orders/rejections?limit={limit}"),
        Some(id) if is_registry_shaped(id) => {
            format!("/orders/rejections?strategy_id={id}&limit={limit}")
        }
        Some(_) => return Err(ServerFnError::new("invalid strategy id")),
    };
    forward_get_json(&path, "/orders/rejections", "risk rejections", None).await
}

/// One read of `GET /positions`: the rows, and the broker symbols core-api
/// left out of them (gap #25).
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PositionsRead {
    pub rows: Vec<PositionView>,
    /// From core-api's `x-positions-unmapped` header: positions the broker
    /// holds that could not be listed (unmapped, or unreadable). `None` when
    /// core-api did not say, which is unknown, not "none".
    pub unmapped: Option<Vec<String>>,
}

/// Split the header value: empty means none was left out.
pub fn parse_unmapped_header(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Proxy `GET /positions` (broker truth) to core-api, with the header naming
/// any broker position it could not list.
#[server]
pub async fn positions() -> Result<PositionsRead, ServerFnError> {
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
    let unmapped = resp
        .headers()
        .get("x-positions-unmapped")
        .and_then(|v| v.to_str().ok())
        .map(parse_unmapped_header);
    let rows = resp.json::<Vec<PositionView>>().await.map_err(|e| {
        tracing::warn!(
            path = "/positions",
            kind = safe_error_kind(&e),
            "failed to parse core-api response"
        );
        ServerFnError::new("positions response was not understood")
    })?;
    Ok(PositionsRead { rows, unmapped })
}

/// core-api's `GET /market/quote/{instrument_id}`: the touch the risk check
/// prices an order against, cached a few seconds server-side and shared, plus
/// the newest stored 1m close. Every field is `None` when unknown, never zero.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MarketQuoteView {
    pub instrument_id: String,
    #[serde(default)]
    pub checked_at_ns: i64,
    #[serde(default)]
    pub bid: Option<String>,
    #[serde(default)]
    pub ask: Option<String>,
    #[serde(default)]
    pub quote_ts_ns: Option<i64>,
    /// `broker` or `stream`.
    #[serde(default)]
    pub quote_source: Option<String>,
    /// `broker_error`, `no_quote` or `no_venue`.
    #[serde(default)]
    pub quote_unavailable: Option<String>,
    /// The feed a `broker` quote was asked from: `sip`, `iex` or `crypto`.
    /// `None` for a `stream` quote, for an equity on the account's default
    /// tape, and from a core-api that predates the field.
    #[serde(default)]
    pub quote_feed: Option<String>,
    /// The pinned feed Alpaca refused (`sip`); the quote then came from the
    /// account's default feed.
    #[serde(default)]
    pub quote_feed_refused: Option<String>,
    /// A `broker` quote's exchange codes, as Alpaca sent them (`V` is IEX).
    #[serde(default)]
    pub bid_exchange: Option<String>,
    #[serde(default)]
    pub ask_exchange: Option<String>,
    #[serde(default)]
    pub last_close: Option<String>,
    #[serde(default)]
    pub last_bar_open_ns: Option<i64>,
    /// `no_marketdata`, `none_recent` or `read_failed`.
    #[serde(default)]
    pub last_unavailable: Option<String>,
    /// Which source wrote the last close: `sip`, `iex`, `alpaca_crypto`, …
    #[serde(default)]
    pub last_source: Option<String>,
}

/// Proxy `GET /market/quote/{instrument_id}` for the order ticket. A read:
/// it places and changes nothing.
#[server]
pub async fn market_quote(instrument_id: String) -> Result<MarketQuoteView, ServerFnError> {
    let instrument_id = instrument_id.trim();
    if !is_registry_shaped(instrument_id) {
        return Err(ServerFnError::new("invalid instrument id"));
    }
    forward_get_json(
        &format!("/market/quote/{instrument_id}"),
        "/market/quote/{instrument_id}",
        "market quote",
        None,
    )
    .await
}

/// core-api's `GET /market/levels/{instrument_id}`: suggested bracket levels
/// from volatility (`submit::levels`). Every price is a decimal string and
/// `None` when unknown, never zero; `available: false` comes with a reason.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LevelsView {
    pub instrument_id: String,
    pub side: String,
    pub entry: String,
    #[serde(default)]
    pub checked_at_ns: i64,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub unavailable_reason: Option<String>,
    #[serde(default)]
    pub atr14: Option<String>,
    #[serde(default)]
    pub bars_used: u32,
    #[serde(default)]
    pub bars_through: Option<String>,
    #[serde(default)]
    pub bars_feed: Option<String>,
    #[serde(default)]
    pub bars_feed_refused: Option<String>,
    #[serde(default)]
    pub atr_mult: String,
    #[serde(default)]
    pub reward_mult: String,
    #[serde(default)]
    pub stop: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub risk_per_unit: Option<String>,
    #[serde(default)]
    pub reward_per_unit: Option<String>,
    #[serde(default)]
    pub risk_reward: Option<String>,
    #[serde(default)]
    pub stop_distance_pct: Option<String>,
    #[serde(default)]
    pub gap: Option<LevelsGap>,
    #[serde(default)]
    pub gap_unknown_reason: Option<String>,
    #[serde(default)]
    pub gap_wider_than_stop: bool,
}

/// The instrument's overnight-gap tails, signed percentages, present only
/// when the gate's own rules trust them.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LevelsGap {
    pub p1_pct: String,
    #[serde(default)]
    pub p99_pct: Option<String>,
    pub sample_count: i32,
}

/// Proxy `GET /market/levels/{instrument_id}` for the ticket's "Suggest
/// levels". A read: it places and changes nothing. The side and the entry are
/// checked and the entry re-written from its parsed value, so nothing typed
/// reaches the query string as typed.
#[server]
pub async fn market_levels(
    instrument_id: String,
    side: String,
    entry: String,
) -> Result<LevelsView, ServerFnError> {
    let instrument_id = instrument_id.trim();
    if !is_registry_shaped(instrument_id) {
        return Err(ServerFnError::new("invalid instrument id"));
    }
    let side = match side.as_str() {
        "buy" | "sell" => side.as_str(),
        _ => return Err(ServerFnError::new("invalid side")),
    };
    let entry = match rust_decimal::Decimal::from_str_exact(entry.trim()) {
        Ok(e) if e > rust_decimal::Decimal::ZERO => e.normalize(),
        _ => return Err(ServerFnError::new("invalid entry price")),
    };
    forward_get_json(
        &format!("/market/levels/{instrument_id}?side={side}&entry={entry}"),
        "/market/levels/{instrument_id}",
        "suggested levels",
        None,
    )
    .await
}

/// What asking the analyst came to (DECISIONS 24).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AnalystAskOutcome {
    /// Queued: read it again with [`analyst_ask`] until it is final.
    Queued(Box<contracts::levels_ask::AnalystAskView>),
    /// core-api said no (`analyst_off`, `too_many_open`, `daily_max`,
    /// `no_levels`, ...). `message` is its own words, shown as text.
    Refused {
        status: u16,
        code: String,
        message: String,
    },
    /// The request may or may not have arrived.
    Unreachable,
}

/// Whether `id` is shaped like an ask's id (`la_` and 32 lowercase hex).
pub fn is_analyst_ask_id(id: &str) -> bool {
    id.len() == 35
        && id.starts_with("la_")
        && id[3..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// "Ask the analyst" for a bracket's levels (DECISIONS 24): queue an ask for
/// the ticket's instrument, side and entry. It places and changes no order;
/// the operator's own click uses an answer, and their own submit sends it.
#[server]
pub async fn ask_analyst(
    instrument_id: String,
    side: String,
    entry: String,
    from_quote: bool,
    csrf_token: Option<String>,
) -> Result<AnalystAskOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("ask_analyst")?;
    let instrument_id = instrument_id.trim();
    if !is_registry_shaped(instrument_id) {
        return Err(ServerFnError::new("invalid instrument id"));
    }
    let side = match side.as_str() {
        "buy" | "sell" => side,
        _ => return Err(ServerFnError::new("invalid side")),
    };
    let entry = match rust_decimal::Decimal::from_str_exact(entry.trim()) {
        Ok(e) if e > rust_decimal::Decimal::ZERO => e.normalize(),
        _ => return Err(ServerFnError::new("invalid entry price")),
    };
    let body = serde_json::to_value(contracts::levels_ask::NewAnalystAsk {
        side,
        entry,
        from_quote,
    })
    .map_err(|_| ServerFnError::new("bad ask"))?;
    let resp = match crate::server::proxy::forward_post_json_csrf(
        &format!("/market/levels/{instrument_id}/analyst"),
        &body,
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/market/levels/{instrument_id}/analyst",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(AnalystAskOutcome::Unreachable);
        }
    };
    let status = resp.status().as_u16();
    let ok = resp.status().is_success();
    let v: serde_json::Value = resp
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    if ok {
        return match v
            .get("ask")
            .cloned()
            .and_then(|a| serde_json::from_value(a).ok())
        {
            Some(view) => Ok(AnalystAskOutcome::Queued(Box::new(view))),
            None => Ok(AnalystAskOutcome::Unreachable),
        };
    }
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    Ok(AnalystAskOutcome::Refused {
        status,
        code: text("error").unwrap_or_default(),
        message: text("message")
            .or_else(|| text("error"))
            .unwrap_or_else(|| "core-api refused the request".to_string()),
    })
}

/// One ask, as core-api has it now: queued, being answered, or answered
/// with core-api's check of the proposal.
#[server]
pub async fn analyst_ask(
    id: String,
) -> Result<contracts::levels_ask::AnalystAskView, ServerFnError> {
    let id = id.trim().to_string();
    if !is_analyst_ask_id(&id) {
        return Err(ServerFnError::new("no such ask"));
    }
    forward_get_json(
        &format!("/levels-asks/{id}"),
        "/levels-asks/{id}",
        "analyst ask",
        Some("no such ask"),
    )
    .await
}

/// Proxy `GET /positions/ledger` to core-api. This is the number a Close
/// would act on, so it must never be silently defaulted on error — an empty
/// list and "we could not ask" are different facts and the caller has to be
/// able to tell them apart.
#[server]
pub async fn ledger_positions() -> Result<Vec<LedgerPositionView>, ServerFnError> {
    forward_get_json(
        "/positions/ledger",
        "/positions/ledger",
        "ledger positions",
        None,
    )
    .await
}

/// core-api's `GET /account/equity` — **broker truth, account-wide.** Both
/// fields are exact decimal strings straight from Alpaca
/// (`core-api/src/submit/http.rs::EquityView`), never floats.
///
/// `last_equity` is the previous trading day's closing equity, so
/// `equity - last_equity` is the session's change. Per CLAUDE.md principle #9
/// these are account-level broker facts, not one operator's slice of anything:
/// any UI showing them must label them account-wide.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct EquityView {
    pub equity: String,
    pub last_equity: String,
}

/// core-api's `GET /account/summary` (gap #24): whether the broker will let
/// this account trade, and what it can spend. Account-level broker facts
/// (principle 9). Money stays a decimal string; optional fields are `None`
/// when the broker omits them — `pattern_day_trader` has been omitted since
/// the 2026 PDT-rule sunset, so `None` never means "not flagged".
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct AccountSummaryView {
    pub status: String,
    #[serde(default)]
    pub crypto_status: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
    pub equity: String,
    pub last_equity: String,
    pub cash: String,
    pub buying_power: String,
    #[serde(default)]
    pub regt_buying_power: Option<String>,
    #[serde(default)]
    pub daytrading_buying_power: Option<String>,
    #[serde(default)]
    pub non_marginable_buying_power: Option<String>,
    pub multiplier: String,
    pub shorting_enabled: bool,
    #[serde(default)]
    pub pattern_day_trader: Option<bool>,
    #[serde(default)]
    pub daytrade_count: Option<i64>,
    pub trading_blocked: bool,
    pub account_blocked: bool,
    pub transfers_blocked: bool,
    pub trade_suspended_by_user: bool,
}

/// core-api's `GET /account/portfolio-history`, narrowed to what the account
/// panel draws.
///
/// **Why `base_value` is a `String` and `equity` is not.** `base_value` is the
/// equity the requested period started at; the panel subtracts it from live
/// equity to show P&L, so it is money and must not pass through an f64 — it is
/// carried here as the vendor's raw JSON token and parsed to `Decimal` at the
/// point of use. The `equity` series is chart geometry (it becomes an SVG path
/// a few hundred pixels wide), where f64 is not merely acceptable but the
/// correct type. That distinction is the whole reason core-api hands this body
/// back as `RawValue` rather than `serde_json::Value`.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
pub struct PortfolioHistoryView {
    /// The period's opening equity as an undecoded decimal string, or `None`
    /// when the vendor omitted it. Never parsed to f64 on the way here.
    pub base_value: Option<String>,
    /// Equity samples, oldest first. `None` entries are gaps the vendor sent as
    /// JSON `null` (pre-funding days, holidays); the caller drops them rather
    /// than drawing them as zero.
    pub equity: Vec<Option<f64>>,
}

/// The wire shape of Alpaca's portfolio-history body as relayed verbatim by
/// core-api. Private, and server-only: `base_value` is a `RawValue` purely so
/// the decimal survives the decode, and that type must not escape into a
/// `#[server]` return signature.
#[cfg(feature = "server")]
#[derive(Deserialize)]
struct RawPortfolioHistory {
    #[serde(default)]
    base_value: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    equity: Vec<Option<f64>>,
}

/// Proxy `GET /account/equity` (broker truth) to core-api.
///
/// This route lives on core-api's **submit** router, which is mounted only
/// when the order path is armed. A disarmed deployment answers 404 here and
/// `forward_get_json` turns that into an `Err` — which is correct and must
/// stay that way. "We could not ask the broker" and "the account is worth
/// zero" are different facts; a panel that renders the first as `$0.00` is the
/// SP3 B5 defect over again.
#[server]
pub async fn account_equity() -> Result<EquityView, ServerFnError> {
    forward_get_json("/account/equity", "/account/equity", "account equity", None).await
}

/// Proxy `GET /account/summary` (gap #24). Same armed-only mounting and the
/// same rule as [`account_equity`]: an error is "could not ask the broker",
/// never zeros and never "not blocked".
#[server]
pub async fn account_summary() -> Result<AccountSummaryView, ServerFnError> {
    forward_get_json(
        "/account/summary",
        "/account/summary",
        "account summary",
        None,
    )
    .await
}

/// Proxy `GET /account/portfolio-history?period=&timeframe=`, narrowing the
/// vendor body to [`PortfolioHistoryView`].
///
/// The narrowing happens server-side so `base_value`'s raw JSON token becomes
/// an owned `String` before it crosses to the client.
#[server]
pub async fn portfolio_history(
    period: String,
    timeframe: String,
) -> Result<PortfolioHistoryView, ServerFnError> {
    // Both are spliced into a query string: anything but ASCII alphanumerics
    // (`1A`, `1D`, `15Min`) could add or truncate parameters (#118 sweep).
    let plain = |v: &str| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric());
    if !plain(&period) || !plain(&timeframe) {
        return Err(ServerFnError::new("invalid portfolio history range"));
    }
    let path = format!("/account/portfolio-history?period={period}&timeframe={timeframe}");
    let raw: RawPortfolioHistory = forward_get_json(
        &path,
        "/account/portfolio-history",
        "portfolio history",
        None,
    )
    .await?;
    Ok(narrow_history(raw))
}

/// Narrow the vendor body, keeping `base_value` as its undecoded token.
///
/// One instrument's realized P&L, from core-api's `GET /account/pnl`
/// (`core_api::account_pnl::InstrumentPnlView`). Money is a decimal STRING and
/// is rendered verbatim — it is never parsed to f64 anywhere on this path.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub struct InstrumentPnlView {
    pub instrument_id: String,
    pub realized_pnl: String,
}

/// One account-level broker cost bucket. `label` is core-api's, not this
/// build's: a `kind` written by a newer core-api still renders with a name
/// rather than as a bare number the operator has to look up.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub struct CostView {
    pub kind: i16,
    pub label: String,
    pub net_amount: String,
}

/// core-api's `GET /account/pnl` — the provenance behind the account panel's
/// headline figures (`F-14`).
///
/// `costs` sit BESIDE `realized_pnl_total`, never inside it. They carry no
/// symbol and are batched across trades, so allocating them to an instrument
/// would be invented; the panel must render them as their own line for the
/// same reason.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub struct AccountPnlView {
    pub by_instrument: Vec<InstrumentPnlView>,
    pub realized_pnl_total: String,
    pub costs: Vec<CostView>,
    pub costs_total: String,
    /// Net lifetime funding, or `None` when no journal has ever been ingested.
    /// `None` is NOT zero: an all-time P&L computed against an assumed zero
    /// would report the whole account balance as profit.
    pub funding_total: Option<String>,
    /// Always true from core-api. Carried rather than dropped so this figure
    /// cannot be rendered as one operator's slice of a shared account
    /// (CLAUDE.md principle #9).
    pub account_wide: bool,
}

/// Proxy `GET /account/pnl`.
#[server]
pub async fn account_pnl() -> Result<AccountPnlView, ServerFnError> {
    forward_get_json("/account/pnl", "/account/pnl", "account P&L", None).await
}

/// Split out of [`portfolio_history`] so it can be exercised against a real
/// captured frame — the decode is the part that breaks when the vendor shape
/// drifts, and it must not need a live broker to test.
#[cfg(feature = "server")]
fn narrow_history(raw: RawPortfolioHistory) -> PortfolioHistoryView {
    PortfolioHistoryView {
        base_value: raw.base_value.map(|v| v.get().trim().to_string()),
        equity: raw.equity,
    }
}

/// Whether `status` is one of core-api's four recognized
/// `?status=` values for `GET /strategies`
/// (`services/core-api/src/strategy_registry/http.rs::parse_status`). core-api
/// 400s on a missing or unrecognized value — this app should never send it
/// one, so the check runs before the network call rather than after a 400
/// comes back.
///
/// Mirrors `parse_status` exactly (same four literals, same wire spelling as
/// `crate::factory::types::StrategyStatus`'s `snake_case` serialization) but
/// is not implemented in terms of it: `parse_status` lives in `core-api` and
/// this crate does not depend on that crate, so the four strings are
/// necessarily re-listed here — the two places to keep in sync are this
/// function and `StrategyStatus`'s own serialization test in
/// `crate::factory::types`.
#[cfg(feature = "server")]
fn is_known_status(status: &str) -> bool {
    matches!(status, "candidate" | "approved" | "rejected" | "retired")
}

/// Proxy `GET /strategies?status=<s>` to core-api. `status` MUST be one of
/// the four values `is_known_status` recognizes — core-api 400s on anything
/// else (including a missing param, which this signature can't send: the
/// argument is a required `String`), so an unrecognized value is rejected
/// here as an `Err` before any network call, rather than forwarded to
/// surface core-api's 400 secondhand.
/// The version an admin has activated for `id`, or `None` when nothing is
/// active. R-BL7.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
pub struct ActiveView {
    pub version: Option<i32>,
}

/// Proxy `GET /strategies/{id}/active`.
#[server]
pub async fn active_version(id: String) -> Result<ActiveView, ServerFnError> {
    let id = registry_shaped_strategy_id(&id)?;
    let path = format!("/strategies/{id}/active");
    forward_get_json(&path, "/strategies/{id}/active", "active version", None).await
}

/// What an activate/deactivate attempt did. Distinct from a bare `bool` so the
/// screen can tell "core-api refused" from "core-api was unreachable" — the
/// second may have taken effect and the first definitely did not.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub enum ActivationOutcome {
    Ok,
    /// core-api answered, and said no. `status` is its HTTP code.
    Refused {
        status: u16,
        message: String,
    },
    /// The request may or may not have arrived. Re-read before retrying.
    Unreachable,
}

/// Proxy `POST /strategies/{id}/versions/{version}/activate` (R-BL7).
///
/// **Admin-only at core-api, and that gate is the real one.** This proxy adds
/// no authority: it forwards the operator's session cookie and CSRF token, and
/// core-api decides. A non-admin session reaching here still gets a 403, which
/// is why the screen may hide the control for convenience but must never treat
/// hiding it as the security boundary.
#[server]
pub async fn activate_version(
    id: String,
    version: i32,
    csrf_token: Option<String>,
) -> Result<ActivationOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("activate_version")?;
    let path = activate_path(&id, version)?;
    post_activation(&path, csrf_token).await
}

/// The core-api path for activating `id`'s `version`, or an `Err` when `id`
/// could reshape that path (#118: `../admin/panic?` normalised to
/// `POST /admin/panic`). Same check `strategy` applies to a GET.
#[cfg(feature = "server")]
fn activate_path(id: &str, version: i32) -> Result<String, ServerFnError> {
    let id = registry_shaped_strategy_id(id)?;
    Ok(format!("/strategies/{id}/versions/{version}/activate"))
}

/// The core-api path for deactivating `id`; see [`activate_path`].
#[cfg(feature = "server")]
fn deactivate_path(id: &str) -> Result<String, ServerFnError> {
    let id = registry_shaped_strategy_id(id)?;
    Ok(format!("/strategies/{id}/deactivate"))
}

/// `id` trimmed, when it is safe to splice into a `/strategies/{id}` path.
#[cfg(feature = "server")]
fn registry_shaped_strategy_id(id: &str) -> Result<&str, ServerFnError> {
    let id = id.trim();
    if is_registry_shaped(id) {
        Ok(id)
    } else {
        Err(ServerFnError::new("invalid strategy id"))
    }
}

/// Proxy `POST /strategies/{id}/deactivate` (R-BL7).
#[server]
pub async fn deactivate_strategy(
    id: String,
    csrf_token: Option<String>,
) -> Result<ActivationOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("deactivate_strategy")?;
    let path = deactivate_path(&id)?;
    post_activation(&path, csrf_token).await
}

#[cfg(feature = "server")]
async fn post_activation(
    path: &str,
    csrf_token: Option<String>,
) -> Result<ActivationOutcome, ServerFnError> {
    post_for_outcome(
        path,
        "/strategies/activation",
        &serde_json::json!({}),
        csrf_token,
    )
    .await
}

/// POST `body` to `path` with the CSRF token, and say what came of it in
/// [`ActivationOutcome`]'s three answers. `log_path` is the fixed literal
/// logged in place of `path`.
#[cfg(feature = "server")]
async fn post_for_outcome<T: Serialize + ?Sized>(
    path: &str,
    log_path: &'static str,
    body: &T,
    csrf_token: Option<String>,
) -> Result<ActivationOutcome, ServerFnError> {
    let resp = match crate::server::proxy::forward_post_json_csrf(
        path,
        body,
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = log_path,
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            // NOT an Err. The request may have reached core-api and taken
            // effect; claiming it failed would invite a second attempt against
            // an unknown state. The screen re-reads the state instead.
            return Ok(ActivationOutcome::Unreachable);
        }
    };
    let status = resp.status().as_u16();
    if resp.status().is_success() {
        return Ok(ActivationOutcome::Ok);
    }
    let message = resp
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .unwrap_or_else(|| "core-api refused the change".to_string());
    Ok(ActivationOutcome::Refused { status, message })
}

/// One strategy the registry says should be running but whose beats do not
/// confirm it (R-BL6).
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct DriftRow {
    pub strategy_id: String,
    pub active_version: i32,
    pub reported_version: Option<i32>,
    pub last_beat_age_secs: Option<i64>,
    /// `never_deployed` | `stale` | `wrong_version`.
    pub kind: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct DriftView {
    pub stale_after_secs: i64,
    pub drifted: Vec<DriftRow>,
}

/// One activated strategy in `GET /strategy-fleet` (gap #31).
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct FleetRow {
    pub strategy_id: String,
    pub active_version: i32,
    pub activated_by: String,
    /// RFC 3339, as core-api serializes it.
    pub activated_at: String,
    pub activation_age_secs: i64,
    #[serde(default)]
    pub reported_version: Option<i32>,
    #[serde(default)]
    pub last_beat_age_secs: Option<i64>,
    /// `running` | `starting` | `never_deployed` | `stale` | `wrong_version`.
    pub liveness: String,
    #[serde(default)]
    pub halted_at_ns: Option<i64>,
    #[serde(default)]
    pub halt_reason: Option<String>,
}

/// A bot still reporting a version with no pointer.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct UnactivatedRow {
    pub strategy_id: String,
    pub reported_version: i32,
    pub last_beat_age_secs: i64,
    #[serde(default)]
    pub since_pointer_change_secs: Option<i64>,
    /// `stopping` | `running_unactivated`.
    pub state: String,
    #[serde(default)]
    pub halted_at_ns: Option<i64>,
    #[serde(default)]
    pub halt_reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct FleetView {
    pub stale_after_secs: i64,
    pub activation_grace_secs: i64,
    pub active: Vec<FleetRow>,
    #[serde(default)]
    pub unactivated_running: Vec<UnactivatedRow>,
}

/// Proxy `GET /strategy-fleet`. As with drift, an `Err` is "could not check",
/// never "nothing is running".
#[server]
pub async fn strategy_fleet() -> Result<FleetView, ServerFnError> {
    forward_get_json("/strategy-fleet", "/strategy-fleet", "strategy fleet", None).await
}

/// The drift banner's view, from the same fleet snapshot the table shows, so
/// the two can never contradict each other on one page. The kinds are the
/// three core-api's drift alarm reports.
pub fn drift_view_from_fleet(f: &FleetView) -> DriftView {
    DriftView {
        stale_after_secs: f.stale_after_secs,
        drifted: f
            .active
            .iter()
            .filter(|r| {
                matches!(
                    r.liveness.as_str(),
                    "never_deployed" | "stale" | "wrong_version"
                )
            })
            .map(|r| DriftRow {
                strategy_id: r.strategy_id.clone(),
                active_version: r.active_version,
                reported_version: r.reported_version,
                last_beat_age_secs: r.last_beat_age_secs,
                kind: r.liveness.clone(),
            })
            .collect(),
    }
}

/// Proxy `GET /strategies/drift` to core-api (R-BL6).
///
/// An `Err` here must NEVER be rendered as "nothing is drifting". core-api
/// answers 500 rather than an empty list when the drift query fails, precisely
/// so a failed read cannot be mistaken for a clean bill of health -- and the
/// banner keeps that distinction (see `components::strategy_drift`).
#[server]
pub async fn strategy_drift() -> Result<DriftView, ServerFnError> {
    forward_get_json(
        "/strategies/drift",
        "/strategies/drift",
        "strategy drift",
        None,
    )
    .await
}

#[server]
pub async fn strategies(
    status: String,
) -> Result<Vec<crate::factory::types::StrategyRow>, ServerFnError> {
    if !is_known_status(&status) {
        return Err(ServerFnError::new("invalid strategy status"));
    }

    let path = format!("/strategies?status={status}");
    forward_get_json(&path, "/strategies", "strategies", None).await
}

/// Proxy `GET /strategies/{id}` to core-api — every version of `id`, newest
/// first.
///
/// **A 404 is a real error state, not an empty list.** core-api answers 404
/// when `id` is entirely unknown; this surfaces as `Err`, distinct from
/// [`strategy_promotions`] below, which legitimately answers `Ok(vec![])`
/// for the identical id when the strategy exists but has no promotion
/// history yet. Collapsing the two into the same "empty" shape would make
/// the detail screen unable to tell "no such strategy" from "exists, never
/// promoted".
#[server]
pub async fn strategy(
    id: String,
) -> Result<Vec<crate::factory::types::StrategyRow>, ServerFnError> {
    let id = id.trim();
    if !is_registry_shaped(id) {
        // A malformed id is a caller bug (this app only ever hands the page
        // an id it already read from core-api), not a transient condition.
        return Err(ServerFnError::new("invalid strategy id"));
    }

    let path = format!("/strategies/{id}");
    // The log path is a fixed literal, never the interpolated one -- the real
    // id must not reach the logs.
    forward_get_json(
        &path,
        "/strategies/{id}",
        "strategy",
        Some("unknown strategy"),
    )
    .await
}

/// Proxy `GET /strategies/{id}/promotions` to core-api — every promotion
/// attempt recorded against `id`, newest first.
///
/// **An unknown id is `Ok(vec![])`, not an error.** core-api answers `[]`
/// both for "exists, never promoted" and for "id unknown entirely" — this
/// endpoint answers "what happened", not "does this exist" (that's
/// [`strategy`] above's job). Treating an empty list as an error here would
/// make the promotions tab flash a false failure for the common, unremarkable
/// case of a brand-new candidate.
///
/// # Error hygiene (F-BL6, resolved)
///
/// This proxy's opaque error string used to differ from [`strategies`] and
/// [`strategy`], which interpolated core-api's status code into a
/// browser-visible message — three proxies added in one commit, two
/// conventions. All of them now go through [`forward_get_json`], which settled
/// it on the opaque form and is the single place to change it.
#[server]
pub async fn strategy_promotions(
    id: String,
) -> Result<Vec<crate::factory::types::PromotionRow>, ServerFnError> {
    let id = id.trim();
    if !is_registry_shaped(id) {
        return Err(ServerFnError::new("invalid strategy id"));
    }

    let path = format!("/strategies/{id}/promotions");
    forward_get_json(
        &path,
        "/strategies/{id}/promotions",
        "strategy promotions",
        None,
    )
    .await
}

/// Proxy `GET /strategies/{id}/pnl` to core-api: realized P&L per version
/// (gap #34).
///
/// An id with no closed lots is `Ok` with no rows, as for
/// [`strategy_promotions`]. A failure is `Err`, never an empty view: "no closed
/// trades" must not be claimed when nobody could look.
#[server]
pub async fn strategy_pnl(
    id: String,
) -> Result<crate::factory::types::StrategyPnlView, ServerFnError> {
    let id = id.trim();
    if !is_registry_shaped(id) {
        return Err(ServerFnError::new("invalid strategy id"));
    }

    let path = format!("/strategies/{id}/pnl");
    forward_get_json(&path, "/strategies/{id}/pnl", "strategy realized P&L", None).await
}

/// `GET /market/session` (gap #23): the US equity session as core-api's
/// order path sees it. Mirrors `core-api/src/market_session.rs`; every field
/// but `source` and `phase` may be absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketSessionView {
    /// `broker` (the broker's own clock) or `schedule` (fixed windows).
    pub source: String,
    /// `pre_market`, `regular`, `after_hours` or `closed`.
    pub phase: String,
    #[serde(default)]
    pub broker_phase: Option<String>,
    #[serde(default)]
    pub phase_until_ns: Option<i64>,
    #[serde(default)]
    pub next_open_ns: Option<i64>,
    #[serde(default)]
    pub next_close_ns: Option<i64>,
    /// `None` on the schedule, which cannot know a holiday.
    #[serde(default)]
    pub is_market_day: Option<bool>,
    #[serde(default)]
    pub broker_ts_ns: Option<i64>,
    #[serde(default)]
    pub checked_at_ns: i64,
    /// Why the schedule answered.
    #[serde(default)]
    pub fallback_reason: Option<String>,
}

/// Proxy `GET /market/session` to core-api.
#[server]
pub async fn market_session() -> Result<MarketSessionView, ServerFnError> {
    forward_get_json("/market/session", "/market/session", "market session", None).await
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
/// Called from `close_position`/`cancel_orders_for_instrument`'s `#[server]`
/// bodies (instrument ids) and, as of the strategy-factory GET proxies, from
/// `strategy`/`strategy_promotions` (strategy ids) — the hazard is identical
/// regardless of which registry the id names, so the one predicate covers
/// both rather than growing a near-duplicate. All are `#[server]` bodies
/// that compile solely under the `server` feature — gated the same way as
/// this module's other server-only pure helpers (`safe_error_kind`,
/// `bar_to_view`) so a client-only (`web` feature) build does not warn on an
/// unreachable private fn.
///
/// # The guarantees this is a superset of (F-BL6)
///
/// Strategy ids are constrained at `POST /strategies` by
/// `contracts::spec::parse_any` to `^[a-z0-9][a-z0-9-]{2,63}$`. Instrument ids
/// come from `contracts/registry/instruments.yaml`. This predicate is a strict
/// **superset** of both, which is why nothing misfires today — it accepts
/// everything they can produce, and rejects the dot-segments (`.`, `..`) that
/// are the actual hazard.
///
/// That subset relationship is the load-bearing part and is pinned by
/// `strategy_id_charset_is_a_subset_of_is_registry_shaped` below. If a future
/// spec version relaxes the id charset — signal ids already permit `_` — a
/// legitimate id could start failing here, and the list screen would link to a
/// detail screen answering "No such strategy" for a strategy that exists. That
/// is the B4-BL6 shape at the id seam: "we refused to ask" rendering as "it
/// does not exist".
///
/// Public and ungated so the WASM client applies the same rule before it
/// builds a link (the blotter's Source column).
pub fn is_registry_shaped(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && id.chars().any(|c| c.is_ascii_alphanumeric())
}

/// `POST /positions/{instrument_id}/close` — places a real order to flatten
/// the instrument's ledger position: a market order in the regular session
/// and for crypto, an extended-hours limit before and after it (refused, 422
/// `close_unpriced`, when there is no reliable price), and a market order that
/// waits for the next open overnight.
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
            return Ok(panic_transport_failure());
        }
    };

    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(path = "/admin/panic", status, "panic sweep proxied");
    Ok(crate::admin::panic::classify_panic_response(status, &body))
}

/// One strategy version's kill-switch state (gap #30), from
/// `GET /strategies/{id}/versions/{version}/risk-state`. All `None` is the
/// normal state of a version that has not traded or halted.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
pub struct RiskStateView {
    /// Decimal string (principle 4). Account-wide equity peak the drawdown
    /// is measured from, not this strategy's own P&L.
    pub peak_equity: Option<String>,
    /// When the halt latched. A halted strategy keeps its heartbeat, so
    /// drift stays quiet: this is the only signal.
    pub halted_at_ns: Option<i64>,
    pub halt_reason: Option<String>,
}

#[server]
pub async fn strategy_risk_state(id: String, version: i32) -> Result<RiskStateView, ServerFnError> {
    let id = id.trim();
    if !is_registry_shaped(id) || version < 1 {
        return Err(ServerFnError::new("invalid strategy id"));
    }
    let path = format!("/strategies/{id}/versions/{version}/risk-state");
    forward_get_json(
        &path,
        "/strategies/{id}/versions/{version}/risk-state",
        "risk state",
        None,
    )
    .await
}

/// One of a strategy's own orders the broker still holds open (gap #32),
/// from `GET /orders/working?strategy_id=`. Bracket legs are broker-minted and
/// never listed; the route carries no qty or price.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct WorkingOrderView {
    pub instrument_id: String,
    pub side: String,
    pub client_order_id: String,
    pub status: String,
    pub submitted_ns: i64,
}

#[server]
pub async fn strategy_working_orders(
    strategy_id: String,
) -> Result<Vec<WorkingOrderView>, ServerFnError> {
    let id = strategy_id.trim();
    if !is_registry_shaped(id) {
        return Err(ServerFnError::new("invalid strategy id"));
    }
    let path = format!("/orders/working?strategy_id={id}");
    forward_get_json(&path, "/orders/working", "working orders", None).await
}

/// What cancelling one of a strategy's own working orders did. Fixed copy
/// per variant; no server string reaches the screen.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub enum WorkingCancelOutcome {
    /// 200 with a broker id.
    Cancelled,
    /// 200 with `"canceled": null`: the broker no longer held it live.
    AlreadyGone,
    /// 404: core-api does not attribute that order to this strategy.
    NotThisStrategys,
    /// Any other status, as a code this module chose.
    Failed { status: u16 },
    /// Could not reach core-api. The cancel may or may not have landed.
    Unreachable,
}

/// Classify `POST /orders/working/cancel`'s answer. Pure, so it is tested.
pub fn classify_working_cancel(status: u16, body: &str) -> WorkingCancelOutcome {
    match status {
        200 => {
            let gone = serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .is_some_and(|v| v.get("canceled").is_some_and(|c| c.is_null()));
            if gone {
                WorkingCancelOutcome::AlreadyGone
            } else {
                WorkingCancelOutcome::Cancelled
            }
        }
        404 => WorkingCancelOutcome::NotThisStrategys,
        other => WorkingCancelOutcome::Failed { status: other },
    }
}

/// Cancel ONE order a strategy placed, by client order id (gap #32). Narrower
/// than the per-instrument cancel: core-api refuses any id it does not
/// attribute to `strategy_id`, so a manual order or another bot's is never
/// touched. Same two guards as every other write here.
#[server]
pub async fn cancel_strategy_working_order(
    strategy_id: String,
    client_order_id: String,
    csrf_token: Option<String>,
) -> Result<WorkingCancelOutcome, ServerFnError> {
    // MUST be the first statement.
    crate::server::origin::require_same_origin("cancel_strategy_working_order")?;
    let strategy_id = strategy_id.trim().to_string();
    if !is_registry_shaped(&strategy_id) || client_order_id.trim().is_empty() {
        return Err(ServerFnError::new("invalid strategy or order id"));
    }
    let resp = match crate::server::proxy::forward_post_json_csrf(
        "/orders/working/cancel",
        &serde_json::json!({ "strategy_id": strategy_id, "client_order_id": client_order_id.trim() }),
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/orders/working/cancel",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(WorkingCancelOutcome::Unreachable);
        }
    };
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(
        path = "/orders/working/cancel",
        status,
        "working-order cancel proxied"
    );
    Ok(classify_working_cancel(status, &body))
}

/// The two narrower emergency sweeps beside Panic (gap #6). Each maps to one
/// fixed core-api route; the browser can never name a path.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum NarrowSweep {
    /// `POST /admin/orders/cancel-all`: Alpaca's account-wide DELETE. Closes
    /// nothing, and removes every protective stop.
    CancelAllOrders,
    /// `POST /admin/positions/flatten-all`: close every position at market.
    /// Cancels nothing, so resting orders (and stops) stay where they are.
    FlattenAllPositions,
}

impl NarrowSweep {
    pub fn path(self) -> &'static str {
        match self {
            NarrowSweep::CancelAllOrders => "/admin/orders/cancel-all",
            NarrowSweep::FlattenAllPositions => "/admin/positions/flatten-all",
        }
    }
}

/// Proxy one of the narrower sweeps. Same guards and the same response
/// envelope as [`admin_panic`] (`admin::http::run_guarded_sweep` answers
/// both), so the same classifier reads it, and a transport failure is again
/// `Unreachable`, never "nothing happened".
#[server]
pub async fn admin_narrow_sweep(
    sweep: NarrowSweep,
    csrf_token: Option<String>,
) -> Result<crate::admin::panic::PanicOutcome, ServerFnError> {
    // MUST be the first statement.
    crate::server::origin::require_same_origin("admin_narrow_sweep")?;
    let path = sweep.path();
    let resp = match crate::server::proxy::forward_post_json_csrf(
        path,
        &serde_json::json!({}),
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path,
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(panic_transport_failure());
        }
    };
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    tracing::info!(path, status, "narrow sweep proxied");
    Ok(crate::admin::panic::classify_panic_response(status, &body))
}

/// What a transport failure on the panic sweep means (B5-BL5).
///
/// **Never `Err`, and never anything that reads as "nothing happened".** The
/// request may or may not have reached core-api, so the sweep's effect is
/// genuinely unknown — and this is the one screen where "unknown" rendered as
/// "fine" is the failure its whole brief is written against. `Unreachable`
/// carries that uncertainty into the UI; an `Err` would surface as a generic
/// error the screen has no variant for.
///
/// A three-line function so the rule is nameable and testable at all: the
/// glue around it lives in a `#[server]` body, which cannot run in a test
/// (no request context). The status→outcome half is
/// `admin::panic::classify_panic_response`, exhaustively tested there.
///
/// Server-only, like the other proxy helpers in this file: `#[server]` compiles
/// `admin_panic`'s body away on the client (it becomes a network call), so the
/// sole non-test caller vanishes there and this is dead code in the WASM build.
/// Left ungated it fails `-D warnings` the moment CI compiles the client.
#[cfg(feature = "server")]
pub(crate) fn panic_transport_failure() -> crate::admin::panic::PanicOutcome {
    crate::admin::panic::PanicOutcome::Unreachable
}

/// Proxy `POST /auth/logout` to core-api
/// (`services/core-api/src/auth/http.rs::logout`). Ends the session core-api
/// holds — the session cookie is `HttpOnly`, so only core-api can invalidate
/// it, and this function never merely clears local state. The caller
/// (`NavHeader`) must navigate to `/login` itself on `Ok(true)`; this
/// function does not — it has no navigator, only an HTTP result.
///
/// Same two-guard shape as [`admin_panic`]/[`place_order`]/[`close_position`]:
/// `require_same_origin` runs first, and `csrf_token` shadows the
/// module-level `csrf_token` server fn for this function's body, so a bare
/// `csrf_token()` self-fetch call here is a compile error. That only blocks
/// the *accidental* unqualified call — it does not stop a determined caller
/// from writing `crate::api::csrf_token()`, which still resolves. The guard
/// is against a slip, not a hard language-level block.
///
/// **Unlike `admin_panic`/`place_order`/`close_position`, a transport failure
/// here is `Err`, not a classified `Ok(Unreachable)` variant** — this
/// function's return type is a plain `bool`, matching [`login`]'s posture,
/// not a typed outcome enum. `Ok(true)` only on a 2xx from core-api (the
/// handler answers 204 on success). Any non-2xx is `Ok(false)`: the session
/// was not confirmed ended, so the caller must say so and must not navigate
/// away — the failure mode that matters is a screen that claims a clean
/// sign-out while a session is still live on a shared machine (see this
/// function's brief). A transport failure (core-api unreachable) is `Err`
/// for the same reason: the caller genuinely cannot tell whether core-api
/// ever saw the request, so it must not be reported as a clean sign-out
/// either.
///
/// Never logs the token or any response body — path, numeric status, fixed
/// error kind only.
#[server]
pub async fn logout(csrf_token: Option<String>) -> Result<bool, ServerFnError> {
    // MUST be the first statement.
    crate::server::origin::require_same_origin("logout")?;

    let resp = crate::server::proxy::forward_post_json_csrf(
        "/auth/logout",
        &serde_json::json!({}),
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    .map_err(|e| {
        tracing::warn!(
            path = "/auth/logout",
            kind = safe_error_kind(&e),
            "core-api proxy request failed"
        );
        ServerFnError::new("could not reach core-api")
    })?;

    let status = resp.status();
    tracing::info!(
        path = "/auth/logout",
        status = status.as_u16(),
        "logout proxied"
    );
    Ok(status.is_success())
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

    /// F-BL6. `is_registry_shaped` guards strategy ids as well as instrument
    /// ids, but the real strategy-id guarantee lives elsewhere — the schema
    /// pattern `^[a-z0-9][a-z0-9-]{2,63}$`, enforced at `POST /strategies` by
    /// `contracts::spec::parse_any`. Nothing misfires today only because this
    /// predicate is a strict **superset** of that pattern, and that fact was
    /// recorded in a verification document rather than in code or a test.
    ///
    /// Pinned here so a future relaxation of either side has to break a test
    /// rather than silently produce a "No such strategy" for a strategy that
    /// exists. Generates every id the pattern can produce at the boundaries
    /// (first char, body chars, min/max length) rather than sampling a
    /// handful, since the point is coverage of the *charset*, not of examples.
    #[test]
    fn strategy_id_charset_is_a_subset_of_is_registry_shaped() {
        let first: Vec<char> = ('a'..='z').chain('0'..='9').collect();
        let body: Vec<char> = ('a'..='z').chain('0'..='9').chain(['-']).collect();

        // Every legal first character, at the pattern's minimum length (3).
        for f in &first {
            let id = format!("{f}aa");
            assert!(
                is_registry_shaped(&id),
                "schema-legal strategy id {id:?} must not be rejected"
            );
        }
        // Every legal body character, in both interior and trailing position.
        for b in &body {
            for id in [format!("a{b}a"), format!("aa{b}")] {
                assert!(
                    is_registry_shaped(&id),
                    "schema-legal strategy id {id:?} must not be rejected"
                );
            }
        }
        // The pattern's maximum length (1 + 63 = 64).
        let longest = format!("a{}", "z-".repeat(32).chars().take(63).collect::<String>());
        assert_eq!(longest.len(), 64);
        assert!(is_registry_shaped(&longest));

        // And the real ids in the tree today.
        assert!(is_registry_shaped("btc-reversion-v1"));
    }
}

/// Shared test-only infrastructure for pinning `CORE_API_URL` to a
/// guaranteed-unroutable address for the duration of a test. Lives at file
/// scope (not nested inside a single test module) because it now has two
/// independent sets of callers -- `place_order_tests` (the four
/// `*_refuses_without_a_request_context` regression pins) and
/// `factory_proxy_tests` (the three `*_rejects_..._before_any_network_call`
/// pins below) -- and `std::env::set_var`/`remove_var` mutate process-wide
/// state that `cargo test` can run from parallel threads in one process. Two
/// *independent* `Mutex`es guarding the same env var would not actually
/// serialize each other; one shared lock, used by every caller, does.
#[cfg(all(test, feature = "server"))]
mod core_api_url_test_pin {
    /// Confirmed by grep that no other test in this workspace reads or
    /// writes `CORE_API_URL` (`server/proxy.rs::core_api_base` is its only
    /// reader), so this lock only ever contends with itself.
    static CORE_API_URL_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// RAII pin of `CORE_API_URL` to `http://127.0.0.1:1` — port 1 (TCPMUX)
    /// is a reserved system port below 1024; binding it requires root, so no
    /// unprivileged core-api process (exactly how this repo's local recipe
    /// runs) can ever be listening there. A connection attempt fails
    /// immediately (`ECONNREFUSED`) rather than risking a slow timeout or,
    /// worse, actually reaching something.
    ///
    /// Exists so that a test whose entire purpose is to fire when some guard
    /// (`require_same_origin`, or a plain validation `if`) regresses can
    /// safely execute the fallthrough that regression causes. Without this
    /// pin, a regressed guard on a developer machine running the repo's
    /// documented local core-api recipe would submit a REAL order -- or, for
    /// `close_position`, a REAL market close flattening a live paper
    /// position -- before the test's assertion ever ran. Holds the lock for
    /// its whole lifetime and restores whatever value was present on drop
    /// (including on panic, since drop still runs during unwind).
    pub struct UnroutableCoreApi {
        _lock: std::sync::MutexGuard<'static, ()>,
        prior: Option<String>,
    }

    impl UnroutableCoreApi {
        pub fn pin() -> Self {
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
}

/// `orders`/`positions`/`leaderboard`/`capabilities`/`current_user`/
/// `ledger_positions` -- the GET proxies these three new functions are
/// patterned on -- carry no tests of their own anywhere in this module: they
/// take no arguments, so there is no validation guard to pin and nothing
/// pure to test in isolation from a live core-api. `strategies`/`strategy`/
/// `strategy_promotions` differ: each takes an argument this app must
/// validate itself (core-api 400s/404s otherwise), so that guard is both
/// testable and worth pinning -- same rationale as `is_registry_shaped`
/// above and `place_order_tests` below (regression pins for a guard that
/// runs before any network call).
///
/// **Unlike `place_order_tests`, `.is_err()` alone cannot pin these guards.**
/// For `place_order`/`close_position`, the guard produces `Err` while a
/// network failure produces `Ok(SubmitOutcome::Unreachable)` -- the two
/// outcomes are distinguishable by variant alone. For a GET proxy there is
/// no such asymmetry: `forward_get` failures are *also* mapped to `Err`
/// (`"could not reach core-api"`), so a test that only asserted `.is_err()`
/// would still pass if the validation guard were deleted entirely, as long
/// as the fallthrough network call also failed for any reason -- which it
/// reliably would in a sandboxed test environment with no core-api
/// listening. (Verified this empirically before writing it this way:
/// temporarily inverting `is_known_status`'s condition in `strategies` left
/// the naive `.is_err()`-only version of this test green, because the
/// unvalidated call still failed to connect to the default
/// `http://localhost:8080`.) Each test below therefore pins `CORE_API_URL`
/// to a guaranteed-unroutable address via `UnroutableCoreApi` *and* asserts
/// on the returned error's message text, not just its `Result` variant --
/// the validation guard's message is fixed and independent of
/// `CORE_API_URL`, while a fallthrough produces the network-failure message
/// instead. A regressed guard now fails the message assertion even though
/// `.is_err()` would still hold.
#[cfg(all(test, feature = "server"))]
mod factory_proxy_tests {
    use super::core_api_url_test_pin::UnroutableCoreApi;
    use super::*;

    #[test]
    fn is_known_status_accepts_exactly_the_four_wire_values() {
        assert!(is_known_status("candidate"));
        assert!(is_known_status("approved"));
        assert!(is_known_status("rejected"));
        assert!(is_known_status("retired"));
    }

    #[test]
    fn is_known_status_rejects_anything_core_api_would_400_on() {
        assert!(!is_known_status(""));
        assert!(!is_known_status("Candidate"));
        assert!(!is_known_status("CANDIDATE"));
        assert!(!is_known_status("bogus"));
        // A trailing space is not one of the four literals -- core-api's own
        // `parse_status` would reject it too (exact `&str` match).
        assert!(!is_known_status("candidate "));
    }

    #[tokio::test]
    async fn strategies_rejects_an_unrecognized_status_before_any_network_call() {
        let _pin = UnroutableCoreApi::pin();
        let result = strategies("bogus".into()).await;
        let err = result.expect_err("an unrecognized status must be rejected");
        assert!(
            err.to_string().contains("invalid strategy status"),
            "expected the validation guard's own message, got: {err} -- a \
             network-failure message here would mean the guard did not run \
             and this fell through to forward_get instead"
        );
    }

    #[tokio::test]
    async fn strategy_rejects_a_malformed_id_before_any_network_call() {
        // Same hazard `is_registry_shaped_tests::rejects_path_metacharacters`
        // pins for `close_position` -- an id that would collapse a URL path
        // if spliced unchecked into `/strategies/{id}`.
        let _pin = UnroutableCoreApi::pin();
        let result = strategy("../admin".into()).await;
        let err = result.expect_err("a malformed id must be rejected");
        assert!(
            err.to_string().contains("invalid strategy id"),
            "expected the validation guard's own message, got: {err}"
        );
    }

    #[tokio::test]
    async fn strategy_promotions_rejects_a_malformed_id_before_any_network_call() {
        let _pin = UnroutableCoreApi::pin();
        let result = strategy_promotions("..".into()).await;
        let err = result.expect_err("a malformed id must be rejected");
        assert!(
            err.to_string().contains("invalid strategy id"),
            "expected the validation guard's own message, got: {err}"
        );
    }

    #[tokio::test]
    async fn strategy_pnl_rejects_a_malformed_id_before_any_network_call() {
        let _pin = UnroutableCoreApi::pin();
        let result = strategy_pnl("../pnl".into()).await;
        let err = result.expect_err("a malformed id must be rejected");
        assert!(
            err.to_string().contains("invalid strategy id"),
            "expected the validation guard's own message, got: {err}"
        );
    }
}

#[cfg(test)]
mod place_order_tests {
    use super::core_api_url_test_pin::UnroutableCoreApi;
    use super::*;

    #[test]
    fn a_present_csrf_token_is_forwarded_verbatim() {
        assert_eq!(csrf_header_value(Some("t0k3n")), "t0k3n");
    }

    /// **B5-BL5, the proxy half.** A transport failure on the panic sweep must
    /// never read as "nothing happened" -- the request may or may not have
    /// reached core-api, and this is the screen whose whole brief is written
    /// against rendering that uncertainty as safety.
    #[test]
    fn a_panic_transport_failure_is_unreachable_not_a_clean_outcome() {
        use crate::admin::panic::PanicOutcome;
        let out = panic_transport_failure();
        assert_eq!(out, PanicOutcome::Unreachable);
        // Specifically not any outcome that would let the screen render
        // reassuringly, and not a `Swept` report with an empty `unprotected`.
        assert!(!matches!(out, PanicOutcome::Swept(_)));
        assert!(crate::screens::admin_panic::outcome_is_alarming(&out));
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
            extended_hours: false,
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
            idea_id: None,
            protective_stop_px: None,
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

/// **`logout` is the one mutating proxy in this module where `.is_err()`
/// alone cannot pin the origin guard** (see `factory_proxy_tests`' doc for
/// the general shape of this trap). Every other regression pin above
/// (`place_order`, `close_position`, `cancel_orders_for_instrument`,
/// `admin_panic`) classifies a transport failure into a typed
/// `Ok(Unreachable)` variant, so a guard refusal (`Err`) and a network
/// fallthrough (`Ok`) are different `Result` variants and `.is_err()` alone
/// proves the guard ran. `logout` does not: its return type is a plain
/// `Result<bool, ServerFnError>` (matching `login`'s posture, per its own doc
/// comment), so a transport failure is *also* `Err` — exactly the same shape
/// `factory_proxy_tests` hit for the GET proxies. A test asserting only
/// `.is_err()` would stay green even if `require_same_origin("logout")` were
/// deleted outright, because the unguarded call would then fall through to
/// `forward_post_json_csrf`, fail to connect (no core-api listening in this
/// test process), and return `Err(ServerFnError::new("could not reach
/// core-api"))` — still `Err`, just for the wrong reason. This module
/// therefore follows `factory_proxy_tests`' fix: pin `CORE_API_URL` to a
/// guaranteed-unroutable address via `UnroutableCoreApi` (so the fallthrough
/// this regression would otherwise cause is safe to execute — see its own
/// doc for why that matters), and assert on the *message* of the returned
/// error, not just its variant. `require_same_origin`'s denial is always the
/// fixed string `"request rejected"` (`server::origin::require_same_origin`),
/// independent of `CORE_API_URL`; the fallthrough's message is
/// `"could not reach core-api"` instead. A regressed guard now fails the
/// message assertion even though `.is_err()` would still hold.
#[cfg(test)]
mod logout_tests {
    use super::core_api_url_test_pin::UnroutableCoreApi;
    use super::*;

    #[tokio::test]
    async fn logout_rejects_without_a_request_context_before_any_network_call() {
        let _pin = UnroutableCoreApi::pin();
        let result = logout(None).await;
        let err = result
            .expect_err("logout must refuse when there is no request context to prove same-origin");
        assert!(
            err.to_string().contains("request rejected"),
            "expected the origin guard's own message, got: {err} -- a \
             network-failure message here (\"could not reach core-api\") \
             would mean require_same_origin did not run first, or is \
             missing entirely"
        );
    }
}

/// #118. `activate_version`/`deactivate_strategy` were the only mutating
/// proxies with no origin guard, and they -- with the GET `active_version` --
/// spliced a caller-supplied `id` into the core-api path unchecked, so
/// `../admin/panic?` normalised to `POST /admin/panic`. Same pinning rules as
/// `logout_tests`/`factory_proxy_tests`: `CORE_API_URL` is pinned unroutable
/// so a regressed guard's fallthrough is harmless, and the assertion is on the
/// guard's own message, not just the `Result` variant.
#[cfg(all(test, feature = "server"))]
mod activation_guard_tests {
    use super::core_api_url_test_pin::UnroutableCoreApi;
    use super::*;

    #[tokio::test]
    async fn activate_version_refuses_without_a_request_context() {
        // Without the guard this falls through to the proxy and answers
        // Ok(ActivationOutcome::Unreachable) -- an Ok here means the origin
        // check is gone. DO NOT "fix" by asserting Ok.
        let _pin = UnroutableCoreApi::pin();
        let err = activate_version("btc-reversion-v1".into(), 3, None)
            .await
            .expect_err("activate_version must refuse without same-origin proof");
        assert!(err.to_string().contains("request rejected"), "got: {err}");
    }

    #[tokio::test]
    async fn deactivate_strategy_refuses_without_a_request_context() {
        let _pin = UnroutableCoreApi::pin();
        let err = deactivate_strategy("btc-reversion-v1".into(), None)
            .await
            .expect_err("deactivate_strategy must refuse without same-origin proof");
        assert!(err.to_string().contains("request rejected"), "got: {err}");
    }

    #[tokio::test]
    async fn set_idea_scan_refuses_without_a_request_context() {
        // Same pin as activation: an Ok(Unreachable) here means the origin
        // check is gone.
        let _pin = UnroutableCoreApi::pin();
        for paused in [true, false] {
            let err = set_idea_scan(paused, None)
                .await
                .expect_err("set_idea_scan must refuse without same-origin proof");
            assert!(err.to_string().contains("request rejected"), "got: {err}");
        }
    }

    #[test]
    fn the_idea_scan_switch_posts_the_contracts_key_and_values() {
        use contracts::admin_settings::{known, IDEA_DAILY_SCAN};
        assert_eq!(
            IDEA_SCAN_SETTING_PATH,
            format!("/settings/{IDEA_DAILY_SCAN}")
        );
        let k = known(IDEA_DAILY_SCAN).unwrap();
        assert!(k.accepts(idea_scan_value(true)) && k.accepts(idea_scan_value(false)));
        assert_ne!(idea_scan_value(true), idea_scan_value(false));
        // Resuming is setting it back to what an unset key reads as.
        assert_eq!(idea_scan_value(false), k.default);
    }

    #[test]
    fn a_traversal_id_never_becomes_an_activation_path() {
        for id in ["../admin/panic?", "..", "a/b", "x?y", ""] {
            assert!(activate_path(id, 1).is_err(), "activate accepted {id:?}");
            assert!(deactivate_path(id).is_err(), "deactivate accepted {id:?}");
        }
        assert_eq!(
            activate_path("btc-reversion-v1", 3).unwrap(),
            "/strategies/btc-reversion-v1/versions/3/activate"
        );
        assert_eq!(
            deactivate_path("btc-reversion-v1").unwrap(),
            "/strategies/btc-reversion-v1/deactivate"
        );
    }

    #[tokio::test]
    async fn active_version_rejects_a_traversal_id_before_any_network_call() {
        let _pin = UnroutableCoreApi::pin();
        let err = active_version("../admin/panic?".into())
            .await
            .expect_err("a malformed id must be rejected");
        assert!(
            err.to_string().contains("invalid strategy id"),
            "got: {err}"
        );
    }

    #[tokio::test]
    async fn portfolio_history_rejects_query_metacharacters_before_any_network_call() {
        let _pin = UnroutableCoreApi::pin();
        for (period, timeframe) in [("1A&x=y", "1D"), ("1A", "1D#"), ("", "1D")] {
            let err = portfolio_history(period.into(), timeframe.into())
                .await
                .expect_err("a non-alphanumeric parameter must be rejected");
            assert!(
                err.to_string().contains("invalid portfolio history range"),
                "got: {err}"
            );
        }
    }
}

#[cfg(all(test, feature = "server"))]
mod portfolio_history_tests {
    use super::*;

    /// A REAL `GET /v2/account/portfolio/history` frame captured from the
    /// Alpaca paper account. Hand-written fixtures are banned here for cause:
    /// the legacy system's fabricated ones stayed green while real frames
    /// failed. Provenance: `core-api/tests/fixtures/PORTFOLIO_HISTORY_PROVENANCE.md`.
    const REAL_FRAME: &str =
        include_str!("../../core-api/tests/fixtures/alpaca_portfolio_history.json");

    #[test]
    fn the_real_vendor_frame_decodes() {
        let raw: RawPortfolioHistory =
            serde_json::from_str(REAL_FRAME).expect("the captured frame must decode");
        let view = narrow_history(raw);
        assert!(view.base_value.is_some(), "the vendor sends base_value");
        assert!(
            view.equity.len() > 100,
            "a year of daily samples, got {}",
            view.equity.len()
        );
    }

    /// The point of the `RawValue`: the token reaches us as the vendor wrote
    /// it, not as an f64 re-rendered by `serde_json::Value`.
    #[test]
    fn base_value_survives_as_an_exact_decimal_token() {
        let raw: RawPortfolioHistory = serde_json::from_str(REAL_FRAME).unwrap();
        let base = narrow_history(raw).base_value.unwrap();
        assert!(
            rust_decimal::Decimal::from_str_exact(&base).is_ok(),
            "base_value must parse as an exact decimal, got {base:?}"
        );
        assert_eq!(
            base,
            wire_token(REAL_FRAME, "base_value"),
            "the token must be byte-identical to the wire: a substring check is \
             NOT enough here — `30000.000000` parsed through an f64 renders as \
             `30000`, which IS a substring of the wire token and slips past a \
             `contains`. Caught by mutation testing, not by review."
        );
    }

    /// The exact JSON token the vendor wrote for `key`, delimited — everything
    /// between the colon and the next `,` or `}`. Deliberately not a substring
    /// search; see the assertion in the test above.
    fn wire_token(frame: &str, key: &str) -> String {
        let start = frame
            .find(&format!("\"{key}\":"))
            .expect("key present in frame")
            + key.len()
            + 3;
        let rest = &frame[start..];
        let end = rest
            .find([',', '}'])
            .expect("token is followed by a delimiter");
        rest[..end].trim().to_string()
    }

    /// Guards the narrowing against a vendor body that omits the field
    /// entirely, which `#[serde(default)]` is there to absorb.
    #[test]
    fn a_body_without_base_value_narrows_to_none_rather_than_failing() {
        let raw: RawPortfolioHistory =
            serde_json::from_str(r#"{"equity":[1.0,null],"timeframe":"1D"}"#).unwrap();
        let view = narrow_history(raw);
        assert_eq!(view.base_value, None);
        assert_eq!(view.equity, vec![Some(1.0), None]);
    }
}

// ---------------------------------------------------------------------------
// Trade ideas (DECISIONS 21). Reads, plus two operator actions that change an
// IDEA's state and nothing else: asking for an analysis and dismissing one.
// Neither can place, cancel or close an order.
// ---------------------------------------------------------------------------

/// One idea as core-api's `/ideas` routes return it. Prices are decimal
/// strings, never parsed here. `effective_status` is what to show: an idea
/// past its expiry reads as expired even before the sweep marks it.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct IdeaView {
    pub id: String,
    pub symbol: String,
    pub origin: String,
    pub status: String,
    pub effective_status: String,
    #[serde(default)]
    pub status_reason: Option<String>,
    #[serde(default)]
    pub attempts: i64,
    #[serde(default)]
    pub direction_hint: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub rating: Option<String>,
    #[serde(default)]
    pub entry_px: Option<String>,
    #[serde(default)]
    pub stop_px: Option<String>,
    #[serde(default)]
    pub target_px: Option<String>,
    #[serde(default)]
    pub reference_px: Option<String>,
    /// The committee's TradeIdea, kept verbatim. Its text fields are
    /// model output: rendered as text nodes only.
    #[serde(default)]
    pub idea: Option<serde_json::Value>,
    /// core-api's OWN gate report (never the runner's).
    #[serde(default)]
    pub gate: Option<serde_json::Value>,
    pub expires_at: String,
    pub created_at: String,
    #[serde(default)]
    pub requested_by: Option<String>,
    /// Scan ideas only: the session scanned and the scanner's ranking.
    /// Ranking is a funnel, not a forecast (idea-scout's own note).
    #[serde(default)]
    pub scan_date: Option<String>,
    #[serde(default)]
    pub rank_score: Option<String>,
    #[serde(default)]
    pub rank_facts: Option<serde_json::Value>,
    #[serde(default)]
    pub loaded_at: Option<String>,
    #[serde(default)]
    pub submitted_at: Option<String>,
    #[serde(default)]
    pub decided_at: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct IdeaList {
    pub ideas: Vec<IdeaView>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct IdeaBudget {
    pub spent_usd: String,
    pub cap_usd: String,
    pub remaining_usd: String,
    pub adhoc_today: i64,
    pub adhoc_max: i64,
}

/// The context facts core-api stored for an idea. The raw payload (third-
/// party news text) is deliberately not served.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct IdeaContextView {
    pub gathered_at: String,
    pub as_of_session: String,
    #[serde(default)]
    pub reference_px: Option<String>,
    #[serde(default)]
    pub shortable: Option<bool>,
    #[serde(default)]
    pub atr14: Option<String>,
    #[serde(default)]
    pub earnings_in_days: Option<i64>,
    /// Trading days since a report already out, when idea-scout found one.
    #[serde(default)]
    pub earnings_reported_days_ago: Option<i64>,
    /// That report's figures, surprise and the vendor's sentiment counts
    /// since (`ideas::last_earnings` reads it).
    #[serde(default)]
    pub last_earnings: Option<serde_json::Value>,
    #[serde(default)]
    pub source_status: serde_json::Value,
    /// What idea-scout gathered for the agents: signals, snapshot, daily bars
    /// and news (`crate::ideas::market` reads it). Absent from a core-api
    /// that predates it.
    #[serde(default)]
    pub market: Option<IdeaMarketView>,
}

/// The context's market view, each part as idea-scout stored it (or null).
/// Kept as JSON: `crate::ideas::market` reads it field by field and leaves
/// out what it cannot read.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
pub struct IdeaMarketView {
    #[serde(default)]
    pub signals: serde_json::Value,
    #[serde(default)]
    pub snapshot: serde_json::Value,
    #[serde(default)]
    pub daily_bars: serde_json::Value,
    #[serde(default)]
    pub news: serde_json::Value,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct IdeaRunView {
    pub run_id: i64,
    pub started_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    pub cost_usd: String,
    #[serde(default)]
    pub tokens_in: Option<i64>,
    #[serde(default)]
    pub tokens_out: Option<i64>,
    #[serde(default)]
    pub models: Option<serde_json::Value>,
    /// Each committee step's output. MODEL OUTPUT: text nodes only.
    #[serde(default)]
    pub transcript: Option<serde_json::Value>,
    /// agent-runner's advisory gate, shown only beside core-api's verdict
    /// when the two differ; never shown as the verdict.
    #[serde(default)]
    pub runner_gate: Option<serde_json::Value>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct IdeaDetail {
    pub idea: IdeaView,
    #[serde(default)]
    pub context: Option<IdeaContextView>,
    #[serde(default)]
    pub runs: Vec<IdeaRunView>,
}

/// The latest recorded daily scan, and how its ideas stand by stored status.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct ScanSummary {
    pub session_date: String,
    pub started_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub universe: Option<i64>,
    #[serde(default)]
    pub ranked: Option<i64>,
    #[serde(default)]
    pub inserted: i64,
    #[serde(default)]
    pub ideas: std::collections::BTreeMap<String, i64>,
    /// Why candidates dropped, and which sources the scan failed open on
    /// (`contracts::idea_ops::{drop_reason, degraded}`). Lenient: one odd
    /// value must not fail the whole summary.
    #[serde(default)]
    pub dropped: serde_json::Value,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct LatestScan {
    #[serde(default)]
    pub scan: Option<ScanSummary>,
}

#[server]
pub async fn idea_latest_scan() -> Result<LatestScan, ServerFnError> {
    forward_get_json(
        "/ideas/scans/latest",
        "/ideas/scans/latest",
        "latest scan",
        None,
    )
    .await
}

/// The committee worker's own report (UI gap #74), through core-api. An
/// `Err` is "unknown", never idle or stopped.
#[server]
pub async fn idea_worker() -> Result<contracts::idea_ops::IdeaWorkerReport, ServerFnError> {
    forward_get_json("/ideas/worker", "/ideas/worker", "idea worker status", None).await
}

/// The scanner's own report (UI gap #75): its schedule, today, last attempt.
#[server]
pub async fn idea_scout() -> Result<contracts::idea_ops::ScoutReport, ServerFnError> {
    forward_get_json("/ideas/scout", "/ideas/scout", "idea scout status", None).await
}

/// core-api's path for the daily idea scan setting (DECISIONS 26). Fixed:
/// nothing a caller sends is spliced into it (#118).
#[cfg(feature = "server")]
const IDEA_SCAN_SETTING_PATH: &str = "/settings/idea_daily_scan";

/// The daily idea scan's admin setting (DECISIONS 26): on, or paused by whom
/// and when. core-api's stored value, which the scout applies on its next
/// tick; any signed-in session may read it. An `Err` is unknown, never on.
#[server]
pub async fn idea_scan_setting() -> Result<contracts::admin_settings::SettingView, ServerFnError> {
    forward_get_json(
        IDEA_SCAN_SETTING_PATH,
        IDEA_SCAN_SETTING_PATH,
        "daily idea scan setting",
        None,
    )
    .await
}

/// Pause (`paused`) or resume the daily idea scan: `POST
/// /settings/idea_daily_scan` with `{"value": "paused"}` or `{"value": "on"}`.
///
/// **Admin-only at core-api, and that gate is the real one**, as for
/// [`activate_version`]: this proxy forwards the session cookie and CSRF
/// token and adds no authority. The path is fixed and the value is one of
/// the contract's constants, never text the caller sends.
#[server]
pub async fn set_idea_scan(
    paused: bool,
    csrf_token: Option<String>,
) -> Result<ActivationOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("set_idea_scan")?;
    let body = contracts::admin_settings::SetSetting {
        value: idea_scan_value(paused).to_string(),
    };
    post_for_outcome(
        IDEA_SCAN_SETTING_PATH,
        IDEA_SCAN_SETTING_PATH,
        &body,
        csrf_token,
    )
    .await
}

/// The setting's value for a pause (`true`) or a resume.
#[cfg(feature = "server")]
fn idea_scan_value(paused: bool) -> &'static str {
    use contracts::admin_settings::idea_daily_scan;
    if paused {
        idea_daily_scan::PAUSED
    } else {
        idea_daily_scan::ON
    }
}

/// Committee runs across every idea (UI gap #76) over `days` New York days,
/// today included. Only the windows the screen offers reach core-api.
#[server]
pub async fn idea_runs(days: u32) -> Result<contracts::idea_ops::IdeaRunsPage, ServerFnError> {
    let days = if crate::components::idea_runs::RUN_WINDOWS.contains(&days) {
        days
    } else {
        7
    };
    forward_get_json(
        &format!("/ideas/runs?days={days}&limit=100"),
        "/ideas/runs",
        "committee runs",
        None,
    )
    .await
}

/// The most recent ideas, every status. The screen splits them into tabs.
#[server]
pub async fn ideas() -> Result<IdeaList, ServerFnError> {
    forward_get_json("/ideas?limit=200", "/ideas", "ideas", None).await
}

#[server]
pub async fn idea_budget() -> Result<IdeaBudget, ServerFnError> {
    forward_get_json("/ideas/budget", "/ideas/budget", "idea budget", None).await
}

/// One idea with its context facts and runs. A malformed id never reaches
/// core-api: it is refused here, so no input can reshape the path (#118).
#[server]
pub async fn idea(id: String) -> Result<IdeaDetail, ServerFnError> {
    let id = id.trim();
    if !crate::ideas::is_idea_id(id) {
        return Err(ServerFnError::new("no such idea"));
    }
    forward_get_json(
        &format!("/ideas/{id}"),
        "/ideas/{id}",
        "idea",
        Some("no such idea"),
    )
    .await
}

/// What an operator action on an idea did.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub enum IdeaActionOutcome {
    /// Done. `id` is the idea it applies to (for Analyze, possibly an idea
    /// that already existed for the symbol).
    Ok { id: String, existing: bool },
    /// core-api answered and said no.
    Refused { status: u16, message: String },
    /// The request may or may not have arrived. Re-read before retrying.
    Unreachable,
}

/// Ask for an analysis of `symbol`. Same-origin checked and CSRF-carrying
/// like every mutating call; core-api is the real gate (human sessions only).
#[server]
pub async fn analyze_idea(
    symbol: String,
    allow_held: bool,
    csrf_token: Option<String>,
) -> Result<IdeaActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("analyze_idea")?;
    let Some(symbol) = crate::ideas::normalize_symbol(&symbol) else {
        return Ok(IdeaActionOutcome::Refused {
            status: 422,
            message: "Not a US stock or ETF symbol.".to_string(),
        });
    };
    let body = serde_json::json!({ "symbol": symbol, "allow_held": allow_held });
    post_idea_action("/ideas/analyze", &body, csrf_token).await
}

#[server]
pub async fn dismiss_idea(
    id: String,
    csrf_token: Option<String>,
) -> Result<IdeaActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("dismiss_idea")?;
    let id = id.trim().to_string();
    if !crate::ideas::is_idea_id(&id) {
        return Err(ServerFnError::new("no such idea"));
    }
    post_idea_action(
        &format!("/ideas/{id}/dismiss"),
        &serde_json::json!({}),
        csrf_token,
    )
    .await
}

/// Audit only (B9): the operator loaded this idea into the order ticket.
/// core-api moves it analyzed -> loaded; it changes nothing about any order.
#[server]
pub async fn mark_idea_loaded(
    id: String,
    csrf_token: Option<String>,
) -> Result<IdeaActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("mark_idea_loaded")?;
    let id = id.trim().to_string();
    if !crate::ideas::is_idea_id(&id) {
        return Err(ServerFnError::new("no such idea"));
    }
    post_idea_action(
        &format!("/ideas/{id}/loaded"),
        &serde_json::json!({}),
        csrf_token,
    )
    .await
}

#[cfg(feature = "server")]
async fn post_idea_action(
    path: &str,
    body: &serde_json::Value,
    csrf_token: Option<String>,
) -> Result<IdeaActionOutcome, ServerFnError> {
    let resp = match crate::server::proxy::forward_post_json_csrf(
        path,
        body,
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/ideas/action",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(IdeaActionOutcome::Unreachable);
        }
    };
    let status = resp.status().as_u16();
    let ok = resp.status().is_success();
    let v: serde_json::Value = resp
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    if ok {
        let id = v
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or_default()
            .to_string();
        let existing = v.get("existing").and_then(|e| e.as_bool()).unwrap_or(false);
        return Ok(IdeaActionOutcome::Ok { id, existing });
    }
    let message = v
        .get("error")
        .and_then(|e| e.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| "core-api refused the request".to_string());
    Ok(IdeaActionOutcome::Refused { status, message })
}

// ---------- Strategy briefs (DECISIONS 22) ----------
//
// An admin asks for a strategy; agent-runner's brief worker authors it; the
// verdict shown is core-api's own promotion record. Reads are any session's.
// Create and cancel are admin-only at core-api, and that gate is the real
// one: these proxies add no authority.

/// The newest briefs, every status.
#[server]
pub async fn briefs() -> Result<contracts::brief_ops::BriefList, ServerFnError> {
    forward_get_json("/briefs?status=all&limit=50", "/briefs", "briefs", None).await
}

/// One brief with its runs and the agents' turns. A malformed id never
/// reaches core-api (#118).
#[server]
pub async fn brief(id: String) -> Result<contracts::brief_ops::BriefDetail, ServerFnError> {
    let id = id.trim();
    if !contracts::brief_ops::is_brief_id(id) {
        return Err(ServerFnError::new("no such brief"));
    }
    forward_get_json(
        &format!("/briefs/{id}"),
        "/briefs/{id}",
        "brief",
        Some("no such brief"),
    )
    .await
}

#[server]
pub async fn brief_budget() -> Result<contracts::brief_ops::BriefBudget, ServerFnError> {
    forward_get_json("/briefs/budget", "/briefs/budget", "brief budget", None).await
}

/// The brief worker's own report, through core-api. An `Err` is "unknown",
/// never idle or stopped.
#[server]
pub async fn brief_worker() -> Result<contracts::brief_ops::BriefWorkerReport, ServerFnError> {
    forward_get_json(
        "/briefs/worker",
        "/briefs/worker",
        "brief worker status",
        None,
    )
    .await
}

/// One search of the stock universe and the registry, for the brief form's
/// picker (#259). A refused query and an unreachable list are different
/// answers: an outage must never read as "no such stock".
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub enum UniverseSearchOutcome {
    Hits(contracts::followed::UniverseSearch),
    /// The query was refused, with the words to show.
    BadQuery(String),
    /// core-api, or its stock list, could not answer.
    Unavailable,
}

/// `GET /universe/search` for `q`, at most `factory::universe::SHOWN` hits.
/// A query core-api would refuse is answered here without a call.
#[server]
pub async fn universe_search(q: String) -> Result<UniverseSearchOutcome, ServerFnError> {
    use crate::factory::universe;
    let Some(q) = universe::search_query(&q) else {
        return Ok(UniverseSearchOutcome::BadQuery(format!(
            "Search for 1 to {} letters, digits, dots or dashes.",
            universe::QUERY_MAX_CHARS
        )));
    };
    // `q` is allow-listed to [A-Z0-9.-], so it needs no URL encoding.
    let path = format!("/universe/search?q={q}&limit={}", universe::SHOWN);
    let resp = match crate::server::proxy::forward_get(&path).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/universe/search",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(UniverseSearchOutcome::Unavailable);
        }
    };
    let status = resp.status();
    if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
        #[derive(Deserialize)]
        struct Refusal {
            message: String,
        }
        let message = resp
            .json::<Refusal>()
            .await
            .map(|r| r.message)
            .unwrap_or_else(|_| "That search was refused.".into());
        return Ok(UniverseSearchOutcome::BadQuery(message));
    }
    if !status.is_success() {
        return Ok(UniverseSearchOutcome::Unavailable);
    }
    match resp.json::<contracts::followed::UniverseSearch>().await {
        Ok(s) => Ok(UniverseSearchOutcome::Hits(s)),
        Err(e) => {
            tracing::warn!(
                path = "/universe/search",
                kind = safe_error_kind(&e),
                "failed to parse core-api response"
            );
            Ok(UniverseSearchOutcome::Unavailable)
        }
    }
}

/// What a create or cancel did.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub enum BriefActionOutcome {
    /// Done. `existing`: an open brief for the same request was returned.
    Ok {
        id: String,
        strategy_id: String,
        existing: bool,
        /// Why the brief is long-only, when core-api says (a create).
        /// `not_shortable`: shorts were asked for and the broker will not
        /// short this equity (BACKLOG `SB-2`).
        long_only_reason: Option<String>,
    },
    /// core-api (or the precheck here) said no. `code` is its refusal code.
    Refused {
        status: u16,
        code: String,
        message: String,
    },
    /// The request may or may not have arrived. Re-read before retrying.
    Unreachable,
}

/// Ask for a strategy. The same pure check core-api runs refuses a bad
/// brief here first, with the same code and words; core-api runs it again
/// with its own limits and decides.
#[server]
pub async fn create_brief(
    instrument_id: String,
    objective: String,
    long_only: bool,
    strategy_id: Option<String>,
    csrf_token: Option<String>,
) -> Result<BriefActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("create_brief")?;
    let req = contracts::brief_ops::NewBrief {
        instrument_id,
        objective,
        long_only: Some(long_only),
        strategy_id: strategy_id.filter(|s| !s.trim().is_empty()),
    };
    let registry = contracts::registry::Registry::load_default()
        .map_err(|_| ServerFnError::new("instrument registry unavailable"))?;
    // Wide limits: core-api holds the real ones (BRIEF_OBJECTIVE_*_CHARS).
    let wide = contracts::brief_ops::BriefLimits {
        objective_min_chars: 1,
        objective_max_chars: 4000,
    };
    if let Err(r) = contracts::brief_ops::check_new_brief(&registry, &req, &wide) {
        return Ok(BriefActionOutcome::Refused {
            status: 422,
            code: r.code.to_string(),
            message: r.message,
        });
    }
    let body = serde_json::to_value(&req).map_err(|_| ServerFnError::new("bad brief"))?;
    post_brief_action("/briefs", &body, csrf_token).await
}

/// Cancel a queued brief. One being authored finishes within its run cap.
#[server]
pub async fn cancel_brief(
    id: String,
    csrf_token: Option<String>,
) -> Result<BriefActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("cancel_brief")?;
    let id = id.trim().to_string();
    if !contracts::brief_ops::is_brief_id(&id) {
        return Err(ServerFnError::new("no such brief"));
    }
    post_brief_action(
        &format!("/briefs/{id}/cancel"),
        &serde_json::json!({}),
        csrf_token,
    )
    .await
}

#[cfg(feature = "server")]
async fn post_brief_action(
    path: &str,
    body: &serde_json::Value,
    csrf_token: Option<String>,
) -> Result<BriefActionOutcome, ServerFnError> {
    let resp = match crate::server::proxy::forward_post_json_csrf(
        path,
        body,
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                path = "/briefs/action",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(BriefActionOutcome::Unreachable);
        }
    };
    let status = resp.status().as_u16();
    let ok = resp.status().is_success();
    let v: serde_json::Value = resp
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    if ok {
        // A create answers {id, strategy_id, existing}; a cancel answers the
        // brief itself.
        let brief = v.get("brief").unwrap_or(&v);
        let field = |k: &str| {
            brief
                .get(k)
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string()
        };
        return Ok(BriefActionOutcome::Ok {
            id: field("id"),
            strategy_id: field("strategy_id"),
            existing: v.get("existing").and_then(|e| e.as_bool()).unwrap_or(false),
            long_only_reason: brief
                .get("long_only")
                .and_then(|l| l.as_bool())
                .filter(|l| *l)
                .and_then(|_| text("long_only_reason")),
        });
    }
    Ok(BriefActionOutcome::Refused {
        status,
        code: text("error").unwrap_or_default(),
        message: text("message")
            .or_else(|| text("error"))
            .unwrap_or_else(|| "core-api refused the request".to_string()),
    })
}

// ---------- Net worth (bank-sync via core-api `/banking/*`) ----------
//
// Read-only bank balances (DECISIONS 18). web-ui never talks to Plaid or to
// bank-sync: every call goes to core-api, which admits human sessions only
// and forwards. Money stays decimal strings here; only the history chart
// parses them, at its own drawing boundary.

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BankItemView {
    pub item_id: String,
    pub institution_id: Option<String>,
    pub institution_name: Option<String>,
    pub created_at: String,
    pub last_synced_at: Option<String>,
    pub last_error_code: Option<String>,
    pub last_error_message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BankAccountView {
    pub account_id: String,
    pub item_id: String,
    pub name: String,
    pub official_name: Option<String>,
    pub mask: Option<String>,
    pub plaid_type: String,
    pub subtype: Option<String>,
    pub asset_class: String,
    pub current: Option<String>,
    pub available: Option<String>,
    pub credit_limit: Option<String>,
    pub currency: Option<String>,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BankTotals {
    pub assets: String,
    pub liabilities: String,
    pub net_worth: String,
    #[serde(default)]
    pub by_class: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub excluded: std::collections::BTreeMap<String, u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BankSummary {
    pub items: Vec<BankItemView>,
    pub accounts: Vec<BankAccountView>,
    pub totals: BankTotals,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BankSnapshot {
    pub day: String,
    pub assets: String,
    pub liabilities: String,
    pub net_worth: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BankHistory {
    pub snapshots: Vec<BankSnapshot>,
}

/// The answer to a banking action. `Unreachable` means the request may or
/// may not have arrived, which is different from a refusal.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum BankActionOutcome {
    Ok { body: String },
    Refused { status: u16, message: String },
    Unreachable,
}

#[server]
pub async fn bank_summary() -> Result<BankSummary, ServerFnError> {
    forward_get_json("/banking/summary", "/banking/summary", "net worth", None).await
}

#[server]
pub async fn bank_history(days: u32) -> Result<BankHistory, ServerFnError> {
    let days = days.clamp(1, 3650);
    forward_get_json(
        &format!("/banking/history?days={days}"),
        "/banking/history",
        "net worth history",
        None,
    )
    .await
}

#[server]
pub async fn bank_link_token(
    csrf_token: Option<String>,
) -> Result<BankActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("bank_link_token")?;
    post_bank_action("/banking/link-token", &serde_json::json!({}), csrf_token).await
}

#[server]
pub async fn bank_link(
    public_token: String,
    institution_id: Option<String>,
    institution_name: Option<String>,
    csrf_token: Option<String>,
) -> Result<BankActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("bank_link")?;
    let body = serde_json::json!({
        "public_token": public_token,
        "institution_id": institution_id,
        "institution_name": institution_name,
    });
    post_bank_action("/banking/items", &body, csrf_token).await
}

#[server]
pub async fn bank_remove(
    item_id: String,
    csrf_token: Option<String>,
) -> Result<BankActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("bank_remove")?;
    let id = item_id.trim();
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ServerFnError::new("no such bank"));
    }
    post_bank_action(
        &format!("/banking/items/{id}/remove"),
        &serde_json::json!({}),
        csrf_token,
    )
    .await
}

#[server]
pub async fn bank_sync_now(csrf_token: Option<String>) -> Result<BankActionOutcome, ServerFnError> {
    crate::server::origin::require_same_origin("bank_sync_now")?;
    post_bank_action("/banking/sync", &serde_json::json!({}), csrf_token).await
}

#[cfg(feature = "server")]
async fn post_bank_action(
    path: &str,
    body: &serde_json::Value,
    csrf_token: Option<String>,
) -> Result<BankActionOutcome, ServerFnError> {
    let resp = match crate::server::proxy::forward_post_json_csrf(
        path,
        body,
        csrf_header_value(csrf_token.as_deref()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            // Never logs the body: it can carry a Plaid public token.
            tracing::warn!(
                path = "/banking/action",
                kind = safe_error_kind(&e),
                "core-api proxy request failed"
            );
            return Ok(BankActionOutcome::Unreachable);
        }
    };
    let status = resp.status().as_u16();
    let ok = resp.status().is_success();
    let text = resp.text().await.unwrap_or_default();
    if ok {
        return Ok(BankActionOutcome::Ok { body: text });
    }
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    let message = v
        .get("message")
        .or_else(|| v.get("error"))
        .and_then(|e| e.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| "the server refused the request".to_string());
    Ok(BankActionOutcome::Refused { status, message })
}

#[cfg(test)]
mod rejection_tests {
    use super::core_api_url_test_pin::UnroutableCoreApi;
    use super::*;

    /// Shaped exactly like core-api's serialization, nulls included.
    #[test]
    fn a_rejection_list_decodes_with_nulls() {
        let list: RiskRejectionList = serde_json::from_str(
            r#"{"total":3,"rejections":[{"id":9,"client_order_id":"capy-1",
              "instrument_id":"BTC-USD.X","side":"buy","order_type":"market",
              "qty":null,"notional":"25.00","limit_price":null,"stop_price":null,
              "strategy_id":null,"strategy_version":null,
              "violations":[{"code":"stale_quote","message":"quote is 9s old"}],
              "ts_ns":42}]}"#,
        )
        .unwrap();
        assert_eq!(list.total, 3);
        let r = &list.rejections[0];
        assert_eq!(r.notional.as_deref(), Some("25.00"));
        assert_eq!(r.strategy_id, None);
        assert_eq!(r.violations[0].code, "stale_quote");
    }

    /// A strategy id that could smuggle query parameters is refused before
    /// any request is made.
    #[tokio::test]
    async fn a_malformed_strategy_id_never_reaches_core_api() {
        let _pin = UnroutableCoreApi::pin();
        for bad in ["a&limit=9999", "", "   ", "a b"] {
            let err = order_rejections(Some(bad.to_string()), 100)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("invalid strategy id"), "{bad:?}: {err}");
        }
    }
}

#[cfg(test)]
mod attribution_tests {
    use super::core_api_url_test_pin::UnroutableCoreApi;
    use super::*;

    /// An older core-api sends no attribution: that decodes as none.
    #[test]
    fn an_order_view_without_attribution_decodes() {
        let v: OrderView = serde_json::from_str(
            r#"{"order_id":"o","broker_order_id":"b","instrument_id":"AAPL.US","side":"BUY",
               "status":"NEW","origin":"MANUAL","qty":"1","filled_qty":"0","avg_fill_px":null,
               "limit_px":null,"reason":"","ts_ns":1}"#,
        )
        .unwrap();
        assert_eq!(
            (v.strategy_id, v.strategy_version, v.idea_id),
            (None, None, None)
        );
    }

    #[test]
    fn idea_attempts_decode_with_and_without_a_broker_order() {
        let list: Vec<IdeaOrderAttempt> = serde_json::from_str(
            r#"[{"client_order_id":"capy-r","submission_status":"rejected","ts_submitted_ns":5,
                 "side":"BUY","instrument_id":"NVDA.US","order":null,"protective_legs":[]}]"#,
        )
        .unwrap();
        assert_eq!(list[0].order, None);
        assert!(list[0].protective_legs.is_empty());
    }

    #[tokio::test]
    async fn a_malformed_idea_id_never_reaches_core_api() {
        let _pin = UnroutableCoreApi::pin();
        for bad in ["idea_../../orders", "", "idea_zz", "x"] {
            let err = idea_orders(bad.to_string()).await.unwrap_err().to_string();
            assert!(err.contains("no such idea"), "{bad:?}: {err}");
        }
    }
}

// ---------------------------------------------------------------------------
// The index watch (DECISIONS 44): read-only. core-api holds the board, the
// events and the news; nothing on `/watch` changes the account or an order.

/// `GET /watch/board`: the board and the watch's heartbeat, both absent on a
/// host where the watch has never run.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchBoardView {
    #[serde(default)]
    pub board: Option<contracts::watch::WatchBoard>,
    #[serde(default)]
    pub heartbeat: Option<contracts::watch::WatchHeartbeat>,
    #[serde(default)]
    pub updated_at_ns: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchEventsView {
    pub events: Vec<contracts::watch::WatchEvent>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchNewsView {
    pub items: Vec<contracts::watch::WatchNews>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchBudgetView {
    pub budget: contracts::watch::TriageBudget,
    #[serde(default)]
    pub triage_enabled: bool,
}

/// A symbol filter is a vendor ticker or nothing: never anything that could
/// change the path it is put into.
pub fn watch_symbol_param(symbol: &Option<String>) -> String {
    match symbol.as_deref() {
        Some(s)
            if !s.is_empty()
                && s.len() <= 16
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') =>
        {
            format!("&symbol={s}")
        }
        _ => String::new(),
    }
}

#[server]
pub async fn watch_board() -> Result<WatchBoardView, ServerFnError> {
    forward_get_json("/watch/board", "/watch/board", "index watch board", None).await
}

#[server]
pub async fn watch_events(symbol: Option<String>) -> Result<WatchEventsView, ServerFnError> {
    forward_get_json(
        &format!("/watch/events?limit=100{}", watch_symbol_param(&symbol)),
        "/watch/events",
        "index watch events",
        None,
    )
    .await
}

#[server]
pub async fn watch_news(symbol: Option<String>) -> Result<WatchNewsView, ServerFnError> {
    forward_get_json(
        &format!("/watch/news?limit=100{}", watch_symbol_param(&symbol)),
        "/watch/news",
        "index watch news",
        None,
    )
    .await
}

#[server]
pub async fn watch_budget() -> Result<WatchBudgetView, ServerFnError> {
    forward_get_json("/watch/budget", "/watch/budget", "index watch budget", None).await
}

// The desk on the watch (DECISIONS 45): read-only.

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchScoresView {
    #[serde(default)]
    pub scores: Option<contracts::watch::DeskScores>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchRecommendationsView {
    pub recommendations: Vec<contracts::watch::Recommendation>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchRecordView {
    pub record: Vec<contracts::watch::RecordRow>,
    /// Absent from a core-api older than the per-version record.
    #[serde(default)]
    pub versions: Vec<contracts::watch::RecordVersion>,
    #[serde(default)]
    pub agents: Vec<contracts::watch::RecordAgent>,
}

#[server]
pub async fn watch_scores() -> Result<WatchScoresView, ServerFnError> {
    forward_get_json(
        "/watch/scores/latest",
        "/watch/scores/latest",
        "desk scores",
        None,
    )
    .await
}

#[server]
pub async fn watch_recommendations() -> Result<WatchRecommendationsView, ServerFnError> {
    forward_get_json(
        "/watch/recommendations?limit=30",
        "/watch/recommendations",
        "desk recommendations",
        None,
    )
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchSweepsView {
    pub sweeps: Vec<contracts::watch::Sweep>,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchMorningView {
    pub briefs: Vec<contracts::watch::MorningBrief>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub hour_pt: u32,
}

#[server]
pub async fn watch_morning() -> Result<WatchMorningView, ServerFnError> {
    forward_get_json(
        "/watch/morning?limit=7",
        "/watch/morning",
        "daily brief",
        None,
    )
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchEarningsView {
    #[serde(default)]
    pub earnings: Option<serde_json::Value>,
}

#[server]
pub async fn watch_earnings() -> Result<WatchEarningsView, ServerFnError> {
    forward_get_json("/watch/earnings", "/watch/earnings", "earnings", None).await
}

/// One stock's stored earnings reports, newest first (`/watch/:symbol`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchSymbolEarningsView {
    #[serde(default)]
    pub rows: Vec<contracts::watch::WatchEarnings>,
    /// EPS by fiscal quarter (Finnhub `/stock/earnings`), newest first.
    #[serde(default)]
    pub surprises: Vec<contracts::watch::WatchEpsSurprise>,
}

#[server]
pub async fn watch_symbol_earnings(
    symbol: String,
) -> Result<WatchSymbolEarningsView, ServerFnError> {
    let param = watch_symbol_param(&Some(symbol));
    if param.is_empty() {
        return Err(ServerFnError::new("not a symbol"));
    }
    forward_get_json(
        &format!("/watch/earnings?{}", &param[1..]),
        "/watch/earnings",
        "earnings",
        None,
    )
    .await
}

/// Every stored fundamentals row (without Finnhub's raw object).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchFundamentalsView {
    #[serde(default)]
    pub rows: Vec<contracts::watch::WatchFundamentals>,
}

#[server]
pub async fn watch_fundamentals() -> Result<WatchFundamentalsView, ServerFnError> {
    forward_get_json(
        "/watch/fundamentals",
        "/watch/fundamentals",
        "fundamentals",
        None,
    )
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WatchFlowsView {
    pub flows: Vec<serde_json::Value>,
}

#[server]
pub async fn watch_flows() -> Result<WatchFlowsView, ServerFnError> {
    forward_get_json("/watch/flows", "/watch/flows", "fund flows", None).await
}

/// The index's stocks' prints today (W8), from feed-handlers through
/// core-api. Display only.
#[server]
pub async fn watch_prints() -> Result<contracts::watch::PrintsReport, ServerFnError> {
    forward_get_json(
        "/watch/prints",
        "/watch/prints",
        "off-exchange prints",
        None,
    )
    .await
}

#[server]
pub async fn watch_sweeps() -> Result<WatchSweepsView, ServerFnError> {
    forward_get_json(
        "/watch/sweeps?limit=10",
        "/watch/sweeps",
        "desk sweeps",
        None,
    )
    .await
}

#[server]
pub async fn watch_record() -> Result<WatchRecordView, ServerFnError> {
    forward_get_json(
        "/watch/recommendations/record",
        "/watch/recommendations/record",
        "recommendation record",
        None,
    )
    .await
}

#[cfg(all(test, feature = "server"))]
mod watch_chart_tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn bar(ts_ns: i64, h: &str, l: &str, c: &str, v: &str) -> spec_engine::Bar {
        let d = |s: &str| Decimal::from_str(s).unwrap();
        spec_engine::Bar {
            open: d(c),
            high: d(h),
            low: d(l),
            close: d(c),
            volume: d(v),
            ts_ns,
        }
    }

    #[test]
    fn the_latest_session_with_vwap_from_the_open_and_the_last_regular_close() {
        let bars = vec![
            // Monday 2026-11-30 15:59 ET, the last regular bar.
            bar(1_796_072_340_000_000_000, "50.5", "49.5", "50", "100"),
            // Monday 16:05 ET, after-hours: not the previous close.
            bar(1_796_072_700_000_000_000, "51", "50", "50.8", "10"),
            // Tuesday 08:00 ET, pre-market: charted, outside the VWAP.
            bar(1_796_130_000_000_000_000, "52", "51", "51.5", "999"),
            // Tuesday 09:30 and 09:31 ET: typical prices 10 and 13.
            bar(1_796_135_400_000_000_000, "11", "9", "10", "100"),
            bar(1_796_135_460_000_000_000, "14", "12", "13", "300"),
        ];
        let v = build_watch_chart("SOXL.US", &bars);
        assert_eq!(v.session.as_deref(), Some("2026-12-01"));
        assert_eq!(v.bars.len(), 3, "Tuesday's bars, pre-market included");
        assert_eq!(v.vwap.len(), 2, "regular hours only");
        assert_eq!(v.vwap[0].vwap, "10");
        assert_eq!(v.vwap[1].vwap, "12.25");
        assert_eq!(v.vwap[1].ts_ns, 1_796_135_460_000_000_000);
        assert_eq!(v.prev_close.as_deref(), Some("50"));
    }

    #[test]
    fn a_night_session_bar_joins_the_session_it_trades_into() {
        let bars = vec![
            // Monday 2026-11-30 15:59 ET, the last regular bar.
            bar(1_796_072_340_000_000_000, "50.5", "49.5", "50", "100"),
            // Monday 21:30 ET, the night session: Tuesday's.
            bar(1_796_092_200_000_000_000, "50", "49", "49.5", "5"),
            // Tuesday 09:30 ET.
            bar(1_796_135_400_000_000_000, "11", "9", "10", "100"),
        ];
        let v = build_watch_chart("SOXL.US", &bars);
        assert_eq!(v.session.as_deref(), Some("2026-12-01"));
        assert_eq!(v.bars.len(), 2, "the night bar and the open");
        assert_eq!(v.prev_close.as_deref(), Some("50"));
        // Before Tuesday's open, the night bar alone is Tuesday's chart.
        let v = build_watch_chart("SOXL.US", &bars[..2]);
        assert_eq!(v.session.as_deref(), Some("2026-12-01"));
        assert_eq!(v.prev_close.as_deref(), Some("50"));
    }

    #[test]
    fn no_bars_is_an_empty_chart_not_an_error() {
        let v = build_watch_chart("SOXX.US", &[]);
        assert_eq!(v.session, None);
        assert!(v.bars.is_empty() && v.vwap.is_empty() && v.prev_close.is_none());
    }

    #[test]
    fn before_the_open_there_is_no_vwap_yet() {
        let bars = vec![bar(1_796_130_000_000_000_000, "52", "51", "51.5", "999")];
        let v = build_watch_chart("SOXX.US", &bars);
        assert_eq!(v.bars.len(), 1);
        assert!(v.vwap.is_empty());
        assert_eq!(v.prev_close, None);
    }
}
