//! Postgres-gated `/briefs` integration (DECISIONS 22) via tower oneshot. Run
//! with a throwaway postgres and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test briefs_http_it -- --ignored --test-threads=1`.
//!
//! The daily cap and the open/per-day counts are global, so every test starts
//! by emptying the two brief tables and the registry rows briefs made; nothing
//! else writes to them.
use std::sync::Arc;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use core_api::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
use core_api::briefs::{router, BriefsConfig, BriefsState};
use core_api::risk::asset::{AssetFacts, AssetLookup, Listing};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    reset(&pool).await;
    pool
}

/// Empty the brief tables and every registry row a brief lineage owns.
async fn reset(pool: &sqlx::PgPool) {
    let owned = "SELECT strategy_id FROM strategy_briefs UNION SELECT id FROM strategies WHERE id LIKE 'brief-it-%'";
    for q in [
        "DELETE FROM strategy_brief_runs".to_string(),
        format!("DELETE FROM strategy_promotions WHERE id IN ({owned})"),
        format!("DELETE FROM strategies WHERE id IN ({owned})"),
        "DELETE FROM strategy_briefs".to_string(),
        // Briefs on stocks outside the registry follow them (DECISIONS 23).
        "DELETE FROM followed_equities".to_string(),
    ] {
        sqlx::query(&q).execute(pool).await.unwrap();
    }
}

fn cfg() -> BriefsConfig {
    let mut c = BriefsConfig::from_env();
    c.daily_cost_cap_usd = Decimal::from(100);
    c.daily_max = 100;
    c.max_open = 100;
    c.max_attempts = 2;
    c.lease_secs = 600;
    c
}

fn app(pool: &sqlx::PgPool, c: BriefsConfig) -> axum::Router {
    app_capped(pool, c, 20)
}

/// [`app`] with the followed set capped at `cap` (DECISIONS 23).
fn app_capped(pool: &sqlx::PgPool, c: BriefsConfig, cap: u32) -> axum::Router {
    router(BriefsState {
        pool: pool.clone(),
        cfg: Arc::new(c),
        registry: Arc::new(contracts::registry::Registry::load_default().unwrap()),
        // The broker's answers: MSFT stands in for an equity the broker will
        // not short (SOXL is the real one, but DECISIONS 33 keeps SOXL out of
        // the factory), AAPL is shortable (SB-2).
        // NVDA and AMD are stocks outside the registry a brief may follow;
        // DEAD is listed but not tradable, GONE is not listed, and anything
        // else is a listing the broker could not answer for.
        assets: AssetLookup::Fixed(Arc::new(std::collections::HashMap::from([
            ("MSFT".to_string(), tradable(false)),
            ("AAPL".to_string(), tradable(true)),
            ("NVDA".to_string(), tradable(true)),
            ("AMD".to_string(), tradable(true)),
            (
                "DEAD".to_string(),
                AssetFacts {
                    listing: Listing::NotTradable("inactive"),
                    shortable: None,
                },
            ),
            ("GONE".to_string(), AssetFacts::NOT_LISTED),
        ]))),
        followed: Arc::new(core_api::followed::FollowedConfig {
            cap,
            bot_followed_equities: false,
        }),
    })
}

/// The followed row for `id`: (reason, followed_by, history_state).
async fn followed(pool: &sqlx::PgPool, id: &str) -> Option<(String, String, String)> {
    sqlx::query_as(
        "SELECT reason, followed_by, history_state FROM followed_equities WHERE instrument_id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn set_history(pool: &sqlx::PgPool, id: &str, state: &str) {
    sqlx::query("UPDATE followed_equities SET history_state = $2 WHERE instrument_id = $1")
        .bind(id)
        .bind(state)
        .execute(pool)
        .await
        .unwrap();
}

async fn brief_count(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM strategy_briefs")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn tradable(shortable: bool) -> AssetFacts {
    AssetFacts {
        listing: Listing::Tradable,
        shortable: Some(shortable),
    }
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    role: Option<&str>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if body.is_some() {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    let mut req = b
        .body(match &body {
            Some(v) => Body::from(serde_json::to_vec(v).unwrap()),
            None => Body::empty(),
        })
        .unwrap();
    if let Some(role) = role {
        req.extensions_mut().insert(AuthedUser {
            username: "it".into(),
            role: role.into(),
            csrf_token: String::new(),
        });
    }
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap();
    let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

const ADMIN: Option<&str> = Some(ROLE_ADMIN);
const SERVICE: Option<&str> = Some(ROLE_SERVICE);
const VIEWER: Option<&str> = Some("viewer");

/// An objective no other brief in this run has: its derived lineage is new.
fn objective(tag: &str) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("Buy {tag} pullbacks in an uptrend, exit on a close below the 20-bar mean ({n})")
}

async fn create(app: &axum::Router, body: Value) -> (StatusCode, Value) {
    call(app, "POST", "/briefs", Some(body), ADMIN).await
}

/// Create a brief and return (brief id, strategy id).
async fn queued(app: &axum::Router, instrument: &str, tag: &str) -> (String, String) {
    let (s, v) = create(
        app,
        json!({"instrument_id": instrument, "objective": objective(tag)}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    (
        v["id"].as_str().unwrap().to_string(),
        v["strategy_id"].as_str().unwrap().to_string(),
    )
}

async fn claim(app: &axum::Router, cap: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/briefs/claim",
        Some(json!({"run_cap_usd": cap})),
        SERVICE,
    )
    .await
}

/// Claim and return (brief id, run id).
async fn claimed(app: &axum::Router) -> (String, i64) {
    let (s, v) = claim(app, "1").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    (
        v["claimed"]["brief"]["id"].as_str().unwrap().to_string(),
        v["claimed"]["run_id"].as_i64().unwrap(),
    )
}

async fn get(app: &axum::Router, id: &str) -> Value {
    let (s, v) = call(app, "GET", &format!("/briefs/{id}"), None, VIEWER).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v
}

fn spec(id: &str, instrument: &str, side: &str) -> Value {
    let mut v: Value = serde_json::from_str(include_str!(
        "../../../contracts/schemas/examples/v0.2/short-spy-trend.json"
    ))
    .unwrap();
    v["id"] = json!(id);
    v["side"] = json!(side);
    v["universe"]["symbols"] = json!([instrument]);
    v
}

/// Register `(id, version)` trading `instrument`, `age_secs` ago.
async fn version(
    pool: &sqlx::PgPool,
    id: &str,
    v: i32,
    instrument: &str,
    side: &str,
    age_secs: f64,
) {
    sqlx::query(
        "INSERT INTO strategies (id, version, spec, created_at) \
         VALUES ($1, $2, $3, now() - make_interval(secs => $4))",
    )
    .bind(id)
    .bind(v)
    .bind(spec(id, instrument, side))
    .bind(age_secs)
    .execute(pool)
    .await
    .unwrap();
}

/// core-api's own promotion record: `verdict` 0 = Pass, 1 = Fail.
async fn promote(pool: &sqlx::PgPool, id: &str, v: i32, verdict: i16, violations: Value) {
    sqlx::query(
        "INSERT INTO strategy_promotions (id, version, report, verdict) \
         VALUES ($1, $2, jsonb_build_object('violations', $3::jsonb), $4)",
    )
    .bind(id)
    .bind(v)
    .bind(violations)
    .bind(verdict)
    .execute(pool)
    .await
    .unwrap();
}

fn run(run_id: i64, cost: &str) -> Value {
    json!({"run_id": run_id, "cost_usd": cost, "tokens_in": 1000, "tokens_out": 200,
           "models": ["frontier-x", "cheap-y"], "transcript": [{"label": "architect"}],
           "fingerprint": {"scheme": 1, "roles": [{"role": "r", "id": "ffff", "prompt": "p",
                    "model": "m", "tier": "cheap", "max_tokens": 1, "temperature": "0",
                    "input": "i", "calls": 1}]}})
}

async fn post(app: &axum::Router, id: &str, what: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        &format!("/briefs/{id}/{what}"),
        Some(body),
        SERVICE,
    )
    .await
}

async fn sweep(pool: &sqlx::PgPool) -> core_api::briefs::db::SweepStats {
    core_api::briefs::db::sweep(
        pool,
        core_api::briefs::db::Retry {
            max_attempts: 2,
            requeue_for: chrono::Duration::hours(1),
        },
    )
    .await
    .unwrap()
}

async fn lapse(pool: &sqlx::PgPool, id: &str) {
    sqlx::query(
        "UPDATE strategy_briefs SET lease_until = now() - interval '1 second' WHERE id = $1",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn only_the_admin_creates_and_only_the_service_works() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let body = json!({"instrument_id": "AAPL.US", "objective": objective("roles")});
    for role in [SERVICE, VIEWER, None] {
        let (s, _) = call(&app, "POST", "/briefs", Some(body.clone()), role).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role:?}");
    }
    let (id, _) = queued(&app, "AAPL.US", "roles").await;
    for role in [SERVICE, VIEWER] {
        let (s, _) = call(&app, "POST", &format!("/briefs/{id}/cancel"), None, role).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }
    for role in [ADMIN, VIEWER, None] {
        let (s, _) = call(
            &app,
            "POST",
            "/briefs/claim",
            Some(json!({"run_cap_usd": "1"})),
            role,
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role:?}");
        let (s, _) = call(
            &app,
            "POST",
            &format!("/briefs/{id}/fail"),
            Some(json!({"run": run(1, "0"), "reason": "x"})),
            role,
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role:?}");
    }
    // Reads are any session's.
    for role in [ADMIN, VIEWER, SERVICE] {
        for uri in ["/briefs", "/briefs/budget", &format!("/briefs/{id}")] {
            let (s, v) = call(&app, "GET", uri, None, role).await;
            assert_eq!(s, StatusCode::OK, "{uri} {v}");
        }
    }
}

/// SB-1: a derived lineage id is `<instrument>-<16-bit digest>`, the
/// scheduled factory's scheme too. One that already has versions no brief
/// registered belongs to another author: refused, and named it is allowed.
#[tokio::test]
#[ignore]
async fn a_derived_lineage_held_by_versions_no_brief_registered_is_refused() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let obj = objective("collide");
    // What the derived id will be, held by a version no brief registered (a
    // scheduled-factory spec on the same instrument).
    let sid = promotion::lineage::lineage_id("AAPL.US", &obj, None);
    version(&pool, &sid, 1, "AAPL.US", "long", 60.0).await;

    let (s, v) = create(&app, json!({"instrument_id": "AAPL.US", "objective": obj})).await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("lineage_collision")),
        "{v}"
    );
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .contains("no brief registered"),
        "{v}"
    );
    let (n,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM strategy_briefs WHERE strategy_id = $1")
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 0, "the refused brief was stored");

    // Named, the operator continues that lineage on purpose.
    let (s, v) = create(
        &app,
        json!({"instrument_id": "AAPL.US", "objective": obj, "strategy_id": sid}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");

    // A derived lineage whose versions a brief registered is that brief's:
    // the same request again is the open brief, not a refusal.
    let (s, again) = create(
        &app,
        json!({"instrument_id": "AAPL.US", "objective": obj, "strategy_id": sid}),
    )
    .await;
    assert_eq!(
        (s, &again["existing"]),
        (StatusCode::OK, &json!(true)),
        "{again}"
    );
}

/// DECISIONS 33: the registry reserves SOXL and SOXS from the factory, so a
/// brief on either is refused before anything is written.
#[tokio::test]
#[ignore]
async fn a_brief_on_an_instrument_reserved_from_the_factory_is_refused() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    for id in ["SOXL.US", "soxs"] {
        let (s, v) = create(
            &app,
            json!({"instrument_id": id, "objective": objective("desk-owned")}),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        assert_eq!(v["error"], json!("factory_excluded"), "{v}");
    }
}

/// SB-2: shorts on an equity the broker will not short could never trade, so
/// the brief is made long-only at create, and says why. A shortable equity
/// keeps the operator's choice.
#[tokio::test]
#[ignore]
async fn a_brief_asking_for_shorts_the_broker_will_not_allow_is_long_only() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let (s, v) = create(
        &app,
        json!({"instrument_id": "MSFT.US", "objective": objective("msft-short"), "long_only": false}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(
        (&v["long_only"], &v["long_only_reason"]),
        (&json!(true), &json!("not_shortable")),
        "{v}"
    );
    let b = get(&app, v["id"].as_str().unwrap()).await;
    assert_eq!(
        (&b["brief"]["long_only"], &b["brief"]["long_only_reason"]),
        (&json!(true), &json!("not_shortable"))
    );

    let (s, v) = create(
        &app,
        json!({"instrument_id": "AAPL.US", "objective": objective("aapl-short"), "long_only": false}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(
        (&v["long_only"], &v["long_only_reason"]),
        (&json!(false), &json!("operator")),
        "{v}"
    );
}

#[tokio::test]
#[ignore]
async fn a_repeated_request_returns_the_open_brief_and_a_clash_is_refused() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let obj = objective("dup");
    let (s, a) = create(&app, json!({"instrument_id": "AAPL.US", "objective": obj})).await;
    assert_eq!(s, StatusCode::CREATED, "{a}");
    assert_eq!(a["existing"], false);
    let sid = a["strategy_id"].as_str().unwrap();
    assert!(sid.starts_with("aapl-us-"), "{sid}");

    let (s, b) = create(&app, json!({"instrument_id": "AAPL.US", "objective": obj})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((&b["id"], &b["existing"]), (&a["id"], &json!(true)));

    // The same request with the other side rule is not the same request.
    let (s, v) = create(
        &app,
        json!({"instrument_id": "AAPL.US", "objective": obj, "long_only": false}),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("lineage_collision")),
        "{v}"
    );

    // An operator-named lineage another brief owns.
    let (s, v) = create(
        &app,
        json!({"instrument_id": "AAPL.US", "objective": objective("other"), "strategy_id": sid}),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("lineage_collision")),
        "{v}"
    );

    // A registered lineage that trades another instrument.
    version(&pool, "brief-it-msft", 1, "MSFT.US", "long", 0.0).await;
    let (s, v) = create(
        &app,
        json!({"instrument_id": "AAPL.US", "objective": objective("mismatch"), "strategy_id": "brief-it-msft"}),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("lineage_instrument_mismatch")),
        "{v}"
    );
    // The same lineage on its own instrument is a new version of it.
    let (s, v) = create(
        &app,
        json!({"instrument_id": "MSFT.US", "objective": objective("v2"), "strategy_id": "brief-it-msft"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(
        get(&app, v["id"].as_str().unwrap()).await["brief"]["strategy_id_source"],
        "operator"
    );

    // Contract refusals come back as 422 with their code.
    for (body, code) in [
        (
            json!({"instrument_id": "NOPE.X", "objective": objective("x")}),
            "unknown_instrument",
        ),
        (
            json!({"instrument_id": "AAPL.US", "objective": "short"}),
            "objective_too_short",
        ),
        (
            json!({"instrument_id": "AAPL.US", "objective": objective("x"), "strategy_id": "drift"}),
            "strategy_id_reserved",
        ),
        (
            json!({"instrument_id": "AAPL.US", "objective": objective("x"), "strategy_id": "a".repeat(52)}),
            "strategy_id_too_long",
        ),
    ] {
        let (s, v) = create(&app, body).await;
        assert_eq!(
            (s, v["error"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(code)),
            "{v}"
        );
    }

    // Crypto is long-only whatever is sent.
    let (s, v) = create(
        &app,
        json!({"instrument_id": "BTC-USD.X", "objective": objective("btc"), "long_only": false}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let b = get(&app, v["id"].as_str().unwrap()).await;
    assert_eq!(
        (&b["brief"]["long_only"], &b["brief"]["long_only_reason"]),
        (&json!(true), &json!("crypto"))
    );
}

#[tokio::test]
#[ignore]
async fn the_open_and_daily_limits_hold_and_cancelled_briefs_count_today() {
    let pool = pool().await;
    let mut c = cfg();
    c.max_open = 2;
    c.daily_max = 3;
    let app = app(&pool, c);
    let (a, _) = queued(&app, "AAPL.US", "l1").await;
    queued(&app, "SPY.US", "l2").await;
    let (s, v) = create(
        &app,
        json!({"instrument_id": "MSFT.US", "objective": objective("l3")}),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("too_many_open")),
        "{v}"
    );

    let (s, v) = call(&app, "POST", &format!("/briefs/{a}/cancel"), None, ADMIN).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["brief"]["status"], "cancelled");
    queued(&app, "MSFT.US", "l3").await;

    // Three made today, one of them cancelled: the fourth is over the day's.
    let (s, v) = create(
        &app,
        json!({"instrument_id": "AAPL.US", "objective": objective("l4")}),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("daily_limit")),
        "{v}"
    );

    let (_, b) = call(&app, "GET", "/briefs/budget", None, VIEWER).await;
    assert_eq!(
        (b["briefs_today"].as_i64(), b["open"].as_i64()),
        (Some(3), Some(2)),
        "{b}"
    );
}

#[tokio::test]
#[ignore]
async fn a_claim_never_lets_the_day_pass_its_cap() {
    let pool = pool().await;
    let mut c = cfg();
    c.daily_cost_cap_usd = Decimal::from(5);
    let app = app(&pool, c);
    let (s, _) = claim(&app, "2").await;
    assert_eq!(s, StatusCode::NO_CONTENT, "nothing queued");
    let (s, _) = claim(&app, "0").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    for t in ["b1", "b2", "b3"] {
        queued(&app, "AAPL.US", t).await;
    }
    let (s, v) = claim(&app, "2").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["remaining_usd"], "3");
    let first = v["claimed"]["brief"]["id"].as_str().unwrap().to_string();
    let first_run = v["claimed"]["run_id"].as_i64().unwrap();
    let (s, v) = claim(&app, "2").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // 2 + 2 reserved: a third run of 2 would pass 5.
    let (s, v) = claim(&app, "2").await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(
        (
            v["error"].as_str(),
            v["spent_usd"].as_str(),
            v["reserved_usd"].as_str(),
            v["cap_usd"].as_str()
        ),
        (Some("budget_exhausted"), Some("0"), Some("4"), Some("5"))
    );
    let (_, b) = call(&app, "GET", "/briefs/budget", None, VIEWER).await;
    assert_eq!(
        (b["reserved_usd"].as_str(), b["remaining_usd"].as_str()),
        (Some("4"), Some("1")),
        "{b}"
    );

    // The first run reports what it really spent: its reservation becomes
    // spend, and the headroom is what is left of the cap.
    let (s, v) = post(
        &app,
        &first,
        "fail",
        json!({"run": run(first_run, "0.75"), "reason": "no spec", "error_class": "invalid_spec"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, b) = call(&app, "GET", "/briefs/budget", None, VIEWER).await;
    assert_eq!(
        (
            b["spent_usd"].as_str(),
            b["reserved_usd"].as_str(),
            b["remaining_usd"].as_str()
        ),
        (Some("0.75"), Some("2"), Some("2.25")),
        "{b}"
    );
    let (s, v) = claim(&app, "2").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["remaining_usd"], "0.25");
}

#[tokio::test]
#[ignore]
async fn a_reported_version_must_be_this_runs() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let (id, sid) = queued(&app, "AAPL.US", "ver").await;
    let (cid, run_id) = claimed(&app).await;
    assert_eq!(cid, id);

    let reg = |strategy_id: &str, v: i32| json!({"run_id": run_id, "strategy_id": strategy_id, "version": v});
    version(&pool, "brief-it-other", 1, "AAPL.US", "long", 0.0).await;
    version(&pool, &sid, 1, "AAPL.US", "long", 3600.0).await;
    version(&pool, &sid, 2, "MSFT.US", "long", 0.0).await;
    for (body, why) in [
        (reg("brief-it-other", 1), "another lineage"),
        (reg(&sid, 9), "no such version"),
        (reg(&sid, 1), "before this run started"),
        (reg(&sid, 2), "does not trade this brief's instrument"),
    ] {
        let (s, v) = post(&app, &id, "registered", body).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        assert!(v["message"].as_str().unwrap().contains(why), "{why}: {v}");
    }
    let (s, v) = post(
        &app,
        &id,
        "registered",
        json!({"run_id": run_id + 1000, "strategy_id": sid, "version": 1}),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("not_current_run")),
        "{v}"
    );

    // A short spec on a long-only brief is attached, and flagged.
    version(&pool, &sid, 3, "AAPL.US", "short", 0.0).await;
    let (s, v) = post(&app, &id, "registered", reg(&sid, 3)).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    let b = get(&app, &id).await;
    assert_eq!(b["runs"][0]["strategy_version"], 3);
    assert_eq!(b["runs"][0]["brief_check"], "short_side_on_long_only");
    assert_eq!(b["brief"]["latest_brief_check"], "short_side_on_long_only");

    // The heartbeat is the current run's only.
    let (s, _) = post(&app, &id, "heartbeat", json!({"run_id": run_id})).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = post(&app, &id, "heartbeat", json!({"run_id": run_id + 1000})).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
#[ignore]
async fn the_result_shown_is_core_apis_own_promotion_record() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let (id, sid) = queued(&app, "AAPL.US", "verdict").await;
    let (_, run_id) = claimed(&app).await;
    version(&pool, &sid, 1, "AAPL.US", "long", 0.0).await;
    promote(
        &pool,
        &sid,
        1,
        1,
        json!(["MinTrades", {"StatedNeqRecomputed": {"field": "rr"}}]),
    )
    .await;

    // The worker says pass; core-api's record says fail, and stands.
    let (s, v) = post(
        &app,
        &id,
        "result",
        json!({"run": run(run_id, "1.25"), "strategy_id": sid, "version": 1, "runner_verdict": "PASS"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["brief"]["status"], "done");
    assert_eq!(v["verdict"]["verdict"], "Fail");
    assert_eq!(
        v["verdict"]["violations"],
        json!(["MinTrades", "StatedNeqRecomputed"])
    );

    let b = get(&app, &id).await;
    assert_eq!(b["brief"]["status"], "done");
    assert_eq!(b["brief"]["cost_usd"], "1.25");
    assert_eq!(b["brief"]["latest"]["status"], "candidate");
    assert_eq!(b["brief"]["latest"]["active"], false);
    let r = &b["runs"][0];
    assert_eq!(
        (r["outcome"].as_str(), r["cost_usd"].as_str()),
        (Some("rejected"), Some("1.25"))
    );
    assert_eq!(r["models"], json!(["frontier-x", "cheap-y"]));
    assert_eq!(r["transcript"], json!([{"label": "architect"}]));
    assert_eq!(r["verdict"]["verdict"], "Fail");
    let id_stored: Option<String> = sqlx::query_scalar(
        "SELECT fingerprint -> 'roles' -> 0 ->> 'id' FROM strategy_brief_runs WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(id_stored.as_deref(), Some("ffff"));

    // A replay changes nothing.
    let (s, v) = post(
        &app,
        &id,
        "result",
        json!({"run": run(run_id, "9"), "strategy_id": sid, "version": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(get(&app, &id).await["brief"]["cost_usd"], "1.25");

    // The list shows the same answer.
    let (_, l) = call(&app, "GET", "/briefs?status=terminal", None, VIEWER).await;
    let row = l["briefs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(row["latest"]["verdict"], "Fail");
    let (s, _) = call(&app, "GET", "/briefs?status=bogus", None, VIEWER).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // A version nobody judged fails the brief as unpromoted.
    let (id2, sid2) = queued(&app, "SPY.US", "unjudged").await;
    let (_, run2) = claimed(&app).await;
    version(&pool, &sid2, 1, "SPY.US", "long", 0.0).await;
    let (s, v) = post(
        &app,
        &id2,
        "result",
        json!({"run": run(run2, "0.5"), "strategy_id": sid2, "version": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (
            v["brief"]["status"].as_str(),
            v["brief"]["status_reason"].as_str()
        ),
        (Some("failed"), Some("unpromoted"))
    );
    assert_eq!(get(&app, &id2).await["runs"][0]["outcome"], "unpromoted");

    // Pass is approved.
    let (id3, sid3) = queued(&app, "MSFT.US", "pass").await;
    let (_, run3) = claimed(&app).await;
    version(&pool, &sid3, 1, "MSFT.US", "long", 0.0).await;
    promote(&pool, &sid3, 1, 0, json!([])).await;
    let (s, v) = post(
        &app,
        &id3,
        "result",
        json!({"run": run(run3, "0.5"), "strategy_id": sid3, "version": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(get(&app, &id3).await["runs"][0]["outcome"], "approved");
}

#[tokio::test]
#[ignore]
async fn a_failure_retries_until_attempts_run_out_but_never_after_a_version() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let fail = |run_id: i64, retryable: bool| json!({"run": run(run_id, "0.1"), "reason": "the architect gave up", "error_class": "invalid_spec", "retryable": retryable});

    let (id, _) = queued(&app, "AAPL.US", "retry").await;
    let (_, r1) = claimed(&app).await;
    let (s, v) = post(&app, &id, "fail", fail(r1, true)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (
            v["brief"]["status"].as_str(),
            v["brief"]["attempts"].as_i64()
        ),
        (Some("queued"), Some(1))
    );
    let (_, r2) = claimed(&app).await;
    let (s, v) = post(&app, &id, "fail", fail(r2, true)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (
            v["brief"]["status"].as_str(),
            v["brief"]["status_reason"].as_str()
        ),
        (Some("failed"), Some("failed"))
    );
    let b = get(&app, &id).await;
    assert_eq!(
        (b["brief"]["runs"].as_i64(), b["brief"]["cost_usd"].as_str()),
        (Some(2), Some("0.2"))
    );
    assert_eq!(b["runs"][0]["error_class"], "invalid_spec");

    // A run stopped by its own cap is not retried; an unknown class is "other".
    let (id, _) = queued(&app, "AAPL.US", "budget").await;
    let (_, r) = claimed(&app).await;
    let (s, v) = post(&app, &id, "fail", json!({"run": run(r, "1"), "reason": "cap", "error_class": "made_up", "retryable": true, "budget": true})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["brief"]["status"], "failed");
    let b = get(&app, &id).await;
    assert_eq!(
        (
            b["runs"][0]["outcome"].as_str(),
            b["runs"][0]["error_class"].as_str()
        ),
        (Some("budget"), Some("other"))
    );

    // Registered, then failed: never authored again.
    let (id, sid) = queued(&app, "AAPL.US", "after-reg").await;
    let (_, r) = claimed(&app).await;
    version(&pool, &sid, 1, "AAPL.US", "long", 0.0).await;
    let (s, _) = post(
        &app,
        &id,
        "registered",
        json!({"run_id": r, "strategy_id": sid, "version": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v) = post(&app, &id, "fail", fail(r, true)).await;
    assert_eq!(
        (
            v["brief"]["status"].as_str(),
            v["brief"]["status_reason"].as_str()
        ),
        (Some("failed"), Some("failed_after_register"))
    );

    // Registered and judged, then the worker failed: the brief is done.
    let (id, sid) = queued(&app, "AAPL.US", "judged").await;
    let (_, r) = claimed(&app).await;
    version(&pool, &sid, 1, "AAPL.US", "long", 0.0).await;
    post(
        &app,
        &id,
        "registered",
        json!({"run_id": r, "strategy_id": sid, "version": 1}),
    )
    .await;
    promote(&pool, &sid, 1, 0, json!([])).await;
    let (_, v) = post(&app, &id, "fail", fail(r, true)).await;
    assert_eq!(v["brief"]["status"], "done", "{v}");

    let (s, _) = post(
        &app,
        &id,
        "fail",
        json!({"run": run(r, "-1"), "reason": "x"}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a negative cost is refused");
}

#[tokio::test]
#[ignore]
async fn the_sweep_expires_and_resolves_lapsed_leases() {
    let pool = pool().await;
    let app = app(&pool, cfg());

    // Expiry: reads show it at once, the sweep writes it.
    let (old, _) = queued(&app, "AAPL.US", "expire").await;
    sqlx::query(
        "UPDATE strategy_briefs SET expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(&old)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(get(&app, &old).await["brief"]["status"], "expired");
    let (s, _) = claim(&app, "1").await;
    assert_eq!(
        s,
        StatusCode::NO_CONTENT,
        "an expired brief is never claimed"
    );
    assert_eq!(sweep(&pool).await.expired, 1);
    let (s, _) = call(&app, "POST", &format!("/briefs/{old}/cancel"), None, ADMIN).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // A lapse with nothing registered re-queues, holding the run at its cap.
    let (id, sid) = queued(&app, "AAPL.US", "lapse").await;
    let (_, r1) = claimed(&app).await;
    lapse(&pool, &id).await;
    assert_eq!(sweep(&pool).await.lapsed, 1);
    let b = get(&app, &id).await;
    assert_eq!(
        (
            b["brief"]["status"].as_str(),
            b["brief"]["attempts"].as_i64()
        ),
        (Some("queued"), Some(1))
    );
    let run = &b["runs"][0];
    assert_eq!(
        (
            run["outcome"].as_str(),
            run["cost_usd"].as_str(),
            run["cost_estimated"].as_bool()
        ),
        (Some("lapsed"), Some("1"), Some(true))
    );
    let (s, _) = post(&app, &id, "heartbeat", json!({"run_id": r1})).await;
    assert_eq!(s, StatusCode::CONFLICT, "the lapsed run no longer holds it");

    // Re-claimed by a second run; the first run's late result is recorded
    // but does not take the brief from the run that holds it now.
    let (_, r2) = claimed(&app).await;
    version(&pool, &sid, 1, "AAPL.US", "long", 0.0).await;
    promote(&pool, &sid, 1, 0, json!([])).await;
    let (s, v) = post(
        &app,
        &id,
        "result",
        json!({"run": self::run(r1, "0.4"), "strategy_id": sid, "version": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let b = get(&app, &id).await;
    assert_eq!(b["brief"]["status"], "authoring");
    let late = b["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["run_id"] == r1)
        .unwrap()
        .clone();
    assert_eq!(
        (
            late["cost_usd"].as_str(),
            late["cost_estimated"].as_bool(),
            late["outcome"].as_str()
        ),
        (Some("0.4"), Some(false), Some("approved")),
        "the real cost replaced the estimate"
    );
    let (s, _) = post(&app, &id, "heartbeat", json!({"run_id": r2})).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // A lapse after registering, not yet judged: failed, never re-queued;
    // a late judged result still closes it.
    let (id, sid) = queued(&app, "SPY.US", "lapse-reg").await;
    let (_, r) = claimed(&app).await;
    version(&pool, &sid, 1, "SPY.US", "long", 0.0).await;
    post(
        &app,
        &id,
        "registered",
        json!({"run_id": r, "strategy_id": sid, "version": 1}),
    )
    .await;
    lapse(&pool, &id).await;
    sweep(&pool).await;
    let b = get(&app, &id).await;
    assert_eq!(
        (
            b["brief"]["status"].as_str(),
            b["brief"]["status_reason"].as_str()
        ),
        (Some("failed"), Some("lapsed_after_register"))
    );
    promote(&pool, &sid, 1, 1, json!(["MinTrades"])).await;
    let (s, v) = post(
        &app,
        &id,
        "result",
        json!({"run": self::run(r, "1.5"), "strategy_id": sid, "version": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["brief"]["status"], "done");

    // Out of attempts: a second lapse fails it.
    let (id, _) = queued(&app, "MSFT.US", "lapse-twice").await;
    for _ in 0..2 {
        let (got, _) = claimed(&app).await;
        assert_eq!(got, id);
        lapse(&pool, &id).await;
        sweep(&pool).await;
    }
    let b = get(&app, &id).await;
    assert_eq!(
        (
            b["brief"]["status"].as_str(),
            b["brief"]["status_reason"].as_str()
        ),
        (Some("failed"), Some("lapsed"))
    );
}

#[tokio::test]
#[ignore]
async fn only_a_queued_brief_is_cancelled() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let (id, _) = queued(&app, "AAPL.US", "cancel").await;
    claimed(&app).await;
    let (s, v) = call(&app, "POST", &format!("/briefs/{id}/cancel"), None, ADMIN).await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("not_cancellable")),
        "{v}"
    );
    for bad in [
        "brief_00000000000000000000000000000000",
        "nope",
        "brief_%2e%2e",
    ] {
        let (s, _) = call(&app, "POST", &format!("/briefs/{bad}/cancel"), None, ADMIN).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
        let (s, _) = call(&app, "GET", &format!("/briefs/{bad}"), None, VIEWER).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
    }
}

/// A version the run registered is found even when core-api never heard
/// `/registered`: from the worker's own failure report, or from the
/// registry. Either way the brief is not authored a second time.
#[tokio::test]
#[ignore]
async fn a_registered_version_core_api_was_not_told_about_still_stops_a_second_run() {
    let pool = pool().await;
    let app = app(&pool, cfg());

    // Reported on the failure.
    let (id, sid) = queued(&app, "AAPL.US", "told-on-fail").await;
    let (_, r) = claimed(&app).await;
    version(&pool, &sid, 1, "AAPL.US", "long", 0.0).await;
    let (s, v) = post(
        &app,
        &id,
        "fail",
        json!({"run": run(r, "0.3"), "reason": "registry 503 on promotion", "error_class": "registry_unreachable",
               "retryable": true, "strategy_id": sid, "version": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (
            v["brief"]["status"].as_str(),
            v["brief"]["status_reason"].as_str()
        ),
        (Some("failed"), Some("failed_after_register"))
    );
    assert_eq!(get(&app, &id).await["runs"][0]["strategy_version"], 1);
    assert_eq!(
        v["brief"]["cost_usd"], "0.3",
        "the response carries the run's figures"
    );
    assert_eq!(v["brief"]["runs"], 1);

    // Not reported at all: read from the registry on the failure...
    let (id, sid) = queued(&app, "SPY.US", "silent-fail").await;
    let (_, r) = claimed(&app).await;
    version(&pool, &sid, 1, "SPY.US", "long", 0.0).await;
    let (_, v) = post(
        &app,
        &id,
        "fail",
        json!({"run": run(r, "0.3"), "reason": "worker died", "retryable": true}),
    )
    .await;
    assert_eq!(v["brief"]["status_reason"], "failed_after_register", "{v}");

    // ...and on a lapse, where a judged version closes the brief.
    let (id, sid) = queued(&app, "MSFT.US", "silent-lapse").await;
    claimed(&app).await;
    version(&pool, &sid, 1, "MSFT.US", "long", 0.0).await;
    promote(&pool, &sid, 1, 0, json!([])).await;
    lapse(&pool, &id).await;
    sweep(&pool).await;
    let b = get(&app, &id).await;
    assert_eq!(b["brief"]["status"], "done", "{b}");
    assert_eq!(b["runs"][0]["strategy_version"], 1);
}

#[tokio::test]
#[ignore]
async fn a_retry_is_not_lost_to_an_expiry_that_passed_while_it_ran() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let (id, _) = queued(&app, "AAPL.US", "requeue").await;
    let (_, r) = claimed(&app).await;
    sqlx::query(
        "UPDATE strategy_briefs SET expires_at = now() - interval '1 minute' WHERE id = $1",
    )
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();
    let (_, v) = post(
        &app,
        &id,
        "fail",
        json!({"run": run(r, "0.1"), "reason": "x", "error_class": "parse", "retryable": true}),
    )
    .await;
    assert_eq!(v["brief"]["status"], "queued", "{v}");
    assert_eq!(sweep(&pool).await.expired, 0);
    let (s, c) = claim(&app, "1").await;
    assert_eq!(s, StatusCode::OK, "the retry is claimable: {c}");
}

#[tokio::test]
#[ignore]
async fn a_stale_queued_brief_is_expired_not_returned_as_the_open_one() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let obj = objective("stale");
    let (s, a) = create(&app, json!({"instrument_id": "AAPL.US", "objective": obj})).await;
    assert_eq!(s, StatusCode::CREATED, "{a}");
    sqlx::query(
        "UPDATE strategy_briefs SET expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(a["id"].as_str().unwrap())
    .execute(&pool)
    .await
    .unwrap();
    let (s, b) = create(&app, json!({"instrument_id": "AAPL.US", "objective": obj})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_ne!(b["id"], a["id"]);
    assert_eq!(b["existing"], false);
    assert_eq!(
        get(&app, a["id"].as_str().unwrap()).await["brief"]["status"],
        "expired"
    );
}

#[tokio::test]
#[ignore]
async fn the_list_carries_figures_and_only_the_detail_carries_turns() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let (id, _) = queued(&app, "AAPL.US", "turns").await;
    let (_, r) = claimed(&app).await;
    post(
        &app,
        &id,
        "fail",
        json!({"run": run(r, "0.2"), "reason": "x", "retryable": false}),
    )
    .await;
    let (_, l) = call(&app, "GET", "/briefs", None, VIEWER).await;
    let row = l["briefs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(
        (row["cost_usd"].as_str(), row["runs"].as_i64()),
        (Some("0.2"), Some(1))
    );
    assert_eq!(row["latest_error_class"], "other");
    assert_eq!(
        get(&app, &id).await["runs"][0]["transcript"],
        json!([{"label": "architect"}])
    );
}

/// DECISIONS 23: a brief on a stock outside the registry follows it, and
/// waits unclaimed until its history is loaded, while a registry brief
/// queued after it is claimed meanwhile.
#[tokio::test]
#[ignore]
async fn a_brief_on_a_stock_outside_the_registry_follows_it_and_waits_for_its_history() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let (nvda, _) = queued(&app, "nvda", "follow").await;
    assert_eq!(get(&app, &nvda).await["brief"]["instrument_id"], "NVDA.US");
    assert_eq!(
        followed(&pool, "NVDA.US").await,
        Some(("brief".into(), "it".into(), "none".into()))
    );
    assert_eq!(get(&app, &nvda).await["brief"]["waiting_for"], "history");
    let (s, v) = call(&app, "GET", "/briefs", None, VIEWER).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["briefs"][0]["waiting_for"], "history", "{v}");

    // Nothing to claim while its history is missing or loading.
    for state in ["none", "loading"] {
        set_history(&pool, "NVDA.US", state).await;
        assert_eq!(claim(&app, "1").await.0, StatusCode::NO_CONTENT, "{state}");
    }
    // A registry brief queued after it is not held back.
    let (aapl, _) = queued(&app, "AAPL.US", "follow-registry").await;
    assert_eq!(get(&app, &aapl).await["brief"]["waiting_for"], Value::Null);
    assert_eq!(claimed(&app).await.0, aapl);

    set_history(&pool, "NVDA.US", "loaded").await;
    assert_eq!(get(&app, &nvda).await["brief"]["waiting_for"], Value::Null);
    assert_eq!(claimed(&app).await.0, nvda);
}

/// A stock the broker does not list as tradable, or whose listing could not
/// be read, is not followed, and no brief is queued for it.
#[tokio::test]
#[ignore]
async fn a_brief_whose_stock_cannot_be_followed_queues_nothing() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    for (symbol, status, code) in [
        ("DEAD", StatusCode::UNPROCESSABLE_ENTITY, "not_tradable"),
        ("GONE", StatusCode::UNPROCESSABLE_ENTITY, "not_listed"),
        ("UNKN", StatusCode::SERVICE_UNAVAILABLE, "listing_unknown"),
    ] {
        let (s, v) = create(
            &app,
            json!({"instrument_id": symbol, "objective": objective(symbol)}),
        )
        .await;
        assert_eq!(
            (s, v["error"].as_str()),
            (status, Some(code)),
            "{symbol} {v}"
        );
        assert_eq!(
            followed(&pool, &format!("{symbol}.US")).await,
            None,
            "{symbol}"
        );
    }
    // Crypto outside the registry is never followed.
    let (s, v) = create(
        &app,
        json!({"instrument_id": "DOGE-USD.X", "objective": objective("doge")}),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("unknown_instrument"))
    );
    assert_eq!(brief_count(&pool).await, 0);
}

/// A full followed set refuses a brief that would follow one more stock, and
/// leaves nothing behind; a brief on a stock already followed still queues.
#[tokio::test]
#[ignore]
async fn a_full_followed_set_refuses_a_brief_on_one_more_stock() {
    let pool = pool().await;
    let app = app_capped(&pool, cfg(), 1);
    queued(&app, "NVDA", "cap-first").await;
    let (s, v) = create(
        &app,
        json!({"instrument_id": "AMD", "objective": objective("cap-amd")}),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("cap_reached")),
        "{v}"
    );
    assert_eq!(followed(&pool, "AMD.US").await, None);
    assert_eq!(brief_count(&pool).await, 1);
    // Already followed: no new follow, so the cap does not apply.
    queued(&app, "NVDA.US", "cap-again").await;
    assert_eq!(brief_count(&pool).await, 2);
}

/// An equity already followed is not asked about again: the listing check
/// is the follow's, not every brief's.
#[tokio::test]
#[ignore]
async fn a_followed_stock_is_briefed_without_asking_the_broker_again() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    sqlx::query(
        "INSERT INTO followed_equities (instrument_id, followed_by, reason, history_state) \
         VALUES ('UNKN.US', 'admin', 'operator', 'loaded')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (id, _) = queued(&app, "UNKN", "followed-already").await;
    assert_eq!(
        followed(&pool, "UNKN.US").await,
        Some(("operator".into(), "admin".into(), "loaded".into()))
    );
    assert_eq!(get(&app, &id).await["brief"]["waiting_for"], Value::Null);
    assert_eq!(claimed(&app).await.0, id);
}
