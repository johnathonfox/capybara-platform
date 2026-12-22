//! Postgres-gated `/strategies` HTTP integration via tower oneshot. Run with a
//! throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test strategy_registry_http_it -- --ignored`.

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use core_api::auth::session::{AuthedUser, ROLE_SERVICE};
use core_api::strategy_registry::{router, StrategyRegistryState};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    // Every table with a foreign key into `strategies` must be named here.
    // Postgres refuses to truncate a referenced table otherwise, and R-BL5's
    // `strategy_active_versions` added a second referencing table and
    // DECISIONS 22's `strategy_brief_runs` a third. Listed
    // explicitly rather than `TRUNCATE ... CASCADE`: CASCADE would silently
    // extend to whatever gets added next, and a fixture that quietly wipes a
    // table nobody listed is how a test starts passing for the wrong reason.
    sqlx::query(
        "TRUNCATE strategy_promotions, strategy_active_versions, strategy_brief_runs, strategies",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

/// Like `pool()` but WITHOUT the table-wide `TRUNCATE` — `SUBMIT_TEST_URL`
/// points at the shared local `capybara-pg` container, so the promotions
/// tests below (which run alongside this file's TRUNCATE-based tests) must
/// not wipe rows those tests are mid-use of. Run this file's `--ignored`
/// tests with `--test-threads=1`: a concurrent `TRUNCATE` from another test
/// in this file can otherwise delete a row before a `pool_no_truncate` test
/// reads it back (observed directly while verifying this suite).
async fn pool_no_truncate() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A strategy id that can't collide with another test or a manual run:
/// `prefix` + current nanosecond timestamp.
fn unique_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

/// Deletes only `id`'s own rows (promotions first, for the FK) — never a
/// table-wide `TRUNCATE`.
async fn cleanup_id(pool: &sqlx::PgPool, id: &str) {
    sqlx::query("DELETE FROM strategy_promotions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

/// A promotion report that is a genuine gauntlet output for the example spec.
///
/// R-BL4: core-api now recomputes the geometry from the **stored** spec and
/// refuses a report whose `recomputed` block does not match. A bare
/// `{"verdict": "Pass"}` — what these tests used to post — is no longer a
/// promotion at all, so every test that expects one to be *recorded* has to
/// send a real one.
fn honest_report(verdict: &str) -> serde_json::Value {
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let spec = contracts::spec::parse_any(v1_json).unwrap();
    let recomputed = promotion::geometry::recompute(&spec);
    serde_json::json!({
        "verdict": verdict,
        "recomputed": serde_json::to_value(recomputed).unwrap(),
    })
}

/// POST as a legitimate **writer**.
///
/// In production `require_auth` runs first and injects `AuthedUser`; these
/// tests drive `router()` directly, so they must inject it themselves or
/// `guard::require_registry_writer` refuses every write with 403. The role
/// used is the one `require_auth` synthesizes for a valid `BOT_SERVICE_TOKEN`
/// — the same principal `agent-runner` and `tools/promote --submit` present.
async fn post_json(
    app: &axum::Router,
    uri: &str,
    v: serde_json::Value,
) -> axum::response::Response {
    post_json_as(app, uri, v, Some(ROLE_SERVICE)).await
}

/// POST as `role`, or as no authenticated principal at all when `None`.
/// Separated from [`post_json`] so the gate's own tests can drive the same
/// real router that every other test in this file uses.
async fn post_json_as(
    app: &axum::Router,
    uri: &str,
    v: serde_json::Value,
    role: Option<&str>,
) -> axum::response::Response {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&v).unwrap()))
        .unwrap();
    if let Some(role) = role {
        req.extensions_mut().insert(AuthedUser {
            username: "it".to_string(),
            role: role.to_string(),
            csrf_token: String::new(),
        });
    }
    app.clone().oneshot(req).await.unwrap()
}

async fn get(app: &axum::Router, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

/// Carry-forward from Task 6: promoting a NONEXISTENT `(id, version)` must be
/// a clean 404, never a raw 500 from the `strategy_promotions` foreign-key
/// violation. This is the primary assertion this file exists to make.
#[tokio::test]
#[ignore]
async fn promoting_a_nonexistent_strategy_version_is_404_not_500() {
    let pool = pool().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    let resp = post_json(
        &app,
        "/strategies/does-not-exist/versions/1/promotion",
        serde_json::json!({"verdict": "Pass"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// Same carry-forward case, but for a real strategy id at the WRONG version —
/// isolates the version-scoping half of the existence check (not just an
/// unknown id).
#[tokio::test]
#[ignore]
async fn promoting_a_known_id_at_an_unregistered_version_is_404_not_500() {
    let pool = pool().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = body["id"].as_str().unwrap().to_string();

    // version 999 was never registered for this id
    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/999/promotion"),
        serde_json::json!({"verdict": "Pass"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore]
async fn register_bad_spec_is_422_not_500() {
    let pool = pool().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    let resp = post_json(&app, "/strategies", serde_json::json!({"nonsense": true})).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

/// `F-19`: `GET /strategies/drift` is a route, so a strategy registered as
/// `drift` could never be read by id. `register` refuses it with nothing
/// stored. Before the fix it was 201 and the row existed.
#[tokio::test]
#[ignore]
async fn register_refuses_an_id_that_is_a_route_under_strategies() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });
    let rows = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM strategies WHERE id = 'drift'")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(rows().await, 0, "a drift row already exists");

    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::json!("drift");
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        body["error"].as_str().unwrap().starts_with("reserved_id:"),
        "{body}"
    );
    assert_eq!(rows().await, 0, "the refused spec was stored");
}

#[tokio::test]
#[ignore]
async fn register_then_list_then_get_then_promote_full_flow() {
    let pool = pool().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();

    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = body["id"].as_str().unwrap().to_string();
    let version = body["version"].as_i64().unwrap();

    let resp = get(&app, "/strategies?status=candidate").await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = get(&app, &format!("/strategies/{id}")).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = get(&app, "/strategies").await; // missing ?status= -> 400
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = get(&app, "/strategies/unknown-id").await; // unknown id -> 404
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/{version}/promotion"),
        honest_report("Pass"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // R-BL4 second half: a submitted `Pass` no longer approves on its own.
    // core-api runs its OWN backtest, and this test environment has no
    // marketdata database, so the outcome is `backtest_unavailable` -- which
    // does NOT permit a pass. The strategy therefore lands `rejected`, not
    // `approved`.
    //
    // That is the fail-closed contract, asserted deliberately rather than
    // worked around: "we could not establish that it passes" must never read
    // as "it passes". The approve path is exercised against real seeded bars
    // in docs/verification/2026-08-02-rbl4-promotion-gate.md instead, because
    // it needs a populated `md_bars_1m`, which this suite has no way to build.
    let resp = get(&app, "/strategies?status=approved").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        rows.as_array().unwrap().len(),
        0,
        "without verifiable bars, nothing may reach `approved`"
    );

    let resp = get(&app, "/strategies?status=rejected").await;
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);

    // malformed report (no verdict) -> 422, not registry-level rejection
    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/{version}/promotion"),
        serde_json::json!({"no_verdict_here": true}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

/// A strategy that was just registered but never promoted has an empty
/// promotion history — `[]`, not 404.
#[tokio::test]
#[ignore]
async fn get_promotions_returns_empty_array_for_a_strategy_with_no_promotion_attempts() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });

    let id = unique_id("it-http-promotions-empty");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::Value::String(id.clone());
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let resp = get(&app, &format!("/strategies/{id}/promotions")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 0);

    cleanup_id(&pool, &id).await;
}

/// A Pass and a Fail promotion both come back through the HTTP surface,
/// newest first, with the real serde-flattened `PromotionReport` wire shape
/// (violations as externally-tagged single-key objects) intact.
#[tokio::test]
#[ignore]
async fn get_promotions_returns_pass_and_fail_rows_newest_first() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });

    let id = unique_id("it-http-promotions-full");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::Value::String(id.clone());
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/1/promotion"),
        honest_report("Pass"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/1/promotion"),
        {
            // A real Fail report: honest geometry, plus the violations the
            // submitter's own gauntlet recorded. core-api trusts the Fail
            // (see `gate`'s asymmetry) but still requires the `recomputed`
            // block to match the stored spec.
            let mut r = honest_report("Fail");
            r["spec_id"] = serde_json::json!(id);
            r["violations"] = serde_json::json!([
                {"StatedNeqRecomputed": {"metric": "RiskReward", "stated": "2.5", "recomputed": "1.37", "enforce": true}}
            ]);
            r
        },
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = get(&app, &format!("/strategies/{id}/promotions")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["verdict"], "Fail"); // newest first

    // This used to assert the SUBMITTER's violation at index 0
    // (`StatedNeqRecomputed`/`RiskReward`) and had been reading `Null` since
    // `F-4` (`6fc9ee6`), unseen because the test is `#[ignore]`d and nothing
    // ran the ignored suite until CI's `integration` job existed.
    //
    // What actually happens is a MOVE, not a drop: core-api replaces
    // `violations` with its own authoritative ones -- here a lone
    // `BacktestUnavailable`, this environment having no marketdata -- and
    // preserves the submitter's array under `claimed_violations`, exactly as
    // it does for `backtest`/`claimed_backtest`. Both halves are asserted
    // below, because the audit trail CLAUDE.md's "never trust model-stated
    // numbers" rule depends on is the PAIR: what we measured beside what was
    // claimed. Asserting only the first half is what let `F-13` be filed
    // against a defect that was not there.
    let violations = rows[0]["report"]["violations"]
        .as_array()
        .expect("violations must be an array");
    assert!(
        violations
            .iter()
            .any(|v| v["BacktestUnavailable"]["code"] == "backtest_unavailable"),
        "core-api's own authoritative violation must be recorded: {violations:?}"
    );
    // `F-13`. The submitter's own violation is the record of what the agent
    // asserted; comparing stated against recomputed after the fact is
    // impossible once it is gone, so its survival is a property worth a test
    // rather than a comment. It must be the submitter's array VERBATIM -- not
    // merely present -- because a partial copy would pass a weaker assertion
    // while losing the very fields (`stated`, `recomputed`) the comparison
    // reads.
    assert_eq!(
        rows[0]["report"]["claimed_violations"],
        serde_json::json!([
            {"StatedNeqRecomputed": {"metric": "RiskReward", "stated": "2.5", "recomputed": "1.37", "enforce": true}}
        ]),
        "the submitter's claimed violations must survive verbatim beside ours"
    );
    // Both rows read `Fail`: the first submission proposed `Pass`, but with no
    // marketdata in this environment core-api's own backtest is
    // `backtest_unavailable`, which does not permit a pass (R-BL4). The row is
    // still *recorded* -- a refused verdict is history worth keeping -- which
    // is why there are two rows rather than one.
    assert_eq!(rows[1]["verdict"], "Fail");

    cleanup_id(&pool, &id).await;
}

/// An id that was never registered at all is also `[]`, not 404 — mirrors
/// `list_by_status`'s "always answer, filter can be empty" convention rather
/// than `get_by_id`'s "existence check" convention.
#[tokio::test]
#[ignore]
async fn get_promotions_for_an_unknown_id_is_an_empty_array_not_404() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    let resp = get(
        &app,
        "/strategies/definitely-unknown-strategy-id/promotions",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 0);
}

// ---------------------------------------------------------------------------
// The write gate (R-BL1), asserted against the real merged router.
//
// `router()` builds a gated write Router and an ungated read Router and merges
// them, which relies on axum merging the two `MethodRouter`s for the shared
// `/strategies` path while each method keeps its own layers. That is true, but
// it compiles either way and a mistake would silently either leave writes open
// or take reads down. These three tests pin it end to end.
// ---------------------------------------------------------------------------

/// The finding itself: an ordinary authenticated human — a real session, just
/// not an admin — must not be able to register a strategy.
#[tokio::test]
#[ignore]
async fn a_non_admin_human_session_cannot_register_a_strategy() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    // A genuinely valid spec, so the 403 cannot be mistaken for a 422: this
    // request would have been CREATED had the caller been a writer.
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    let resp = post_json_as(&app, "/strategies", spec, Some("trader")).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// The sharper half of R-BL1: forging a *verdict*. A `trader` POSTing
/// `{"verdict": "Pass"}` is what would flip a strategy to `approved` while
/// bypassing `crates/promotion` entirely.
///
/// The version is deliberately one that does not exist. Before the gate this
/// returned 404 (the existence check ran); it must now be 403, which proves
/// the refusal happens **before** the handler touches the database at all.
#[tokio::test]
#[ignore]
async fn a_non_admin_human_session_cannot_forge_a_promotion_verdict() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    let resp = post_json_as(
        &app,
        "/strategies/definitely-unknown-strategy-id/versions/1/promotion",
        serde_json::json!({ "verdict": "Pass" }),
        Some("trader"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a forged verdict must be refused by the gate before the handler runs"
    );
}

/// R-BL4, end to end through the real router: the service token is a
/// legitimate *writer* (R-BL1's gate lets it through) and it is still refused
/// when what it submits is not a gauntlet output.
///
/// This is the pairing that matters — `a_non_admin_human_session_cannot_forge_a_promotion_verdict`
/// above proves the wrong *principal* is stopped; this proves the right
/// principal cannot assert whatever it likes. Together they are the whole of
/// R-BL1 + R-BL4's closed half.
#[tokio::test]
#[ignore]
async fn a_service_token_cannot_forge_a_promotion_verdict_either() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });

    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    let id = unique_id("rbl4");
    spec["id"] = serde_json::json!(id);
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    // A bare hand-written Pass -- exactly what R-BL4 describes.
    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/1/promotion"),
        serde_json::json!({ "verdict": "Pass" }),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "a report with no recomputed block is not a gauntlet output"
    );

    // And the strategy must NOT have been approved by the attempt.
    let resp = get(&app, &format!("/strategies/{id}")).await;
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        rows[0]["status"], "candidate",
        "a refused promotion must leave the status untouched"
    );

    cleanup_id(&pool, &id).await;
}

// ---------------------------------------------------------------------------
// The ACTIVATION gate (R-BL5), asserted against the real merged router.
//
// `router()` now merges THREE sub-routers with two different guards. The unit
// test in `http.rs` mounts `require_admin` over a stub and pins the policy;
// these pin that the assembly actually delivers it -- that activation did not
// inherit `may_write`, that register did not inherit `require_admin`, and that
// the pointer READ stayed open to the service token bot-runtime polls with.
// Every one of those compiles whether or not it is true.
// ---------------------------------------------------------------------------

/// THE R-BL5 constraint, end to end. The service token is a legitimate registry
/// **writer** -- it registers strategies and submits promotions -- and it must
/// still be refused at activation, because `agent-runner` holds that same token
/// and would otherwise be able to author → promote → activate into live
/// execution with no human in the loop.
///
/// Both halves are asserted in one test on purpose: "service is refused here"
/// is only meaningful beside "service is admitted there". A router that 403'd
/// everything would pass the first assertion alone.
#[tokio::test]
#[ignore]
async fn the_service_token_may_register_but_may_not_activate() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });

    let id = unique_id("rbl5-guard");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::json!(id);

    // Admitted: registering is what the service token is FOR.
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "the service token must keep working as a registry writer"
    );

    // Refused: activation is a different guard entirely.
    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/versions/1/activate"),
        serde_json::json!({}),
        Some(ROLE_SERVICE),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "agent-runner's token must never reach activation (principle #1)"
    );

    // Deactivation too -- stopping a strategy is as administrative as starting
    // one, and a service principal that could deactivate could halt trading.
    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/deactivate"),
        serde_json::json!({}),
        Some(ROLE_SERVICE),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // And nothing was activated by the attempt.
    let resp = get(&app, &format!("/strategies/{id}/active")).await;
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body["version"],
        serde_json::Value::Null,
        "a refused activation must leave the pointer unset"
    );

    cleanup_id(&pool, &id).await;
}

/// An admin passes the guard and then hits the *approval* rule: a freshly
/// registered strategy is `candidate`, so activating it is a **409**, not a
/// silent success. Without this, activation would be a way around the promotion
/// gauntlet R-BL4 exists to enforce.
///
/// A nonexistent version is a **404** rather than 409, so an operator can tell
/// "you typed the wrong version" from "that version has not passed".
#[tokio::test]
#[ignore]
async fn an_admin_cannot_activate_a_version_that_is_not_approved() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });

    let id = unique_id("rbl5-approval");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::json!(id);
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Candidate -> 409. The admin passed the guard; the POLICY refused.
    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/versions/1/activate"),
        serde_json::json!({}),
        Some("admin"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::CONFLICT,
        "a candidate has not been through the gauntlet and must not be activatable"
    );

    // Unknown version -> 404, distinguishable from the 409 above.
    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/versions/999/activate"),
        serde_json::json!({}),
        Some("admin"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Approved by direct SQL: the promotion gauntlet needs seeded bars this
    // suite has no way to build (see the full-flow test above, which asserts
    // that nothing reaches `approved` without them), and what is under test
    // here is the ACTIVATION rule, not how a version came to be approved.
    sqlx::query("UPDATE strategies SET status = 1 WHERE id = $1 AND version = 1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();

    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/versions/1/activate"),
        serde_json::json!({}),
        Some("admin"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = get(&app, &format!("/strategies/{id}/active")).await;
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["version"], 1);

    // Deactivate returns the pointer to null, and is idempotent: a second call
    // still succeeds, reporting that there was nothing to remove.
    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/deactivate"),
        serde_json::json!({}),
        Some("admin"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["was_active"], true);

    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/deactivate"),
        serde_json::json!({}),
        Some("admin"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body["was_active"], false,
        "deactivate is idempotent and says which case it was"
    );

    sqlx::query("DELETE FROM strategy_activation_events WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    cleanup_id(&pool, &id).await;
}

/// `GET /strategies/{id}/active` must NOT have inherited the admin guard:
/// `bot-runtime` polls it with its service token, and a 403 there would leave
/// every bot permanently idle while the pointer said otherwise.
///
/// It must also never 404 — an unknown id answers `{"version": null}`, so the
/// poller can tell *idle* from *the request failed*. Collapsing those would
/// make a core-api outage indistinguishable from a deliberate deactivation.
#[tokio::test]
#[ignore]
async fn the_active_pointer_read_is_open_and_answers_null_for_an_unknown_id() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    let resp = get(&app, "/strategies/definitely-unknown-strategy-id/active").await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "the pointer read must stay open -- bot-runtime polls it"
    );
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body["version"],
        serde_json::Value::Null,
        "unknown id answers null, never 404 -- idle must not look like failure"
    );
}

/// The regression guard in the other direction: the gate must **not** have
/// caught the reads. web-ui's `/factory` screens are plain human sessions and
/// would go blank if this ever 403'd. Driven with no principal at all, which
/// is strictly weaker than the `trader` session those screens actually carry —
/// so a pass here covers them.
#[tokio::test]
#[ignore]
async fn the_read_routes_are_not_gated_by_the_write_guard() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });

    for uri in [
        "/strategies?status=approved",
        "/strategies/definitely-unknown-strategy-id/promotions",
        "/strategy-fleet",
    ] {
        let resp = get(&app, uri).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "GET {uri} must stay readable without a writer principal"
        );
    }

    // 404 rather than 200, but the point is the same: it reached the handler.
    let resp = get(&app, "/strategies/definitely-unknown-strategy-id").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Gap #31: the fleet route lives outside `/strategies/{id}`, so an id
    // spelled `active` or `fleet` still reaches `get_one` (404 for an unknown
    // id, not a fleet body).
    for id in ["active", "fleet"] {
        let resp = get(&app, &format!("/strategies/{id}")).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{id}");
    }
}

/// An extended-sessions spec is activatable: its entries and exits may go out
/// in the extended sessions, an entry as an extended-hours limit whose stop is
/// placed once it fills (`submit::http::route_entry_to_extended_session`,
/// bot-runtime `sink::entry_protection`). This asserts the grant; the
/// routing is tested where it lives.
///
/// Approved by direct SQL for the same reason the test above does it: what is
/// under test is the SESSION rule, not how a version came to be approved.
#[tokio::test]
#[ignore]
async fn an_extended_sessions_spec_can_be_activated() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });

    let id = unique_id("f3-extended");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::json!(id);
    // us_equity, because sessions only mean anything for equities.
    spec["universe"]["asset_class"] = serde_json::json!("us_equity");
    spec["universe"]["symbols"] = serde_json::json!(["AAPL.US"]);
    spec["schedule"]["sessions"] = serde_json::json!("extended");

    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "authoring an extended spec is allowed — it is running one that is not"
    );

    sqlx::query("UPDATE strategies SET status = 1 WHERE id = $1 AND version = 1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();

    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/versions/1/activate"),
        serde_json::json!({}),
        Some("admin"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "an approved extended-sessions spec activates; the entry restriction \
         lives in the runtime, not in this gate"
    );

    let resp = get(&app, &format!("/strategies/{id}/active")).await;
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["version"], 1, "the pointer must actually be written");
}

/// The control: the identical flow on a REGULAR spec activates. Without this,
/// the test above would pass against a handler that refused everything.
#[tokio::test]
#[ignore]
async fn a_regular_sessions_equity_spec_still_activates() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });

    let id = unique_id("f3-regular");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::json!(id);
    spec["universe"]["asset_class"] = serde_json::json!("us_equity");
    spec["universe"]["symbols"] = serde_json::json!(["AAPL.US"]);
    // No `sessions` key at all — the shape every spec written so far has.

    assert_eq!(
        post_json(&app, "/strategies", spec).await.status(),
        StatusCode::CREATED
    );
    sqlx::query("UPDATE strategies SET status = 1 WHERE id = $1 AND version = 1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();

    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/versions/1/activate"),
        serde_json::json!({}),
        Some("admin"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a spec that never mentions sessions must be unaffected by this rule"
    );
}

/// DECISIONS 23: a version trading a stock outside the registry is authored
/// and approved like any other, but it is not activated while bots cannot
/// trade followed equities here (`BOT_FOLLOWED_EQUITIES` off); with it on, it
/// activates. Approved by direct SQL, as above: the rule under test is the
/// activation hold, not the gate.
#[tokio::test]
#[ignore]
async fn a_followed_equity_spec_activates_only_where_bots_may_trade_it() {
    let pool = pool_no_truncate().await;
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    for armed in [false, true] {
        let app = router(StrategyRegistryState {
            pool: pool.clone(),
            bot_followed_equities: armed,
        });
        let id = unique_id("followed-activate");
        let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
        spec["id"] = serde_json::json!(id);
        spec["universe"]["asset_class"] = serde_json::json!("us_equity");
        spec["universe"]["symbols"] = serde_json::json!(["NVDA.US"]);
        assert_eq!(
            post_json(&app, "/strategies", spec).await.status(),
            StatusCode::CREATED,
            "authoring on a followed equity is allowed"
        );
        sqlx::query("UPDATE strategies SET status = 1 WHERE id = $1 AND version = 1")
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
        let resp = post_json_as(
            &app,
            &format!("/strategies/{id}/versions/1/activate"),
            serde_json::json!({}),
            Some("admin"),
        )
        .await;
        let status = resp.status();
        let body = json_body(resp).await;
        let active = json_body(get(&app, &format!("/strategies/{id}/active")).await).await;
        if armed {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(active["version"], 1);
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            let msg = body["error"].as_str().unwrap();
            assert!(
                msg.contains("NVDA.US") && msg.contains("bots cannot trade"),
                "{msg}"
            );
            assert_eq!(
                active["version"],
                serde_json::Value::Null,
                "nothing was activated"
            );
        }
    }
}

// --- #86: kill-switch state over HTTP ---

async fn json_body(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

/// bot-runtime (the service principal) reports its peak and a halt, and reads
/// them back on boot. Money travels as decimal strings; the peak never drops.
#[tokio::test]
#[ignore]
async fn the_service_principal_persists_and_reads_back_kill_switch_state() {
    let pool = pool().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });
    let id = format!(
        "risk-http-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let base = format!("/strategies/{id}/versions/7/risk-state");

    let fresh = json_body(get(&app, &base).await).await;
    assert_eq!(fresh["peak_equity"], serde_json::Value::Null, "{fresh}");
    assert_eq!(fresh["halted_at_ns"], serde_json::Value::Null, "{fresh}");

    for peak in ["100000.25", "90000"] {
        let resp = post_json(
            &app,
            &format!("{base}/peak"),
            serde_json::json!({ "peak_equity": peak }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }
    let resp = post_json(
        &app,
        &format!("{base}/halt"),
        serde_json::json!({ "ts_ns": 42, "reason": "max_drawdown" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let got = json_body(get(&app, &base).await).await;
    assert_eq!(got["peak_equity"], "100000.25", "{got}");
    assert_eq!(got["halted_at_ns"], 42, "{got}");
    assert_eq!(got["halt_reason"], "max_drawdown", "{got}");
}

#[tokio::test]
#[ignore]
async fn kill_switch_state_writes_refuse_anonymous_callers_and_float_money() {
    let pool = pool().await;
    let app = router(StrategyRegistryState {
        pool,
        bot_followed_equities: false,
    });
    let uri = "/strategies/risk-guard/versions/1/risk-state/peak";

    let anon = post_json_as(&app, uri, serde_json::json!({ "peak_equity": "1" }), None).await;
    assert_eq!(anon.status(), StatusCode::FORBIDDEN);

    let float = post_json(&app, uri, serde_json::json!({ "peak_equity": 100000.5 })).await;
    assert_eq!(float.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

/// #97. A promotion against the ACTIVE version used to run and record its
/// verdict: a `Fail` flipped `strategies.status` to rejected while
/// `strategy_active_versions` kept pointing at it, so the version went on
/// trading as "rejected", and an admin could not re-activate it (409) to
/// recover. The gate's backtest window moves with the clock, so re-running
/// `tools/promote --submit` on a healthy active version is enough to get
/// there. Now refused with 409 and nothing is recorded: the status of what
/// is running does not move while it runs. Deactivate first to re-gate.
#[tokio::test]
#[ignore]
async fn promoting_the_active_version_is_refused_and_changes_nothing() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });

    let id = unique_id("i97-active");
    let v1_json = include_str!("../../../contracts/schemas/examples/btc-reversion-v1.json");
    let mut spec: serde_json::Value = serde_json::from_str(v1_json).unwrap();
    spec["id"] = serde_json::json!(id);
    let resp = post_json(&app, "/strategies", spec).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    // Approved by direct SQL, for the reason given in
    // `an_admin_cannot_activate_a_version_that_is_not_approved`.
    sqlx::query("UPDATE strategies SET status = 1 WHERE id = $1 AND version = 1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let resp = post_json_as(
        &app,
        &format!("/strategies/{id}/versions/1/activate"),
        serde_json::json!({}),
        Some("admin"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // A submitted Fail is trusted as a Fail -- the cheapest way to the
    // defect, and the one a moved backtest window produces anyway.
    let resp = post_json(
        &app,
        &format!("/strategies/{id}/versions/1/promotion"),
        honest_report("Fail"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let body = json_body(resp).await;
    assert_eq!(
        body["error"],
        format!("version 1 of {id} is active; deactivate it before promoting it again")
    );

    let status: i16 =
        sqlx::query_scalar("SELECT status FROM strategies WHERE id = $1 AND version = 1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, 1, "the active version must still read approved");
    let promotions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM strategy_promotions WHERE id = $1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(promotions, 0, "a refused promotion records no attempt");

    for sql in [
        "DELETE FROM strategy_active_versions WHERE id = $1",
        "DELETE FROM strategy_activation_events WHERE id = $1",
    ] {
        sqlx::query(sql).bind(&id).execute(&pool).await.unwrap();
    }
    cleanup_id(&pool, &id).await;
}

/// The factory's run record: stored once however often it is reported, listed
/// newest first with its fingerprint, and written only by a registry writer.
#[tokio::test]
#[ignore]
async fn factory_runs_are_stored_once_and_listed_newest_first() {
    let pool = pool_no_truncate().await;
    let app = router(StrategyRegistryState {
        pool: pool.clone(),
        bot_followed_equities: false,
    });
    let id = unique_id("factory-run");
    let run = |started: i64, outcome: &str| {
        serde_json::json!({
            "strategy_id": id, "instrument_id": "SPY.US", "objective": "o",
            "started_at_ns": started, "finished_at_ns": started + 5,
            "outcome": outcome, "cost_usd": "0.0421", "calls": 7,
        })
    };
    let mut first = run(1_000, "rejected");
    first["version"] = 84.into();
    first["fingerprint"] = serde_json::json!({ "scheme": 1, "roles": [{
        "role": "architect", "id": "aa", "prompt": "bb", "model": "claude-opus-5-6",
        "tier": "frontier", "max_tokens": 1024, "temperature": "0", "input": "cc", "calls": 1,
    }]});
    let mut second = run(2_000, "error");
    second["error"] = "pipeline: it broke".into();

    let uri = "/factory/runs";
    for role in [None, Some("trader")] {
        let resp = post_json_as(&app, uri, first.clone(), role).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{role:?}");
    }
    let sent = [
        (&first, StatusCode::CREATED),
        (&first, StatusCode::OK),
        (&second, StatusCode::CREATED),
    ];
    for (body, code) in sent {
        assert_eq!(post_json(&app, uri, body.clone()).await.status(), code);
    }
    for (field, bad) in [
        ("cost_usd", serde_json::json!("-1")),
        ("finished_at_ns", 0.into()),
        ("strategy_id", "".into()),
        ("error", "x".repeat(1_001).into()),
    ] {
        let mut body = run(3_000, "error");
        body[field] = bad;
        let code = post_json(&app, uri, body).await.status();
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{field}");
    }

    let listed = json_body(get(&app, &format!("{uri}?strategy_id={id}")).await).await;
    assert_eq!(listed, serde_json::json!({ "runs": [second, first] }));
    let one = json_body(get(&app, &format!("{uri}?strategy_id={id}&limit=1")).await).await;
    assert_eq!(one["runs"].as_array().unwrap().len(), 1);

    sqlx::query("DELETE FROM factory_runs WHERE strategy_id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
}
