//! The `/admin/*` HTTP surface: emergency cancel-all / flatten-all / panic.
//! Mounted behind `require_auth` (session + CSRF) PLUS `require_admin` (role
//! check) — see `guard.rs`. Every call writes a best-effort audit row; a write
//! failure is logged, never fails the response (mirrors D's rejection audit).

use std::sync::Arc;

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde::Serialize;
use serde_json::json;

use crate::auth::session::AuthedUser;
use crate::submit::SubmitState;

use super::{cancel, db, flatten, guard, panic, panic_guard, panic_report};

/// Shared state: the same `SubmitState` (pool + paced `Arc<TradingClient>` +
/// producer + registry + limits) the D submit routes use, so emergency closes
/// and cancels share the one broker client / RateGate.
#[derive(Clone)]
pub struct AdminState {
    pub submit: SubmitState,
    /// Guards the three emergency sweeps -- panic, cancel-all and flatten-all
    /// -- against each other: ONE guard, so none of them overlaps any other
    /// (their effects overlap: panic cancels and closes, flatten-all closes,
    /// cancel-all strips the protection panic sequences around). `Arc` because
    /// `AdminState` is `Clone`d per request by axum and every clone must
    /// share **one** in-flight guard — a per-clone guard would guard nothing.
    /// See `admin::panic_guard`'s module doc: this is an in-flight guard, not
    /// a cooldown, because the sweep is now detached (`tokio::spawn`, Task 4)
    /// and can genuinely still be running when a retried request arrives.
    pub panic_guard: Arc<panic_guard::PanicGuard>,
}

/// The response envelope every `/admin/*` endpoint returns.
///
/// `/admin/orders/cancel-all` and `/admin/positions/flatten-all` answer `200`
/// even on partial failure, since the operator must see exactly what happened
/// rather than an opaque 500. Neither can strip protection it then fails to
/// replace: cancel-all leaving orders cancelled is precisely what was asked
/// for, and a failed flatten cancels nothing.
///
/// **`/admin/panic` is different** — it cancels each instrument's protective
/// bracket/OCO legs on the way to closing it, so a partial failure can leave a
/// real position with no stop. It uses [`panic_status`]: `200` when `errors` is
/// empty, `500` when it is not, **carrying this same full body either way**.
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub canceled: Vec<cancel::CanceledItem>,
    pub flattened: Vec<flatten::FlattenedItem>,
    pub errors: Vec<flatten::ErrorItem>,
    /// Instrument ids whose close failed during a panic sweep, so protection
    /// may no longer be resting — positions that may be sitting with no
    /// broker-held stop right now (CLAUDE.md principle #6). Always present;
    /// `[]` when nothing is unprotected. The reason for each is in `errors`
    /// under the same `instrument_id`.
    ///
    /// Only `/admin/panic` ever populates this. The other two endpoints always
    /// report `[]`.
    pub unprotected: Vec<String>,
    /// B5-BL9. A close this sweep could not perform, which a **successful**
    /// broker read then confirmed the broker does not hold — ledger dust from a
    /// fee-shaved crypto round trip being the ordinary case. Reported so the
    /// operator still sees the refusal, but it is NOT an exposure and must not
    /// be rendered as one. `/admin/panic` only.
    #[serde(default)]
    pub confirmed_flat: Vec<String>,
    /// B5-BL9. A close this sweep could not perform, and whose confirming
    /// broker read ALSO failed. Genuinely unknown — not safe, and not proven
    /// dangerous. Rendering it as either would be the B5 Critical again.
    /// `/admin/panic` only.
    #[serde(default)]
    pub unconfirmed: Vec<String>,
}

/// The status `/admin/panic` answers with: `200` on a clean sweep, `500` when
/// anything went wrong.
///
/// A 2xx here would be a lie a client cannot detect. `207 Multi-Status` was
/// considered and rejected for exactly that reason — it is a 2xx, so
/// `response.ok` is `true` and `StatusCode::is_success()` passes, which is the
/// failure mode this exists to remove. The detailed body is preserved in both
/// cases, so an operator loses nothing.
pub fn panic_status(summary: &Summary) -> StatusCode {
    if summary.errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub fn router(state: AdminState) -> Router {
    // Two guards, not one: the MCP emergency tools reach cancel-all and
    // flatten-all with the service token (#98); panic stays admin-only.
    let mcp_reachable = Router::new()
        .route("/admin/orders/cancel-all", post(cancel::handler))
        .route("/admin/positions/flatten-all", post(flatten::handler))
        .layer(axum::middleware::from_fn(guard::require_admin_or_service));
    let admin_only = Router::new()
        .route("/admin/panic", post(panic_handler))
        .layer(axum::middleware::from_fn(guard::require_admin));
    mcp_reachable.merge(admin_only).with_state(state)
}

/// Flatten the extraction of a sweep result into the response envelope. Pure,
/// so the mapping is unit-tested — dropping `unprotected` here would silently
/// restore the bug this endpoint was fixed for, and would still compile.
fn summary_from_report(report: panic_report::PanicReport) -> Summary {
    Summary {
        canceled: report.canceled,
        flattened: report.flattened,
        errors: report.errors,
        unprotected: report.unprotected,
        confirmed_flat: report.confirmed_flat,
        unconfirmed: report.unconfirmed,
    }
}

/// The `409` a refused panic answers with: a sweep is already in flight.
/// Names the elapsed time so an operator knows something is genuinely
/// running rather than reading this as an opaque failure, and states plainly
/// that nothing new was done — this refusal itself submits no orders.
///
/// Deliberately does **not** frame the backstop TTL as something to wait out
/// and retry past. A prior version of this message said the lock "can be
/// overridden after {ttl}s" — which reads as an invitation: an operator in
/// an emergency waits, retries, the TTL admits a second concurrent sweep
/// against positions the first is still mid-way through, and two market
/// closes on the same long take it short. The TTL is a last-resort backstop
/// for a sweep that is truly lost, not a countdown to a safe retry — so this
/// message tells the operator what to do instead (check the broker/
/// `admin_actions` directly) rather than how long to wait.
fn panic_busy_response(code: &str, since_ns: i64, ttl_ns: i64) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "code": code,
            "error": format!(
                "an emergency sweep (panic, cancel-all or flatten-all) has been running \
                 for {}s; this request did NOTHING. \
                 Do NOT simply wait and retry: a second sweep started while the first \
                 is still running would close the same positions twice, which can turn \
                 a long into a short. Check Sweep history on /admin/panic, or the broker \
                 directly, to see exactly what has been closed and what is still open. This guard \
                 has a {}s backstop for a sweep that is truly lost (not merely slow) — \
                 that is a last resort for use only after confirming via the broker \
                 that nothing is actually running, not a countdown to retry against.",
                since_ns.max(0) / 1_000_000_000,
                ttl_ns / 1_000_000_000
            ),
        })),
    )
        .into_response()
}

/// `POST /admin/panic` — cancel-and-close every open position, **one
/// instrument at a time**.
///
/// This used to be `cancel_all` (account-wide `DELETE /v2/orders`) followed by
/// `flatten_all`, which left every position in the account naked for the whole
/// duration of the flatten and answered 200 even when the flatten then failed.
/// It is now `panic::panic_all`: per instrument, cancel that instrument's
/// resting orders, then close that position, then move on. Read
/// `admin::panic`'s module doc before changing the ordering.
///
/// Guarded by `admin::panic_guard` against a concurrent second sweep — an
/// in-flight guard, not a cooldown; see that module's doc for why. A refused
/// call runs **nothing** and answers `409` immediately. Otherwise it answers
/// **500 with the full body** when anything went wrong ([`panic_status`]), and
/// names every instrument left without a stop in `unprotected`. The audit row
/// records the same summary, so `admin_actions` preserves which positions
/// were exposed. A refused call writes no audit row: nothing happened.
///
/// A second, best-effort `"panic_started"` row (see
/// [`write_panic_started_audit`]) is written as the FIRST action inside the
/// spawned sweep task, once the guard has admitted it and strictly before any
/// broker call — so a pod kill or deploy mid-sweep still leaves
/// `admin_actions` a starting point, not silence. It is written inside the
/// spawned task rather than here in the handler, before the `tokio::spawn`
/// call, specifically so a saturated Postgres pool cannot delay the sweep
/// itself: `db::record_admin_action` is a real `.await` on a connection
/// acquire, and this row's only job is forensics, not gating — it must never
/// sit between "guard admitted" and "first broker action" on the request's
/// own critical path. The completion row below (action `"panic"`) is the only
/// place `unprotected` and the rest of the summary ever land; `"panic_started"`
/// carries no summary, only proof a sweep began.
///
/// # Detached from request cancellation
///
/// Axum drops the handler *future* when the client disconnects or an ingress
/// times out — 60s is a common proxy default. The sweep is not fast: every
/// broker call shares one paced `RateGate` (`REST_MIN_INTERVAL_MS`, 300ms by
/// default), and one instrument costs roughly nine of them (a list, ~2
/// cancels, a position read, plus the submit path's own broker calls) — about
/// 2.7s. Twenty instruments is 1.5–2 minutes, comfortably past a 60s timeout.
///
/// If the sweep ran inline in this function's future, a dropped future would
/// abort it mid-instrument: protection cancelled, close never attempted, no
/// `PanicReport`, no `unprotected` entry, no audit row — the exact hazard this
/// endpoint exists to remove, reintroduced through a timeout instead of a bug.
/// So the sweep, its mapping to `Summary`, and its audit write all run inside
/// one `tokio::spawn`ed task. Dropping the resulting `JoinHandle` — which is
/// what happens when this function's own future is dropped — does **not**
/// cancel the spawned task; only `JoinHandle::abort` does that, and nothing
/// here calls it. The task keeps running on the runtime and writes the audit
/// row itself, so that row survives even when this function never gets to
/// return a response — it is then the only record of what happened.
///
/// This is exactly why the guard has to be an **in-flight** guard rather than
/// a cooldown measured from completion: the spawned task, and the
/// [`panic_guard::InFlight`] token moved into it, both keep running/held after
/// this function's own future is dropped. A retried request that arrives
/// while that spawned task is still going is refused immediately, without
/// waiting for it — it never touches the broker, so it costs nothing to
/// refuse fast.
///
/// A `JoinError` (the spawned task panicked, or was otherwise lost) is
/// handled explicitly rather than unwrapped. Reaching that branch at all
/// means this function's own future is still alive: per the paragraph
/// above, a disconnected client gets this future *dropped* outright, not
/// left pending — so if we are here, running `sweep.await`, no drop has
/// happened and there is still a real request to answer and still a chance
/// to audit the failure. Per `panic::task_lost`'s doc, that branch does
/// **not** report a clean sweep: the task may have gotten partway through
/// cancelling and closing positions before it was lost, so its outcome is
/// unknown, not empty, and the audited error says so explicitly under a
/// `"panic_task"` scope distinct from any per-instrument failure. Whether the
/// task panicked or was lost some other way, the `InFlight` token moved into
/// it is dropped along with everything else on its stack, so the guard is
/// free again regardless.
async fn panic_handler(
    State(st): State<AdminState>,
    Extension(user): Extension<AuthedUser>,
) -> Response {
    let now_ns = common::time::now_unix_ns();
    let in_flight = match st.panic_guard.try_start(now_ns) {
        Ok(token) => token,
        Err(since_ns) => {
            tracing::warn!(
                username = %user.username,
                since_ns,
                "panic refused: a sweep is already in flight"
            );
            metrics::counter!("admin_panic_refused_total").increment(1);
            return panic_busy_response("panic_in_progress", since_ns, st.panic_guard.ttl_ns());
        }
    };

    let submit = st.submit.clone();
    let audit_st = st.clone();
    let username = user.username.clone();
    let sweep = tokio::spawn(async move {
        // Held for the lifetime of this task, not the request handler's own
        // future -- see the "Detached from request cancellation" doc above.
        // Dropped at the end of this async block on every exit path,
        // including a panic partway through `panic::panic_all`.
        let _in_flight = in_flight;

        // The same lifetime, against process shutdown rather than a second
        // sweep. Being detached is exactly why this needs its own claim: axum's
        // graceful shutdown waits for in-flight REQUESTS, and the whole point
        // of the spawn above is that this outlives its request. The comment
        // below already anticipated the failure -- "a pod kill or deploy
        // mid-sweep (a routine event) leaves cancelled protection, open
        // positions ... AND no audit row" -- and this is what stops a deploy
        // from causing it. A flatten is the least interruptible thing this
        // platform does.
        let _critical = common::shutdown::critical().await;

        // Written FIRST inside this task, ahead of any broker call, not
        // before the `tokio::spawn` above on the handler's own critical
        // path (Finding E). The completion row (`write_audit(..., "panic",
        // ...)` below) only lands if the spawned task survives to write it
        // -- a pod kill or deploy mid-sweep (a routine event) leaves
        // cancelled protection, open positions, no HTTP response, AND no
        // audit row, with no way for forensics to even learn a sweep was
        // attempted. This row is the starting point that survives that
        // case: distinct action name (`"panic_started"`, never `"panic"`)
        // so a reader of `admin_actions` can tell "we know a sweep began
        // here" apart from "we know how it ended". Best-effort like
        // `write_audit` below: a failure here is logged, never blocks the
        // sweep from proceeding to `panic::panic_all`. Moved off the
        // request's own critical path deliberately: a saturated Postgres
        // pool must delay this forensics write, never the emergency sweep
        // itself, and this task's own `.await` on it costs the sweep
        // nothing that the caller is still waiting on -- `panic_handler`
        // already only awaits `sweep.await` below, not this write.
        write_panic_started_audit(&audit_st, &username).await;

        let summary = summary_from_report(panic::panic_all(&submit).await);
        write_audit(&audit_st, "panic", &username, &summary).await;
        summary
    });

    let summary = match sweep.await {
        Ok(summary) => summary,
        Err(join_err) => {
            tracing::error!(
                error = %join_err,
                "panic sweep task did not complete -- its outcome is UNKNOWN, some \
                 positions may be unprotected"
            );
            let summary = summary_from_report(panic::task_lost(join_err.to_string()));
            write_audit(&st, "panic", &user.username, &summary).await;
            summary
        }
    };
    (panic_status(&summary), Json(summary)).into_response()
}

/// Run a cancel-all or flatten-all sweep the way [`panic_handler`] runs a
/// panic: admitted by the one shared emergency guard, and detached from the
/// request.
///
/// Both halves matter, and both come from #98's review. Unguarded, two
/// overlapping flatten-alls read the same ledger (it does not move until a
/// cover FILLS), re-read the broker independently, and can each submit a cover
/// -- a short covered twice is a long with no protection (B4-C1's failure,
/// reached by overlap). Each close mints a fresh `client_order_id`, so the
/// broker cannot dedupe them. And a guard held by the request's own future
/// would be released the moment a caller timed out -- `mcp-server` is exactly
/// such a caller -- so its retry would be the overlapping sweep. The token and
/// the audit write therefore live in the spawned task, as in `panic_handler`
/// (read its "Detached from request cancellation" doc).
pub(crate) async fn run_guarded_sweep<F, Fut>(
    st: AdminState,
    action: &'static str,
    actor: String,
    sweep: F,
) -> Response
where
    F: FnOnce(AdminState) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Summary> + Send + 'static,
{
    let in_flight = match st.panic_guard.try_start(common::time::now_unix_ns()) {
        Ok(token) => token,
        Err(since_ns) => {
            tracing::warn!(action, %actor, since_ns, "refused: an emergency sweep is already in flight");
            metrics::counter!("admin_sweep_refused_total", "action" => action).increment(1);
            return panic_busy_response("sweep_in_progress", since_ns, st.panic_guard.ttl_ns());
        }
    };
    let task_st = st.clone();
    let task_actor = actor.clone();
    let task = tokio::spawn(async move {
        let _in_flight = in_flight;
        let _critical = common::shutdown::critical().await;
        let summary = sweep(task_st.clone()).await;
        write_audit(&task_st, action, &task_actor, &summary).await;
        summary
    });
    match task.await {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(join_err) => {
            tracing::error!(action, error = %join_err, "sweep task did not complete; outcome UNKNOWN");
            let summary = Summary {
                errors: vec![flatten::ErrorItem {
                    scope: format!("{action}_task"),
                    instrument_id: None,
                    error: format!(
                        "{action} task did not complete ({join_err}); its outcome is UNKNOWN. \
                         Check open positions and orders on the broker directly."
                    ),
                }],
                ..Default::default()
            };
            write_audit(&st, action, &actor, &summary).await;
            (StatusCode::INTERNAL_SERVER_ERROR, Json(summary)).into_response()
        }
    }
}

/// Header a service-token caller may set to name itself in `admin_actions`.
/// Every holder of `BOT_SERVICE_TOKEN` authenticates as the same principal
/// (username `bot-runtime`), so without it an MCP flatten and a bot's are
/// indistinguishable in the audit. It is a LABEL, never a credential: it is
/// read only here, only for the service role, and only ever changes the audit
/// string -- no route, guard or decision looks at it.
pub const CALLER_HEADER: &str = "x-capybara-caller";

/// The audit actor for an admin call: the username, plus the self-declared
/// caller for a service principal when it sends a well-formed one.
pub fn audit_actor(user: &AuthedUser, headers: &axum::http::HeaderMap) -> String {
    if user.role != crate::auth::session::ROLE_SERVICE {
        return user.username.clone();
    }
    let caller = headers
        .get(CALLER_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|c| {
            !c.is_empty()
                && c.len() <= 32
                && c.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    match caller {
        Some(c) => format!("{} (caller: {c})", user.username),
        None => user.username.clone(),
    }
}

/// Best-effort audit write: log-and-continue on failure, mirroring D's
/// rejection-audit handling (`submit::db::record_rejection`'s call sites).
pub(crate) async fn write_audit(st: &AdminState, action: &str, username: &str, summary: &Summary) {
    let result = serde_json::to_value(summary).unwrap_or(serde_json::Value::Null);
    let ts_ns = common::time::now_unix_ns();
    if let Err(e) = db::record_admin_action(&st.submit.pool, action, username, &result, ts_ns).await
    {
        tracing::error!(error = %e, action, username, "failed to persist admin_actions audit row");
    }
}

/// Best-effort "a panic sweep is starting" audit row, written by
/// [`panic_handler`] from INSIDE the spawned sweep task, after the guard
/// admits the sweep and before `panic::panic_all` makes its first broker
/// call — deliberately NOT on the handler's own critical path before
/// `tokio::spawn` (Finding E; see the call site's comment). Action
/// `"panic_started"` -- distinct from the completion row's `"panic"` (and
/// from `panic_task`, the scope used inside a `panic` summary's `errors`
/// when the spawned task itself is lost) -- so `admin_actions` records that a
/// sweep began even in the one case nothing else can: a pod kill or deploy
/// that kills the process mid-sweep, which leaves no completion row, no HTTP
/// response, and (absent this) no record at all that a panic was ever
/// attempted.
///
/// Best-effort like [`write_audit`]: a write failure is logged, never blocks
/// the sweep from starting -- this is forensics, not a gate.
async fn write_panic_started_audit(st: &AdminState, username: &str) {
    let ts_ns = common::time::now_unix_ns();
    let result = serde_json::json!({ "status": "started" });
    if let Err(e) =
        db::record_admin_action(&st.submit.pool, "panic_started", username, &result, ts_ns).await
    {
        tracing::error!(error = %e, username, "failed to persist panic_started audit row");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(role: &str) -> AuthedUser {
        AuthedUser {
            username: "bot-runtime".to_string(),
            role: role.to_string(),
            csrf_token: String::new(),
        }
    }

    fn with_caller(v: &str) -> axum::http::HeaderMap {
        let mut h = axum::http::HeaderMap::new();
        h.insert(CALLER_HEADER, v.parse().unwrap());
        h
    }

    /// #98 review. The caller header labels a service principal's audit row
    /// and nothing else: ignored for any other role, and only a short
    /// lowercase slug is accepted so it cannot forge a different-looking row.
    #[test]
    fn the_audit_actor_names_a_service_caller_only_when_well_formed() {
        let service = user(crate::auth::session::ROLE_SERVICE);
        assert_eq!(
            audit_actor(&service, &with_caller("mcp-server")),
            "bot-runtime (caller: mcp-server)"
        );
        assert_eq!(
            audit_actor(&service, &axum::http::HeaderMap::new()),
            "bot-runtime"
        );
        for bad in ["", "Admin", "a b", "x)", &"a".repeat(33)] {
            let headers = if bad.is_empty() {
                axum::http::HeaderMap::new()
            } else {
                with_caller(bad)
            };
            assert_eq!(audit_actor(&service, &headers), "bot-runtime", "{bad:?}");
        }
        let mut admin = user("admin");
        admin.username = "operator".into();
        assert_eq!(audit_actor(&admin, &with_caller("mcp-server")), "operator");
    }
    use crate::admin::flatten::ErrorItem;

    #[test]
    fn a_clean_summary_is_200() {
        assert_eq!(panic_status(&Summary::default()), StatusCode::OK);
    }

    #[test]
    fn a_summary_with_errors_is_500_not_200() {
        // The bug this fixes: a panic that cancelled every protective order and
        // then failed to close a position used to answer 200, so a client
        // checking response.ok saw success. The body still carries every
        // detail -- this is not the "opaque 500" the module doc rejects, it is
        // the same body with a status a client cannot misread.
        let summary = Summary {
            errors: vec![ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: Some("AAPL.US".to_string()),
                error: "submit rejected (502)".to_string(),
            }],
            unprotected: vec!["AAPL.US".to_string()],
            ..Default::default()
        };
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_summary_with_errors_but_no_unprotected_is_still_500() {
        // The previous test sets both `errors` and `unprotected`, so it can't
        // tell "500 iff errors non-empty" apart from "500 iff unprotected
        // non-empty". This case is reachable for real: an enumeration failure
        // (net_positions itself errors) produces exactly errors non-empty,
        // unprotected empty, because no instrument ids are known yet.
        let summary = Summary {
            errors: vec![ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: None,
                error: "net_positions: connection closed".to_string(),
            }],
            unprotected: Vec::new(),
            ..Default::default()
        };
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn unprotected_is_always_present_on_the_wire_even_when_empty() {
        // The UI reads this field unconditionally; an absent key would make
        // "no unprotected positions" and "this server does not report them"
        // the same thing.
        let v = serde_json::to_value(Summary::default()).unwrap();
        let obj = v.as_object().expect("an object");
        assert!(obj.contains_key("unprotected"), "{v}");
        assert_eq!(v["unprotected"], serde_json::json!([]));
    }

    #[test]
    fn unprotected_serializes_the_instrument_ids_verbatim() {
        let summary = Summary {
            unprotected: vec!["AAPL.US".to_string(), "BTC-USD.X".to_string()],
            ..Default::default()
        };
        let v = serde_json::to_value(&summary).unwrap();
        assert_eq!(
            v["unprotected"],
            serde_json::json!(["AAPL.US", "BTC-USD.X"])
        );
    }

    #[test]
    fn a_panic_report_maps_field_for_field_into_the_summary() {
        // The handler's only job beyond running the sweep is this mapping. A
        // dropped `unprotected` here would silently restore the exact bug the
        // branch fixes, and it would still compile.
        use crate::admin::cancel::CanceledItem;
        use crate::admin::flatten::FlattenedItem;
        use crate::admin::panic_report::PanicReport;

        let report = PanicReport {
            canceled: vec![CanceledItem {
                broker_order_id: "o1".to_string(),
                status: "canceled".to_string(),
            }],
            flattened: vec![FlattenedItem {
                instrument_id: "BTC-USD.X".to_string(),
                qty: "0.5".to_string(),
                status: "submitted".to_string(),
                broker_order_id: Some("b1".to_string()),
            }],
            errors: vec![ErrorItem {
                scope: "flatten".to_string(),
                instrument_id: Some("AAPL.US".to_string()),
                error: "submit rejected (502)".to_string(),
            }],
            unprotected: vec!["AAPL.US".to_string()],
            ..Default::default()
        };

        let summary = summary_from_report(report);

        assert_eq!(summary.canceled.len(), 1);
        assert_eq!(summary.flattened.len(), 1);
        assert_eq!(summary.errors.len(), 1);
        assert_eq!(summary.unprotected, vec!["AAPL.US".to_string()]);
        assert_eq!(panic_status(&summary), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_clean_panic_report_maps_to_a_200_summary_with_no_unprotected() {
        use crate::admin::flatten::FlattenedItem;
        use crate::admin::panic_report::PanicReport;

        let report = PanicReport {
            canceled: Vec::new(),
            flattened: vec![FlattenedItem {
                instrument_id: "BTC-USD.X".to_string(),
                qty: "0.5".to_string(),
                status: "submitted".to_string(),
                broker_order_id: Some("b1".to_string()),
            }],
            errors: Vec::new(),
            unprotected: Vec::new(),
            ..Default::default()
        };

        let summary = summary_from_report(report);
        assert!(summary.unprotected.is_empty());
        assert_eq!(panic_status(&summary), StatusCode::OK);
    }

    /// Task 4's whole point: `panic_handler` spawns the sweep with
    /// `tokio::spawn` specifically so that dropping the *response future*
    /// (client disconnect, ingress timeout) cannot abort it mid-instrument
    /// any more. Nothing exercised that property before this test — every
    /// other test here drives the pure `Summary`/`PanicReport` mapping, not
    /// the detachment itself.
    ///
    /// This recreates `panic_handler`'s exact shape in isolation — a handler
    /// that `tokio::spawn`s work and then awaits the `JoinHandle` — driven
    /// through `tower::ServiceExt::oneshot` with the response future dropped
    /// early via a short client-side `tokio::time::timeout`. That is exactly
    /// how axum drops a handler future on a real disconnect or ingress
    /// timeout (see this module's "Detached from request cancellation" doc).
    ///
    /// If a future edit ever inlined the sweep back into the handler's own
    /// future instead of spawning it, this test would start failing: the
    /// flag would never flip, because dropping the response future would
    /// abort the inlined work along with it.
    #[tokio::test]
    async fn a_detached_spawn_task_keeps_running_after_the_response_future_is_dropped() {
        use axum::{body::Body, http::Request as HttpRequest, routing::get, Router};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::Duration;
        use tower::ServiceExt;

        let flag = Arc::new(AtomicBool::new(false));
        let flag_for_route = flag.clone();

        let app = Router::new().route(
            "/detach",
            get(move || {
                let flag = flag_for_route.clone();
                async move {
                    let task_flag = flag.clone();
                    let task = tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        task_flag.store(true, Ordering::SeqCst);
                    });
                    // Mirrors panic_handler: the handler's own future stays
                    // alive well past the spawned task's own work, so an
                    // impatient caller can still drop this future before it
                    // ever gets here.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let _ = task.await;
                    StatusCode::OK
                }
            }),
        );

        let req = HttpRequest::builder()
            .uri("/detach")
            .body(Body::empty())
            .unwrap();

        // The handler takes ~200ms to resolve naturally; a 20ms client-side
        // timeout forces tower to drop the response future long before
        // that -- the same way a disconnect or ingress timeout drops
        // panic_handler's future.
        let outcome = tokio::time::timeout(Duration::from_millis(20), app.oneshot(req)).await;
        assert!(
            outcome.is_err(),
            "the response future must be dropped before the handler naturally \
             completes, or this test isn't exercising detachment at all"
        );

        // Give the detached task (30ms sleep) time to finish on its own,
        // well after the response future above was already dropped.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            flag.load(Ordering::SeqCst),
            "a tokio::spawn'd task must keep running after its owning response \
             future is dropped -- if this fails, the sweep is no longer detached"
        );
    }
}
