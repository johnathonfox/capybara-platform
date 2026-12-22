//! `/strategies` HTTP surface (Slice M): register a candidate spec, attach a
//! promotion report (verdict-driven status transition), list by status, get by
//! id, and — R-BL5 — set or clear the **active version pointer** that decides
//! which version `bot-runtime` actually runs.
//!
//! Auth-protected: mounted behind slice-L's `require_auth` (bearer service
//! token OR human session+CSRF), with **two different** additional gates on top
//! of it. `require_auth` alone was never sufficient — it admits any human
//! session, so a non-admin could forge a promotion verdict (see `guard`'s
//! module doc).
//!
//! - `POST /strategies` and `POST .../promotion` are gated by
//!   `guard::require_registry_writer` — `service` or `admin`.
//! - `POST .../activate` and `POST /strategies/{id}/deactivate` are gated by
//!   `admin::guard::require_admin` — **`admin` only, never the service token**,
//!   because `agent-runner` holds that token and activation is the step that
//!   puts a spec into live execution. See [`router`].
//! - Every GET, including `/strategies/{id}/active`, stays open to any
//!   authenticated session; `bot-runtime` polls the pointer with its service
//!   token.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;

use crate::strategy_registry::db::{self, StrategyStatus, Verdict};
use crate::strategy_registry::{
    backtest_gate, factory_runs, gate, guard, handover, heartbeat, pnl, risk_state,
};

#[derive(Clone)]
pub struct StrategyRegistryState {
    pub pool: sqlx::PgPool,
    /// `BOT_FOLLOWED_EQUITIES` (DECISIONS 23, D5): whether a bot may trade a
    /// followed equity here. Off, a version trading a stock outside the
    /// registry is not activated: its bot could not open a position (#261
    /// lifts the order path and arms this together).
    pub bot_followed_equities: bool,
}

/// The registry surface, split by **which guard** each route needs — three
/// sub-routers, not two.
///
/// - `admin_writes`: activation and deactivation, layered with
///   [`crate::admin::guard::require_admin`] and nothing else. **This is R-BL5's
///   hard constraint.** `guard::may_write` admits `ROLE_SERVICE`, and
///   `agent-runner` holds that token — so if activation shared that guard, the
///   LLM pipeline could author → promote → **activate into live execution**
///   with no human in the loop, which is principle #1 exactly. A values file
///   could not be written by agent-runner; a registry row can.
/// - `writes`: register + promote, layered with
///   [`guard::require_registry_writer`] (service **or** admin) — `agent-runner`
///   and `tools/promote` are the legitimate callers there.
/// - `reads`: everything else, readable by any authenticated session —
///   including `GET /strategies/{id}/active`, which `bot-runtime` polls with
///   its service token. Reading the pointer grants nothing; writing it is the
///   whole decision.
///
/// They must be built separately and merged, because axum's `.layer()` applies
/// to the routes registered before it — one `Router` with one layer would gate
/// them all alike, which is precisely what this split exists to prevent.
///
/// The gates live **here rather than at the mount site in `main.rs`** so that
/// `router()` is gated by construction: anything that mounts this surface in
/// future inherits them instead of having to remember them.
///
/// Note that `POST /strategies` and `GET /strategies` share a path. Merging is
/// still correct — axum merges the two `MethodRouter`s and each method keeps
/// its own layers — but it is the kind of claim that compiles either way, so
/// `tests/strategy_registry_http_it.rs` asserts every half against a real
/// router: the POST 403s without a writer principal, the GET does not, and the
/// service token that *can* register is refused at activate.
pub fn router(state: StrategyRegistryState) -> Router {
    let admin_writes = Router::new()
        .route(
            "/strategies/{id}/versions/{version}/activate",
            post(activate),
        )
        .route("/strategies/{id}/deactivate", post(deactivate))
        .layer(axum::middleware::from_fn(
            crate::admin::guard::require_admin,
        ))
        .with_state(state.clone());

    let writes = Router::new()
        .route("/strategies", post(register))
        .route(
            "/strategies/{id}/versions/{version}/promotion",
            post(promote),
        )
        // Service-writable, unlike activation: bot-runtime holds the service
        // token and is the only legitimate caller. This reports a FACT the bot
        // observed; it cannot start or stop execution, so it grants nothing
        // that would breach principle #1.
        .route("/strategies/{id}/running-version", post(running_version))
        // R-BL6 liveness. Same principal as running-version and for the same
        // reason: it reports a fact the bot observed and cannot start or stop
        // execution. Kept as a SEPARATE route rather than folded into
        // running-version, which carries position marks -- beating on that
        // endpoint would re-stamp marks and corrupt P&L attribution.
        .route("/strategies/{id}/heartbeat", post(heartbeat_beat))
        // #86. The kill switch's peak and halt, reported by bot-runtime so a
        // restart resumes them. Monotonic facts the bot observed: they can
        // only tighten a running strategy's limits, never start execution.
        .route(
            "/strategies/{id}/versions/{version}/risk-state/peak",
            post(risk_state_peak),
        )
        .route(
            "/strategies/{id}/versions/{version}/risk-state/halt",
            post(risk_state_halt),
        )
        // agent-runner's record of a scheduled run. Never read to decide
        // anything, so it grants nothing.
        .route("/factory/runs", post(factory_runs::post_run))
        .layer(axum::middleware::from_fn(guard::require_registry_writer))
        .with_state(state.clone());

    let reads = Router::new()
        .route("/strategies", get(list))
        // Before `/strategies/{id}`, or axum matches "drift" as an id. Built
        // from `DRIFT_SEGMENT`, which `RESERVED_STRATEGY_IDS` lists, so no
        // strategy can be registered under it (BACKLOG `F-19`).
        .route(&format!("/strategies/{DRIFT_SEGMENT}"), get(strategy_drift))
        // Gap #31. Outside `/strategies/{id}` on purpose: any
        // `[a-z0-9-]{3,64}` segment there is a legal spec id, so a static
        // segment would shadow that strategy (as `drift` already does).
        .route("/strategy-fleet", get(strategy_fleet))
        .route("/factory/runs", get(factory_runs::list_runs))
        .route("/strategies/{id}", get(get_one))
        .route("/strategies/{id}/promotions", get(list_promotions))
        // Gap #34. A suffix after `{id}`, so unlike a static segment it
        // cannot shadow a strategy.
        .route("/strategies/{id}/pnl", get(pnl::strategy_pnl))
        .route("/strategies/{id}/active", get(get_active))
        .route(
            "/strategies/{id}/versions/{version}/risk-state",
            get(risk_state_get),
        )
        .with_state(state);

    admin_writes.merge(writes).merge(reads)
}

/// A stable identity for the spec a version actually holds, plus the handful
/// of fields that define the strategy.
///
/// A lineage accumulates versions under one id, which is what makes "did v5
/// beat v4?" askable — but every factory cycle authors a FRESH spec, so
/// consecutive versions are frequently different strategies. Reading their
/// metrics as a trend is then simply wrong: `btc-1h-mean-reversion` v4 used a
/// 360-bar z-score lookback and v5 used 120, and comparing their Sharpes as
/// though one had improved on the other is a mistake made twice in one
/// session, from data that gave no hint the spec had changed.
///
/// Computed from the STORED spec, never the submitted report — the same rule
/// the rest of this handler follows.
fn record_spec_identity(report: &mut serde_json::Value, stored_spec: &serde_json::Value) {
    // `to_string` on a `serde_json::Value` walks a BTreeMap, so key order is
    // canonical regardless of how the spec was originally written. Two
    // semantically identical specs therefore fingerprint identically.
    report["spec_fingerprint"] =
        serde_json::Value::from(common::digest::fnv1a_hex(&stored_spec.to_string()));

    // The fingerprint answers "did it change"; this answers "what changed"
    // without diffing two JSON blobs by eye.
    let signals = stored_spec
        .get("signals")
        .and_then(|v| v.as_array())
        .map(|sigs| {
            sigs.iter()
                .map(|sig| {
                    let ty = sig.get("type").and_then(|t| t.as_str()).unwrap_or("?");
                    // Every numeric field except `id`/`type`, which are naming
                    // rather than geometry.
                    let mut params: Vec<String> = sig
                        .as_object()
                        .map(|o| {
                            o.iter()
                                .filter(|(k, _)| k.as_str() != "id" && k.as_str() != "type")
                                .map(|(k, v)| format!("{k}={v}"))
                                .collect()
                        })
                        .unwrap_or_default();
                    params.sort();
                    format!("{ty}({})", params.join(","))
                })
                .collect::<Vec<_>>()
                .join(" + ")
        })
        .unwrap_or_default();

    report["spec_summary"] = serde_json::json!({
        "signals": signals,
        "entry_rule": stored_spec.pointer("/entry/rule"),
        "timeframe": stored_spec.pointer("/schedule/timeframe"),
        "exit": stored_spec.get("exit"),
        "sizing": stored_spec.get("sizing"),
    });
}

/// Replace the report's `violations` with core-api's own, preserving the
/// submitter's under `claimed_violations`.
///
/// Mirrors exactly what the handler does to `backtest`/`claimed_backtest`, so
/// there is one pattern for "authoritative value wins, the claim is kept for
/// audit" rather than two shapes to remember.
/// `ours` carries serialized `Violation`s (and, for a non-run backtest, the
/// outcome's own object) — never `format!("{v:?}")` text. Both halves of this
/// array must serialise the same way or every consumer has to branch on
/// `jsonb_typeof`; see `F-4`.
/// Fold core-api's own verification into the verdict derived from the
/// submitted report.
///
/// The asymmetry is the safety property, and it is why verifying every
/// promotion is safe: core-api may REFUSE something the submitter passed, and
/// can never APPROVE something the submitter failed. A claimed `Pass` that
/// contradicts our geometry never reaches here at all — `authoritative_verdict`
/// refuses it outright.
///
/// Stated as a function so the rule is a test rather than a comment. Before
/// 2026-08-18 a submitted `Fail` skipped verification entirely, and since the
/// factory claims `Fail` for everything that does not pass, core-api verified
/// almost nothing.
fn combine_verdict(from_report: Verdict, our_backtest_permits_pass: bool) -> Verdict {
    match (from_report, our_backtest_permits_pass) {
        (Verdict::Pass, true) => Verdict::Pass,
        _ => Verdict::Fail,
    }
}

/// Move a backtest core-api did NOT verify out of `backtest` and into
/// `claimed_backtest`.
///
/// `report->'backtest'` is the field the leaderboard ranks on, so a number
/// sitting there is a claim that this platform measured it. On the path where
/// core-api skips its own backtest, the submitter's number stayed put and made
/// exactly that claim on its behalf.
///
/// Removing rather than zeroing: an absent `backtest` makes a consumer decide
/// what to do about missing data, where a zeroed one silently ranks last and a
/// retained one silently ranks on fiction. The claim itself is kept for audit.
fn move_unverified_backtest_aside(report: &mut serde_json::Value) {
    if let Some(claimed) = report.get("backtest").cloned() {
        report["claimed_backtest"] = claimed;
        if let Some(obj) = report.as_object_mut() {
            obj.remove("backtest");
        }
    }
}

fn record_authoritative_violations(
    report: &mut serde_json::Value,
    ours: Option<Vec<serde_json::Value>>,
) {
    if let Some(claimed) = report.get("violations").cloned() {
        report["claimed_violations"] = claimed;
    }
    // `Some` means core-api evaluated, and its answer wins even when EMPTY — a
    // clean pass must not inherit stale claims from the submitter.
    //
    // `None` means core-api did NOT evaluate independently: it trusts a
    // submitted `Fail` and skips its own backtest for one
    // (`authoritative_verdict`: "a Fail cannot approve anything"), so the
    // submitter's reasons are the only explanation in existence. Leaving them
    // in place is the honest record; overwriting with an empty list produced
    // `violations: []` beside a rejection, which is worse than the defect this
    // function was written to fix.
    if let Some(ours) = ours {
        report["violations"] = serde_json::Value::from(ours);
    }
}

fn err(code: StatusCode, msg: String) -> axum::response::Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

/// The static segment of `GET /strategies/drift`.
const DRIFT_SEGMENT: &str = "drift";

/// Static segments routed directly under `/strategies/`. Each would answer
/// `GET /strategies/{id}` for a strategy of that id, so bot-runtime's
/// registry client and the MCP server would read the route instead of the
/// strategy. `register` refuses them as ids (BACKLOG `F-19`). A new static
/// segment belongs here; `no_static_strategies_route_is_left_unreserved`
/// fails on one written as a literal.
pub const RESERVED_STRATEGY_IDS: &[&str] = &[DRIFT_SEGMENT];

/// Whether `id` is a route segment under `/strategies/` rather than a usable
/// strategy id. Spec ids are lowercase by schema, so an exact match is the
/// whole test.
pub fn is_reserved_strategy_id(id: &str) -> bool {
    RESERVED_STRATEGY_IDS.contains(&id)
}

fn spec_id_of(spec: &contracts::spec::AnySpec) -> String {
    match spec {
        contracts::spec::AnySpec::V1(v1) => v1.id.clone(),
        contracts::spec::AnySpec::V2(v2) => v2.id.clone(),
    }
}

/// `POST /strategies` — body is an `AnySpec` JSON, validated via
/// `contracts::spec::parse_any` (reject a bad spec 422, mirroring D's
/// `submit_order` risk-rejection status code convention). The spec's own
/// `id` field names the strategy; the row's version auto-bumps. An id that is
/// a route under `/strategies/` is refused 422 `reserved_id` with nothing
/// stored (BACKLOG `F-19`).
async fn register(
    State(st): State<StrategyRegistryState>,
    Json(spec_json): Json<serde_json::Value>,
) -> axum::response::Response {
    let spec_text = spec_json.to_string();
    let any_spec = match contracts::spec::parse_any(&spec_text) {
        Ok(s) => s,
        Err(e) => {
            return err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid spec: {e}"),
            )
        }
    };
    let id = spec_id_of(&any_spec);
    if is_reserved_strategy_id(&id) {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "reserved_id: strategy id {id:?} is a route under /strategies/, so \
                 GET /strategies/{id} would never read it; choose another id"
            ),
        );
    }

    match db::insert_candidate(&st.pool, &id, &spec_json).await {
        Ok(row) => (
            StatusCode::CREATED,
            Json(json!({ "id": row.id, "version": row.version, "status": row.status })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "insert_candidate failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `POST /strategies/{id}/versions/{version}/promotion` — body is a
/// `PromotionReport` JSON (`tools/promote`'s `--submit` output).
///
/// **The submitted `verdict` is a proposal, not the outcome** (R-BL4). The
/// recorded verdict comes from `gate::authoritative_verdict`, which recomputes
/// the geometry from the **stored** spec and refuses a report that does not
/// match it or a `Pass` its own gates contradict. The body is still stored as
/// opaque `jsonb` — the gate reads fields out of it without decoding the whole
/// producer struct, so an additive change on the producer side stays
/// compatible. A refusal is a 422 naming a stable code.
///
/// A promotion against a NONEXISTENT `(id, version)` is a clean 404, not a
/// raw 500 from `strategy_promotions`' foreign-key violation: existence is
/// checked (via `db::get_by_id`) before `record_promotion` ever runs.
async fn promote(
    State(st): State<StrategyRegistryState>,
    Path((id, version)): Path<(String, i32)>,
    Json(report): Json<serde_json::Value>,
) -> axum::response::Response {
    // The existence check and the gate both need the stored row, so fetch it
    // once and keep it -- the gate recomputes from `row.spec`, which is the
    // whole point: it is the copy the submitter does not control.
    let rows = match db::get_by_id(&st.pool, &id).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!(error = %e, id, "get_by_id failed (promotion existence check)");
            return err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
        }
    };
    let Some(row) = rows.iter().find(|r| r.version == version) else {
        return err(
            StatusCode::NOT_FOUND,
            format!("unknown strategy {id} version {version}"),
        );
    };

    // #97. Refused before the backtest is spent on it; `record_promotion`
    // checks again under its lock, which is the check that counts.
    match db::get_active(&st.pool, &id).await {
        Ok(Some(active)) if active == version => return version_is_active(&id, version),
        Ok(_) => {}
        Err(e) => {
            tracing::error!(error = %e, id, "get_active failed (promotion active check)");
            return err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
        }
    }

    let gates = gate::gate_config_from_env();

    // R-BL4. The verdict is DECIDED here, not read out of the submitted body.
    // See `gate`'s module doc for why core-api can reproduce the geometry half
    // of the gauntlet, and for the deliberate asymmetry: a submitted `Fail` is
    // trusted, a submitted `Pass` is not.
    let geometry = match gate::authoritative_verdict(&row.spec, &report, &gates) {
        Ok(promotion::check::Verdict::Pass) => Verdict::Pass,
        Ok(promotion::check::Verdict::Fail) => Verdict::Fail,
        // The stored spec is corrupt. `POST /strategies` validated it before
        // storing, so this is a server fault and must not be reported as the
        // submitter's -- a 422 here would send an honest caller hunting for a
        // problem in their own report.
        Err(refusal @ gate::GateRefusal::StoredSpecUnparseable(_)) => {
            tracing::error!(id, version, ?refusal, "stored spec failed to parse");
            return err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
        }
        Err(refusal) => {
            // Logged at WARN with the full refusal (which carries both
            // recomputes on a mismatch) because a forged promotion attempt is
            // exactly the thing an operator should be able to find afterwards.
            // The response carries only the stable code -- never an
            // interpolated submitter string.
            tracing::warn!(
                id,
                version,
                code = refusal.code(),
                ?refusal,
                "promotion refused"
            );
            return err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("promotion refused: {}", refusal.code()),
            );
        }
    };

    // R-BL4, second half. The submitted `backtest` block is never trusted and
    // never gates: core-api runs its OWN backtest over its OWN bars through
    // the same interpreter, and gates on that. See `backtest_gate`'s doc.
    //
    // Only run it when the geometry half already passed. A spec that fails its
    // own geometry is rejected regardless, and a backtest is expensive enough
    // (a bar fetch plus a full run) not to spend on a foregone conclusion.
    let spec = match contracts::spec::parse_any(&row.spec.to_string()) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(id, version, error = %e, "stored spec failed to parse");
            return err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
        }
    };
    let mut report = report;
    record_spec_identity(&mut report, &row.spec);
    // core-api's OWN geometry violations, computed for BOTH paths below. The
    // geometry-fail path returns early, and leaving it out would have kept the
    // submitter's array there — the same defect this block exists to fix,
    // surviving in the one branch that skips the rewrite.
    let geometry_violations: Vec<serde_json::Value> =
        gate::gate_report_for(promotion::geometry::recompute(&spec), &report, &gates)
            .violations
            .iter()
            .filter(|v| v.is_enforced())
            // `Violation` is Serialize, and serde's externally-tagged form is
            // exactly the shape the submitter's own violations arrive in.
            // Debug text here is what put two shapes in one array (`F-4`).
            .filter_map(|v| serde_json::to_value(v).ok())
            .collect();
    // core-api verifies EVERY promotion, whatever the submitter claimed.
    //
    // It used to skip its own backtest whenever `authoritative_verdict`
    // returned `Fail`, on the reasoning that a submitted Fail "may rest on
    // backtest evidence core-api cannot reproduce, and a Fail cannot approve
    // anything". The first half stopped being true when `backtest_gate` learned
    // to reproduce it; the second half is still true and is preserved below.
    //
    // What that skip actually cost: the submitter claims Fail for everything
    // that does not pass, which is nearly everything, so the branch was taken
    // on essentially every promotion and core-api verified almost nothing. The
    // stored numbers were the factory's, measured over ITS window — 4 trades
    // for `soxl-long-only` v7 where core-api's own recompute gives 151 — and
    // the recorded reasons were the factory's too. A rejection is still a
    // rejection, but "rejected on our measurement" and "rejected on a number we
    // never checked" are different claims, and only one of them was true.
    let outcome = backtest_gate::recompute_via_env(
        &spec,
        gate::stated_claims(&report),
        &backtest_gate::VerifyConfig::from_env(),
        &gates,
        common::time::now_unix_ns(),
    )
    .await;

    if let backtest_gate::BacktestOutcome::Ran { summary, .. } = &outcome {
        // Preserve the submitter's claim for audit, then overwrite `backtest`
        // with OUR numbers. `leaderboard::parse_backtest` reads
        // `report->'backtest'`, so this is what stops a fabricated Sharpe from
        // ranking -- and it needs no change to the leaderboard.
        if let Some(claimed) = report.get("backtest").cloned() {
            report["claimed_backtest"] = claimed;
        }
        match serde_json::to_value(summary) {
            Ok(v) => report["backtest"] = v,
            Err(e) => {
                tracing::error!(id, version, error = %e, "serializing verified backtest");
                return err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
            }
        }
    } else {
        // We tried and could not establish it, so the submitter's number must
        // not sit in the field that reads as verified.
        move_unverified_backtest_aside(&mut report);
    }

    // `violations` gets the SAME treatment as `backtest` above, and for the
    // same reason. Until 2026-08-16 only `backtest` was overwritten, so the
    // stored `violations` stayed the SUBMITTER'S -- and a submitter whose own
    // gate passed submits an empty array. Live on 2026-08-14,
    // `btc-1h-mean-reversion` v5 was recorded rejected with `violations: []`
    // beside a -2.695 Sharpe, because the factory's frictionless gate had
    // passed it and core-api's failing reasons were only logged.
    let mut ours = geometry_violations.clone();
    match &outcome {
        backtest_gate::BacktestOutcome::Ran { violations, .. } => {
            ours.extend(
                violations
                    .iter()
                    .filter_map(|v| serde_json::to_value(v).ok()),
            );
            // D4: a run over too little stored history is not a pass, and
            // the stored row must say why, beside its other reasons.
            ours.extend(outcome.history_violation());
        }
        // NOT a pass, and previously indistinguishable in the stored row from a
        // clean one: both left `violations` untouched. The outcome is the
        // reason, so record it -- in the same object shape as the violations
        // beside it.
        other => ours.extend(other.as_violation_value()),
    }
    record_authoritative_violations(&mut report, Some(ours));
    // D4: every verdict records the history it was judged on (`null` when
    // there were no bars at all), so a short one is visible on the row.
    report["history_span"] = outcome
        .span()
        .map(backtest_gate::HistorySpan::to_json)
        .unwrap_or(serde_json::Value::Null);

    // A submitted `Fail` still forces `Fail`. Verifying independently changes
    // what gets MEASURED and RECORDED, never the direction core-api can be
    // pushed: it may refuse something the submitter passed, never approve
    // something the submitter failed. `authoritative_verdict` already refuses
    // outright when a claimed Pass contradicts our geometry.
    let verdict = combine_verdict(geometry, outcome.permits_pass());
    // Only worth a line when OUR verification is the thing that refused: a
    // submitted Fail is the submitter's news to report, not ours.
    if verdict == Verdict::Fail && geometry != Verdict::Fail {
        // "We could not establish it" (no bars, marketdata down) is
        // operationally very different from "we ran it and it failed", even
        // though both correctly refuse to approve.
        tracing::warn!(
            id,
            version,
            code = outcome.code(),
            ?outcome,
            "promotion not approved: core-api's own backtest did not pass"
        );
    }

    match db::record_promotion(&st.pool, &id, version, &report, verdict).await {
        Ok(db::PromotionOutcome::VersionIsActive) => version_is_active(&id, version),
        Ok(db::PromotionOutcome::Recorded(status)) => (
            StatusCode::OK,
            Json(json!({ "id": id, "version": version, "status": status })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, version, "record_promotion failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// 409 for a promotion against the version that is running (#97).
fn version_is_active(id: &str, version: i32) -> axum::response::Response {
    tracing::warn!(id, version, "promotion refused: version is active");
    err(
        StatusCode::CONFLICT,
        format!("version {version} of {id} is active; deactivate it before promoting it again"),
    )
}

/// `POST /strategies/{id}/versions/{version}/activate` — point `id` at
/// `version`, so the next `bot-runtime` boot for that id runs that spec.
///
/// **Admin only** — see [`router`] for why this cannot share the registry's
/// own write guard. The `Extension<AuthedUser>` extractor is safe here
/// precisely *because* `require_admin` has already run and injected it; inside
/// a guard the extension must be read by hand instead, so that mislayering
/// fails closed with 403 rather than 500.
///
/// Refuses a version that is not `approved` with **409**: activation must not
/// become a way around the promotion gauntlet R-BL4 exists to enforce. An
/// `(id, version)` that does not exist is a **404** — distinct from 409, so an
/// operator can tell "you typed the wrong version" from "that version has not
/// passed".
async fn activate(
    State(st): State<StrategyRegistryState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthedUser>,
    Path((id, version)): Path<(String, i32)>,
) -> axum::response::Response {
    let actor = user.username;

    // An extended-sessions spec IS activatable, and it is worth being exact
    // about what that grants: the bot's orders for the spec's symbols may go
    // out in the pre-market and after-hours sessions, entries included.
    //
    // - EXITS go as extended-hours limits priced through the touch
    //   (`submit::http::extended_close_leg`); a stale one is cancelled and the
    //   position re-armed (`protect::reclaim_stale_extended_exit`).
    // - ENTRIES go as extended-hours limits too
    //   (`submit::http::route_entry_to_extended_session`), and only while an
    //   active extended spec covers the symbol. No bracket exists out there
    //   (Alpaca refuses an order class with `extended_hours`), so the bot
    //   sends the entry bare and its stop is placed once it fills
    //   (`bot-runtime` `sink::entry_protection`, PostFill). A resting entry
    //   is cancelled by `submit::extended_expiry`.
    //
    // This comment and the WARN below said until 2026-10-16 that entries
    // "stay in the regular session" (`driver::may_open_position`); that
    // function is long gone, and the operator activating soxl-us-c48c v2 was
    // told the opposite of what it does (BACKLOG `F-3`).
    //
    // Logged at WARN rather than passed over: activating one of these turns on
    // out-of-hours order flow, and an operator reading the record afterwards
    // should find the moment it was switched on. Design:
    // `docs/superpowers/specs/2026-08-21-extended-hours-execution-spec.md`.
    match extended_sessions_spec(&st.pool, &id, version).await {
        Ok(true) => tracing::warn!(
            id,
            version,
            %actor,
            "activating an EXTENDED-SESSIONS strategy: its entries and exits may go out in the \
             pre-market and after-hours sessions as extended-hours limits; an entry's stop is \
             placed once it fills"
        ),
        Ok(false) => {}
        Err(e) => {
            tracing::error!(error = %e, id, version, "reading spec sessions before activate");
            return err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
        }
    }

    // DECISIONS 23: a strategy on a stock outside the registry is authored
    // and gated like any other, but its bot cannot trade it until followed
    // equities are armed for bots here. Activating it now would start a bot
    // that sits idle or is refused at its first order.
    match unregistered_symbols(&st.pool, &id, version).await {
        Ok(symbols) if !symbols.is_empty() && !st.bot_followed_equities => {
            tracing::warn!(id, version, ?symbols, %actor, "activation refused: bots cannot trade followed equities here yet");
            return err(
                StatusCode::CONFLICT,
                format!(
                    "version {version} of {id} trades {}, which is outside the instrument registry; \
                     bots cannot trade it on this deployment yet, so it was not activated",
                    symbols.join(", ")
                ),
            );
        }
        Ok(_) => {}
        Err(e) => {
            tracing::error!(error = %e, id, version, "reading spec universe before activate");
            return err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into());
        }
    }

    match db::activate(&st.pool, &id, version, &actor).await {
        Ok(db::ActivationOutcome::Activated) => {
            tracing::info!(id, version, %actor, "strategy version activated");
            (
                StatusCode::OK,
                Json(json!({ "id": id, "version": version, "active": true })),
            )
                .into_response()
        }
        Ok(db::ActivationOutcome::UnknownVersion) => err(
            StatusCode::NOT_FOUND,
            format!("unknown strategy {id} version {version}"),
        ),
        Ok(db::ActivationOutcome::NotApproved(status)) => {
            // WARN, with the status it actually holds: an activation attempt on
            // something that never passed the gauntlet is exactly the thing an
            // operator should be able to find afterwards.
            tracing::warn!(id, version, ?status, %actor, "activation refused: not approved");
            err(
                StatusCode::CONFLICT,
                format!("version {version} of {id} is not approved"),
            )
        }
        Err(e) => {
            tracing::error!(error = %e, id, version, "activate failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// The symbols this version's stored spec trades that are not registry
/// instruments (followed equities, DECISIONS 23). Empty for a version that
/// does not exist (`db::activate` gives the 404), an unparseable spec (the
/// gate and `db::activate` report it), or a screen universe, which names no
/// symbols to check.
async fn unregistered_symbols(
    pool: &sqlx::PgPool,
    id: &str,
    version: i32,
) -> Result<Vec<String>, sqlx::Error> {
    let spec: Option<serde_json::Value> =
        sqlx::query_scalar("select spec from strategies where id = $1 and version = $2")
            .bind(id)
            .bind(version)
            .fetch_optional(pool)
            .await?;
    Ok(spec.map(|s| outside_registry(&s)).unwrap_or_default())
}

/// [`unregistered_symbols`]' pure half, against the embedded registry.
fn outside_registry(spec: &serde_json::Value) -> Vec<String> {
    static REGISTRY: std::sync::OnceLock<contracts::registry::Registry> =
        std::sync::OnceLock::new();
    let registry = REGISTRY.get_or_init(|| {
        contracts::registry::Registry::load_default().expect("embedded instruments.yaml parses")
    });
    match contracts::spec::parse_any(&spec.to_string()).map(|s| s.universe().clone()) {
        Ok(contracts::spec::Universe::Static(u)) => u
            .symbols
            .into_iter()
            .filter(|s| registry.get(s).is_none())
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether the stored spec for this version asks to trade extended sessions.
///
/// Reads the SPEC, not the submitted report — the report is the submitter's
/// account of a spec, and this decides whether something may run.
/// A version that does not exist answers `false` and lets `db::activate`
/// produce the proper 404 rather than duplicating that check here.
async fn extended_sessions_spec(
    pool: &sqlx::PgPool,
    id: &str,
    version: i32,
) -> Result<bool, sqlx::Error> {
    let row: Option<(serde_json::Value,)> =
        sqlx::query_as("select spec from strategies where id = $1 and version = $2")
            .bind(id)
            .bind(version)
            .fetch_optional(pool)
            .await?;
    let Some((spec,)) = row else {
        return Ok(false);
    };
    // An unparseable stored spec is not this function's problem to report —
    // `db::activate` and the gate both surface it — and treating it as "not
    // extended" keeps this check from becoming a second place that decides a
    // spec is invalid.
    // `parse_any` dispatches on `spec_version`, which is how every other
    // reader of a stored spec parses one — a plain `from_value` cannot, and
    // `AnySpec` deliberately has no untagged Deserialize.
    Ok(contracts::spec::parse_any(&spec.to_string())
        .ok()
        .and_then(|s| s.equity_sessions())
        .is_some_and(|s| s == contracts::spec::Sessions::Extended))
}

/// `POST /strategies/{id}/deactivate` — remove `id`'s pointer, so the running
/// bot exits and no later boot picks the strategy up. **Admin only.**
///
/// Idempotent: succeeds whether or not a pointer was there, reporting which in
/// `was_active`. Deliberately does **not** check for open positions — deactivate
/// means "stop deciding", not "stop holding" (operator decision, 2026-08-04).
/// The bot exits and any position stays open under its broker-held bracket/OCO,
/// which is what protects it. Flattening here would turn an administrative
/// switch into a money-moving operation.
async fn deactivate(
    State(st): State<StrategyRegistryState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthedUser>,
    Path(id): Path<String>,
) -> axum::response::Response {
    let actor = user.username;
    match db::deactivate(&st.pool, &id, &actor).await {
        Ok(was_active) => {
            tracing::info!(id, was_active, %actor, "strategy deactivated");
            (
                StatusCode::OK,
                Json(json!({ "id": id, "active": false, "was_active": was_active })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, id, "deactivate failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategies/{id}/active` — the version `id` is pointed at, or `null`.
///
/// Readable by any authenticated principal, including `bot-runtime`'s service
/// token, which polls this. **Never 404s**: "no such strategy" and "not active"
/// would then share a status code, and the poller must distinguish *idle* from
/// *the request failed* — collapsing them would make an idle bot
/// indistinguishable from a misconfigured one, and a failed read look like a
/// deliberate deactivation.
async fn get_active(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match db::get_active(&st.pool, &id).await {
        Ok(version) => (
            StatusCode::OK,
            Json(json!({ "id": id, "version": version })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, "get_active failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// One position at the reported mark. Money is a decimal STRING on the wire and
/// is parsed to `Decimal` at this boundary — a JSON number would be a float,
/// which this platform does not permit for money (principle #4).
#[derive(Deserialize)]
pub(crate) struct MarkBody {
    instrument_id: String,
    qty: String,
    mark_px: String,
}

/// `bot-runtime`'s report: "I am running `version`, and at `ts_ns` I held
/// these."
///
/// The MARK is the first bar close the new spec sees — the same input the spec
/// itself acts on, so no gap is attributed to whichever version happened to be
/// booting. A live quote at boot would be more precise and less reproducible;
/// reproducibility wins, because the leaderboard replays this number forever.
#[derive(Deserialize)]
pub(crate) struct RunningVersionBody {
    version: i32,
    ts_ns: i64,
    #[serde(default)]
    marks: Vec<MarkBody>,
}

impl RunningVersionBody {
    /// `None` if any money field is not a parseable decimal — the caller 422s
    /// rather than silently dropping a position from the handover, which would
    /// leave that position's P&L attributed to the old version forever.
    pub(crate) fn to_marks(&self) -> Option<Vec<handover::MarkedPosition>> {
        self.marks
            .iter()
            .map(|m| {
                Some(handover::MarkedPosition {
                    instrument_id: m.instrument_id.clone(),
                    qty: m.qty.parse().ok()?,
                    mark_px: m.mark_px.parse().ok()?,
                })
            })
            .collect()
    }
}

/// Staleness threshold for the R-BL6 drift alarm, in seconds.
///
/// A comfortable multiple of bot-runtime's 30s beat interval — six beats must
/// be missed before an alarm. The margin is the point: a drift alarm nobody
/// trusts is worse than none, because it trains an operator to ignore it, and
/// a threshold near the interval turns one late scheduler tick into a false
/// alarm. Env-overridable so a slow environment can widen it without a deploy.
fn stale_after_secs() -> i64 {
    common::config::env_parse("STRATEGY_HEARTBEAT_STALE_SECS", 180i64)
}

/// How long after an activation the drift alarm stays quiet, in seconds.
///
/// Activation is a pointer move; `strategy-controller` POLLS it every
/// `RECONCILE_INTERVAL_SECS` (30s). So a healthy activation is unconfirmed for
/// a reconcile tick, plus pod scheduling and image pull, plus warm-up, plus one
/// 30s beat interval. Measured end to end on 2026-09-03: 59 seconds from
/// pointer move to first beat. The default is a shade over twice that, on the
/// same reasoning as `stale_after_secs` — the margin is the point, because the
/// alarm this guards fires on EVERY activation otherwise and an operator who
/// learns to ignore it has lost the real signal too.
///
/// Env-overridable so an environment with a slower reconcile or a heavier
/// warm-up can widen it without a deploy.
fn activation_grace_secs() -> i64 {
    common::config::env_parse("STRATEGY_ACTIVATION_GRACE_SECS", 120i64)
}

#[derive(serde::Deserialize)]
pub(crate) struct HeartbeatBody {
    /// The version this process is running; absent/null means IDLE, which is a
    /// healthy state for a pod whose strategy has no active version.
    #[serde(default)]
    running_version: Option<i32>,
    ts_ns: i64,
}

/// `POST /strategies/{id}/heartbeat` — bot-runtime says "I am alive, and this
/// is what I am running" (R-BL6).
///
/// Deliberately cheap and mark-free. See `heartbeat`'s module doc for why this
/// is not folded into `running-version`.
async fn heartbeat_beat(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
    Json(body): Json<HeartbeatBody>,
) -> axum::response::Response {
    match heartbeat::record_beat(&st.pool, &id, body.running_version, body.ts_ns).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "id": id, "recorded": true }))).into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, "heartbeat write failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, format!("heartbeat: {e}"))
        }
    }
}

/// `GET /strategies/{id}/versions/{version}/risk-state` (#86). Absent state is
/// a 200 with nulls: "nothing recorded yet" is the normal state of a version
/// that has not traded, and a 404 would read like a routing failure.
async fn risk_state_get(
    State(st): State<StrategyRegistryState>,
    Path((id, version)): Path<(String, i32)>,
) -> axum::response::Response {
    match risk_state::get(&st.pool, &id, version).await {
        Ok(state) => {
            let state = state.unwrap_or(risk_state::RiskState {
                peak_equity: None,
                halted_at_ns: None,
                halt_reason: None,
            });
            (
                StatusCode::OK,
                Json(json!({
                    // A decimal STRING, never a JSON number (principle 4).
                    "peak_equity": state.peak_equity.map(|p| p.to_string()),
                    "halted_at_ns": state.halted_at_ns,
                    "halt_reason": state.halt_reason,
                })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, id, version, "risk-state read failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

#[derive(Deserialize)]
struct RiskPeakBody {
    /// Must be a decimal string; a JSON number is refused (principle 4).
    peak_equity: serde_json::Value,
}

async fn risk_state_peak(
    State(st): State<StrategyRegistryState>,
    Path((id, version)): Path<(String, i32)>,
    Json(body): Json<RiskPeakBody>,
) -> axum::response::Response {
    let Some(peak) = body
        .peak_equity
        .as_str()
        .and_then(|s| rust_decimal::Decimal::from_str_exact(s).ok())
    else {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "peak_equity must be a decimal string".into(),
        );
    };
    match risk_state::record_peak(&st.pool, &id, version, peak).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "recorded": true }))).into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, version, "risk-state peak write failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

#[derive(Deserialize)]
struct RiskHaltBody {
    ts_ns: i64,
    reason: String,
}

async fn risk_state_halt(
    State(st): State<StrategyRegistryState>,
    Path((id, version)): Path<(String, i32)>,
    Json(body): Json<RiskHaltBody>,
) -> axum::response::Response {
    match risk_state::record_halt(&st.pool, &id, version, body.ts_ns, &body.reason).await {
        Ok(()) => {
            tracing::warn!(id, version, reason = %body.reason, "strategy halt recorded");
            (StatusCode::OK, Json(json!({ "recorded": true }))).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, id, version, "risk-state halt write failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategy-fleet` — every activated strategy with its liveness and
/// halt, and every bot still reporting a version with no pointer (gap #31).
/// Read-only; it neither logs per row nor sets the drift gauge, which stay
/// `GET /strategies/drift`'s.
async fn strategy_fleet(State(st): State<StrategyRegistryState>) -> axum::response::Response {
    let stale = stale_after_secs();
    let grace = activation_grace_secs();
    match heartbeat::fleet(&st.pool, stale, grace).await {
        Ok(f) => Json(json!({
            "stale_after_secs": stale,
            "activation_grace_secs": grace,
            "active": f.active,
            "unactivated_running": f.unactivated_running,
        }))
        .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "fleet query failed");
            // Never an empty list: that would read as "nothing is running".
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategies/drift` — every strategy the registry says should be running
/// whose beats do not confirm it (R-BL6).
///
/// An empty list means "every active strategy is confirmed running", and it is
/// only allowed to mean that because the query enumerates from the POINTER
/// rather than from the heartbeats: a strategy that never beat still appears.
/// Enumerating heartbeats instead would make a never-deployed strategy silently
/// absent — which is the exact defect this endpoint exists to catch.
async fn strategy_drift(State(st): State<StrategyRegistryState>) -> axum::response::Response {
    let threshold = stale_after_secs();
    match heartbeat::drifted(&st.pool, threshold, activation_grace_secs()).await {
        Ok(rows) => {
            metrics::gauge!("strategy_drift_current").set(rows.len() as f64);
            for d in &rows {
                tracing::warn!(
                    strategy_id = %d.strategy_id,
                    active_version = d.active_version,
                    reported_version = ?d.reported_version,
                    kind = d.kind.as_str(),
                    "active strategy is not confirmed running"
                );
            }
            let body: Vec<_> = rows
                .iter()
                .map(|d| {
                    json!({
                        "strategy_id": d.strategy_id,
                        "active_version": d.active_version,
                        "reported_version": d.reported_version,
                        "last_beat_age_secs": d.last_beat_age_secs,
                        "kind": d.kind.as_str(),
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({ "stale_after_secs": threshold, "drifted": body })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "drift query failed");
            // A failed read is NOT "no drift". Returning an empty list here
            // would render as a green "all running" banner built on a database
            // error -- the same shape as the B5 Critical, where an empty list
            // with errors was printed as a safety claim.
            err(StatusCode::INTERNAL_SERVER_ERROR, format!("drift: {e}"))
        }
    }
}

/// `POST /strategies/{id}/running-version` — bot-runtime reports the version it
/// booted plus what it holds at the first bar close it saw.
///
/// core-api decides whether that is a handover; see `handover`'s module doc for
/// why the restart-≠-handover comparison lives there, server-side and
/// transactional, rather than in the reporting bot.
async fn running_version(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
    Json(body): Json<RunningVersionBody>,
) -> axum::response::Response {
    let Some(marks) = body.to_marks() else {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "qty and mark_px must be decimal strings".into(),
        );
    };
    match handover::record_running_version(&st.pool, &id, body.version, body.ts_ns, &marks).await {
        Ok(written) => {
            if written > 0 {
                tracing::info!(
                    id,
                    version = body.version,
                    handovers = written,
                    "strategy handover recorded"
                );
            }
            (
                StatusCode::OK,
                Json(json!({ "id": id, "version": body.version, "handovers_recorded": written })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, id, "record_running_version failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

#[derive(Deserialize)]
struct StatusQuery {
    status: Option<String>,
}

fn parse_status(raw: &str) -> Option<StrategyStatus> {
    match raw {
        "candidate" => Some(StrategyStatus::Candidate),
        "approved" => Some(StrategyStatus::Approved),
        "rejected" => Some(StrategyStatus::Rejected),
        "retired" => Some(StrategyStatus::Retired),
        _ => None,
    }
}

/// `GET /strategies?status=<s>` — list rows at that status. A missing or
/// unrecognized `status` query param is a 400 — the endpoint always filters;
/// there is no "list everything" mode in v1 (YAGNI).
async fn list(
    State(st): State<StrategyRegistryState>,
    Query(q): Query<StatusQuery>,
) -> axum::response::Response {
    let Some(status) = q.status.as_deref().and_then(parse_status) else {
        return err(
            StatusCode::BAD_REQUEST,
            "missing or unrecognized ?status= (candidate|approved|rejected|retired)".into(),
        );
    };
    match db::list_by_status(&st.pool, status).await {
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "list_by_status failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategies/{id}` — every version of `id`, newest first.
async fn get_one(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match db::get_by_id(&st.pool, &id).await {
        Ok(rows) if rows.is_empty() => err(StatusCode::NOT_FOUND, format!("unknown strategy {id}")),
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, "get_by_id failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

/// `GET /strategies/{id}/promotions` — every promotion attempt recorded
/// against `id`, newest first. An id with zero attempts (never promoted, or
/// unknown entirely) returns `[]`, NOT 404 — a strategy legitimately has no
/// promotion history until the first promotion attempt runs, and this
/// endpoint answers "what's the history" rather than "does this id exist"
/// (existence is `GET /strategies/{id}`'s job).
async fn list_promotions(
    State(st): State<StrategyRegistryState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match db::list_promotions(&st.pool, &id).await {
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, id, "list_promotions failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "internal".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status_recognizes_every_named_status() {
        assert_eq!(parse_status("candidate"), Some(StrategyStatus::Candidate));
        assert_eq!(parse_status("approved"), Some(StrategyStatus::Approved));
        assert_eq!(parse_status("rejected"), Some(StrategyStatus::Rejected));
        assert_eq!(parse_status("retired"), Some(StrategyStatus::Retired));
        assert_eq!(parse_status("bogus"), None);
    }

    /// R-BL5's hard constraint, stated as a test.
    ///
    /// Activation is gated on `require_admin`, deliberately a DIFFERENT guard
    /// from the rest of the registry. `guard::may_write` admits `ROLE_SERVICE`,
    /// and `agent-runner` holds that token — if activation shared it, the LLM
    /// pipeline could author → promote → activate into live execution with no
    /// human in the loop. That is principle #1 ("LLMs propose, deterministic
    /// systems execute") breached at its single most consequential point.
    ///
    /// This mounts the guard over a stub, so it pins the POLICY;
    /// `tests/strategy_registry_http_it.rs` pins the same property against the
    /// real merged `router()`, where the two guards actually have to coexist.
    #[tokio::test]
    async fn the_service_token_is_refused_at_activation_but_an_admin_is_not() {
        use axum::body::Body;
        use axum::http::Request as HttpRequest;
        use tower::ServiceExt;

        fn guarded() -> Router {
            Router::new()
                .route(
                    "/strategies/{id}/versions/{version}/activate",
                    post(|| async { StatusCode::OK }),
                )
                .route(
                    "/strategies/{id}/deactivate",
                    post(|| async { StatusCode::OK }),
                )
                .layer(axum::middleware::from_fn(
                    crate::admin::guard::require_admin,
                ))
        }

        fn as_role(uri: &str, role: &str) -> HttpRequest<Body> {
            let mut req = HttpRequest::builder()
                .method("POST")
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(crate::auth::session::AuthedUser {
                    username: "u".to_string(),
                    role: role.to_string(),
                    csrf_token: "t".to_string(),
                });
            req
        }

        for uri in [
            "/strategies/x/versions/1/activate",
            "/strategies/x/deactivate",
        ] {
            let resp = guarded()
                .oneshot(as_role(uri, crate::auth::session::ROLE_SERVICE))
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "the service token agent-runner holds must never reach {uri}"
            );

            let resp = guarded().oneshot(as_role(uri, "admin")).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "a human admin is the one principal that may reach {uri}"
            );
        }

        // And a trader, the R-BL1 principal, is refused as well.
        let resp = guarded()
            .oneshot(as_role("/strategies/x/versions/1/activate", "trader"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    /// Signed quantities and marks arrive as decimal STRINGS and parse exactly.
    /// A short reports a negative qty — that sign is what decides which side of
    /// the synthetic transfer pair closes and which opens.
    #[test]
    fn running_version_body_parses_signed_decimal_strings() {
        let body: RunningVersionBody = serde_json::from_str(
            r#"{"version":3,"ts_ns":1700000000000000000,"marks":[
                 {"instrument_id":"BTC-USD.X","qty":"0.5","mark_px":"65806.20"},
                 {"instrument_id":"AAPL.US","qty":"-10","mark_px":"212.5"}]}"#,
        )
        .unwrap();
        assert_eq!(body.version, 3);

        let marks = body
            .to_marks()
            .expect("both money fields are valid decimals");
        assert_eq!(
            marks[0].qty,
            "0.5".parse::<rust_decimal::Decimal>().unwrap()
        );
        assert_eq!(
            marks[1].qty,
            "-10".parse::<rust_decimal::Decimal>().unwrap()
        );
        assert_eq!(
            marks[1].mark_px,
            "212.5".parse::<rust_decimal::Decimal>().unwrap()
        );
    }

    /// Money is never a float: a JSON number for qty or mark is a malformed
    /// body, not something to coerce.
    #[test]
    fn a_json_number_for_money_is_rejected() {
        let parsed: Result<RunningVersionBody, _> = serde_json::from_str(
            r#"{"version":3,"ts_ns":1,"marks":[{"instrument_id":"X","qty":0.5,"mark_px":"1"}]}"#,
        );
        assert!(
            parsed.is_err(),
            "qty must be a decimal STRING on the wire, never a JSON number"
        );
    }

    /// An unparseable decimal fails the WHOLE report rather than dropping that
    /// position. Silently skipping it would leave its P&L attributed to the old
    /// version forever, with nothing recording that a transfer was lost.
    #[test]
    fn one_bad_mark_fails_the_whole_report_rather_than_dropping_a_position() {
        let body: RunningVersionBody = serde_json::from_str(
            r#"{"version":3,"ts_ns":1,"marks":[
                 {"instrument_id":"good","qty":"1","mark_px":"100"},
                 {"instrument_id":"bad","qty":"not-a-number","mark_px":"100"}]}"#,
        )
        .unwrap();
        assert!(body.to_marks().is_none());
    }

    /// A flat strategy reports no marks at all, which is legal — it still
    /// updates the running version, so the NEXT flip compares against the right
    /// baseline.
    #[test]
    fn a_report_with_no_marks_is_valid() {
        let body: RunningVersionBody = serde_json::from_str(r#"{"version":3,"ts_ns":1}"#).unwrap();
        assert_eq!(body.to_marks().unwrap().len(), 0);
    }

    #[test]
    fn spec_id_of_reads_the_v1_example_fixtures_id() {
        let v1_json = include_str!("../../../../contracts/schemas/examples/btc-reversion-v1.json");
        let v1 = contracts::spec::parse_any(v1_json).unwrap();
        assert_eq!(spec_id_of(&v1), "btc-reversion-v1");
    }

    #[test]
    fn drift_is_reserved_and_ids_that_merely_contain_it_are_not() {
        assert!(is_reserved_strategy_id("drift"));
        for id in ["drift-1", "btc-drift", "drifts", "btc-reversion-v1"] {
            assert!(!is_reserved_strategy_id(id), "{id}");
        }
    }

    /// `F-19`: every route under `/strategies/` must start its first segment
    /// with `{` (a parameter) unless it is built from a reserved segment.
    /// A static segment written as a literal (`"/strategies/<name>"`) would
    /// shadow a strategy of that id without `register` knowing.
    #[test]
    fn no_static_strategies_route_is_left_unreserved() {
        let src = include_str!("http.rs");
        let prefix = concat!("\"/strategies", "/");
        let mut seen = 0;
        for (at, _) in src.match_indices(".route(") {
            // The path may sit on the next line (rustfmt wraps long routes).
            let path = src[at + ".route(".len()..].trim_start();
            let Some(rest) = path.strip_prefix(prefix) else {
                continue;
            };
            seen += 1;
            assert!(
                rest.starts_with('{'),
                "a literal static segment under /strategies/ at byte {at}: \
                 build it from a RESERVED_STRATEGY_IDS entry instead"
            );
        }
        // The guard is reading the router, not matching nothing.
        assert!(seen >= 10, "found only {seen} /strategies/ routes");
    }
    /// A rejection must always carry its reason, and the submitter's claim
    /// must never be what is recorded.
    ///
    /// Live on 2026-08-14 `btc-1h-mean-reversion` v5 was stored rejected with
    /// `violations: []` beside a -2.695 Sharpe: the factory's own gate had
    /// passed it and submitted an empty array, and core-api's failing reasons
    /// were only logged. `backtest` was already protected this way; this pins
    /// the same treatment for `violations`.
    #[test]
    fn authoritative_violations_replace_the_submitters_and_keep_them_for_audit() {
        let mut report = serde_json::json!({
            "spec_id": "x",
            "violations": [],
            "backtest": { "sharpe": "9.9" }
        });

        record_authoritative_violations(
            &mut report,
            Some(vec![
                serde_json::json!({"SharpeBelowMin": {"recomputed": "-3.7", "min": "0", "enforce": true}}),
                serde_json::json!({"TooFewTrades": {"recomputed": 6, "min": 10, "enforce": true}}),
            ]),
        );

        assert_eq!(
            report["violations"],
            serde_json::json!([
                {"SharpeBelowMin": {"recomputed": "-3.7", "min": "0", "enforce": true}},
                {"TooFewTrades": {"recomputed": 6, "min": 10, "enforce": true}},
            ]),
            "stored violations must be core-api's own"
        );
        assert_eq!(
            report["claimed_violations"],
            serde_json::json!([]),
            "the submitter's array is preserved for audit, not discarded"
        );
    }

    /// An empty authoritative list is legitimate — a clean pass — and must not
    /// be confused with "nobody wrote one". The distinguishing signal is the
    /// verdict recorded alongside, not the emptiness of this array.
    /// `F-4`: core-api's own violations must land in the SAME shape the
    /// submitter's do — serde's externally-tagged object — not as
    /// `format!("{v:?}")` text.
    ///
    /// One `report->'violations'` array used to carry both, so every consumer
    /// had to branch on `jsonb_typeof` and the obvious query failed outright:
    /// `jsonb_object_keys` on the string form errors with "cannot call
    /// jsonb_object_keys on a scalar". The authoritative entries are the only
    /// record of why a submission was rejected, so they are the worst half to
    /// have unqueryable.
    #[test]
    fn core_apis_own_violations_serialize_like_the_submitters() {
        let ours = promotion::check::Violation::TooFewTrades {
            recomputed: 6,
            min: 10,
            enforce: true,
        };
        let value = serde_json::to_value(ours).expect("Violation is Serialize");

        assert!(
            value.is_object(),
            "must be an object, not Debug text: {value}"
        );
        assert_eq!(
            value,
            serde_json::json!({"TooFewTrades": {"recomputed": 6, "min": 10, "enforce": true}}),
        );

        let mut report = serde_json::json!({ "violations": [] });
        record_authoritative_violations(&mut report, Some(vec![value]));
        assert!(
            report["violations"][0].is_object(),
            "the stored array must hold objects"
        );
    }

    /// DECISIONS 23: the activation hold names exactly the symbols outside
    /// the registry; a registry spec, a screen universe or an unparseable
    /// spec names none.
    #[test]
    fn the_activation_hold_names_only_symbols_outside_the_registry() {
        let v1: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../contracts/schemas/examples/btc-reversion-v1.json"
        ))
        .unwrap();
        let with = |asset_class: &str, symbols: serde_json::Value| {
            let mut s = v1.clone();
            s["universe"]["asset_class"] = json!(asset_class);
            s["universe"]["symbols"] = symbols;
            s
        };
        assert_eq!(
            outside_registry(&with("us_equity", json!(["NVDA.US"]))),
            vec!["NVDA.US".to_string()]
        );
        assert!(outside_registry(&with("us_equity", json!(["AAPL.US"]))).is_empty());
        assert!(
            outside_registry(&v1).is_empty(),
            "the example trades BTC-USD.X"
        );
        assert!(outside_registry(&json!({"not": "a spec"})).is_empty());
    }

    /// An outcome that is not a run — no bars, or the run itself failed — is
    /// also a reason a pass was refused, and it goes into the same array. It
    /// gets the same externally-tagged object shape rather than a bare string,
    /// so the array has exactly one shape end to end.
    #[test]
    fn a_non_run_outcome_is_recorded_as_an_object_too() {
        let outcome = backtest_gate::BacktestOutcome::InsufficientBars {
            found: 0,
            required: 500,
            span: None,
        };
        let value = outcome
            .as_violation_value()
            .expect("a non-run outcome always has a reason");
        assert_eq!(
            value,
            serde_json::json!({"InsufficientBars": {"found": 0, "required": 500}}),
        );

        let ran = backtest_gate::BacktestOutcome::Unavailable("boom".into());
        assert_eq!(
            ran.as_violation_value(),
            Some(serde_json::json!({"BacktestUnavailable": {"code": "backtest_unavailable"}})),
            "the stable code, never the raw error text"
        );
    }

    #[test]
    fn a_clean_pass_records_an_empty_authoritative_list() {
        let mut report = serde_json::json!({ "violations": ["StaleClaim"] });
        record_authoritative_violations(&mut report, Some(vec![]));
        assert_eq!(report["violations"], serde_json::json!([]));
        assert_eq!(
            report["claimed_violations"],
            serde_json::json!(["StaleClaim"])
        );
    }

    /// The trap this exists to close: two versions of one lineage that are
    /// different strategies. v4 used a 360-bar lookback, v5 used 120 — the
    /// fingerprints must differ, or their metrics get read as a trend.
    #[test]
    fn specs_differing_only_in_a_parameter_fingerprint_differently() {
        let v4 = serde_json::json!({
            "id": "btc-1h-mean-reversion",
            "signals": [{"id": "zscore_dip", "type": "zscore_reversion", "lookback_bars": 360}],
            "schedule": {"timeframe": "1h"}
        });
        let v5 = serde_json::json!({
            "id": "btc-1h-mean-reversion",
            "signals": [{"id": "zscore_dip", "type": "zscore_reversion", "lookback_bars": 120}],
            "schedule": {"timeframe": "1h"}
        });

        let mut a = serde_json::json!({});
        let mut b = serde_json::json!({});
        record_spec_identity(&mut a, &v4);
        record_spec_identity(&mut b, &v5);

        assert_ne!(
            a["spec_fingerprint"], b["spec_fingerprint"],
            "a changed parameter must be visible across versions"
        );
        // And the summary must say WHAT changed, not merely that it did.
        assert!(
            a["spec_summary"]["signals"]
                .as_str()
                .unwrap()
                .contains("lookback_bars=360"),
            "got {}",
            a["spec_summary"]["signals"]
        );
        assert!(b["spec_summary"]["signals"]
            .as_str()
            .unwrap()
            .contains("lookback_bars=120"));
    }

    /// An identical spec must fingerprint identically even if its keys were
    /// written in a different order — otherwise "the spec changed" fires on
    /// every re-serialisation and the signal becomes noise.
    #[test]
    fn key_order_does_not_affect_the_fingerprint() {
        let a = serde_json::json!({"id": "x", "schedule": {"timeframe": "1h"}});
        let b = serde_json::json!({"schedule": {"timeframe": "1h"}, "id": "x"});
        let (mut ra, mut rb) = (serde_json::json!({}), serde_json::json!({}));
        record_spec_identity(&mut ra, &a);
        record_spec_identity(&mut rb, &b);
        assert_eq!(ra["spec_fingerprint"], rb["spec_fingerprint"]);
    }
    /// The regression this guards. core-api trusts a submitted `Fail` and does
    /// not run its own backtest for one, so its authoritative list is empty
    /// while the submitter's holds the only reasons in existence. Writing the
    /// empty list over them produced `violations: []` beside a rejection —
    /// worse than doing nothing at all.
    /// The safety property that makes verifying every promotion safe: core-api
    /// may refuse what the submitter passed, and can never approve what the
    /// submitter failed.
    #[test]
    fn our_verification_can_refuse_a_claimed_pass_but_never_approve_a_claimed_fail() {
        // Both agree it passes — the only way to Pass.
        assert_eq!(combine_verdict(Verdict::Pass, true), Verdict::Pass);
        // We refuse what they passed. This is the direction core-api is allowed
        // to move a verdict.
        assert_eq!(combine_verdict(Verdict::Pass, false), Verdict::Fail);
        // They failed it. Our own backtest passing must NOT rescue it — the
        // submitter may be failing on evidence we do not model.
        assert_eq!(combine_verdict(Verdict::Fail, true), Verdict::Fail);
        assert_eq!(combine_verdict(Verdict::Fail, false), Verdict::Fail);
    }

    /// Regression guard for the skip. A submitted `Fail` used to mean core-api
    /// ran nothing, so the verdict was decided entirely by `from_report` and
    /// our own measurement could not participate. It participates now — it
    /// simply cannot participate in the approving direction.
    #[test]
    fn a_claimed_fail_no_longer_makes_our_own_result_irrelevant_to_what_is_recorded() {
        // The verdict is the same either way...
        assert_eq!(
            combine_verdict(Verdict::Fail, true),
            combine_verdict(Verdict::Fail, false)
        );
        // ...which is exactly why the VERDICT was never the problem. What the
        // skip cost was the measurement behind it, asserted in
        // `an_unverified_backtest_is_moved_out_of_the_ranked_field` and by the
        // handler now always calling `recompute_via_env`.
    }

    /// The leaderboard ranks on `report->'backtest'`, so a number left there
    /// asserts that THIS platform measured it. On the skip path core-api runs
    /// no backtest, and the submitter's number used to stay put and make that
    /// assertion on its behalf.
    ///
    /// Live on 2026-08-17: `soxl-long-only` v7 was stored as 4 trades at Sharpe
    /// +3.53. The gate's own recompute on the same spec gives 151 trades at
    /// Sharpe -0.63 — the stored pair came from the factory's 30-day window and
    /// nothing in the row distinguished it from a verified one.
    #[test]
    fn an_unverified_backtest_is_moved_out_of_the_ranked_field() {
        let mut report = serde_json::json!({
            "backtest": { "sharpe": "3.53", "num_trades": 4 },
            "violations": [],
        });

        move_unverified_backtest_aside(&mut report);

        assert!(
            report.get("backtest").is_none(),
            "an unverified backtest must not remain in the field the leaderboard ranks on"
        );
        assert_eq!(
            report["claimed_backtest"],
            serde_json::json!({ "sharpe": "3.53", "num_trades": 4 }),
            "the claim is kept for audit, not discarded"
        );
    }

    /// Idempotent, and safe on a report that never carried one — the skip path
    /// runs before anything guarantees the key exists.
    #[test]
    fn moving_an_absent_backtest_aside_is_a_no_op() {
        let mut report = serde_json::json!({ "violations": [] });
        move_unverified_backtest_aside(&mut report);
        assert!(report.get("backtest").is_none());
        assert!(
            report.get("claimed_backtest").is_none(),
            "no claim existed, so none should be invented"
        );
    }

    #[test]
    fn an_empty_authoritative_list_never_erases_the_only_reasons_we_have() {
        let mut report = serde_json::json!({
            "violations": [{"SharpeBelowMin": {"recomputed": "-2.8"}}]
        });

        // `None` = core-api never evaluated this one.
        record_authoritative_violations(&mut report, None);

        assert_eq!(
            report["violations"],
            serde_json::json!([{"SharpeBelowMin": {"recomputed": "-2.8"}}]),
            "a rejection must never end up with an empty violations array"
        );
        assert_eq!(report["claimed_violations"], report["violations"]);
    }
}
