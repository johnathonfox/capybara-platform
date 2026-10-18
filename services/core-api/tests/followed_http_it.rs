//! Postgres-gated `/followed-equities` and `/universe/search` integration
//! (DECISIONS 23, #256) via tower oneshot. Run with a throwaway postgres and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test followed_http_it -- --ignored --test-threads=1`.
//!
//! The cap is global, so every test starts by emptying `followed_equities`
//! and the rows this file adds elsewhere (`followed-it-*` lineages, `fit-*`
//! orders, the `FIT*` symbols in `universe_facts`).
use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use core_api::auth::session::{AuthedUser, ROLE_ADMIN};
use core_api::followed::{router, FollowedConfig, FollowedState};
use core_api::risk::asset::{AssetFacts, AssetLookup, Listing};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    // `universe_facts` lives in the market-data database in production
    // (consolidator migration 0006). The search only reads it, so the test
    // creates the same table beside everything else and points the route's
    // market-data pool at this database.
    sqlx::query(include_str!(
        "../../consolidator/migrations/0006_universe_facts.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    reset(&pool).await;
    pool
}

async fn reset(pool: &sqlx::PgPool) {
    for q in [
        "DELETE FROM followed_equities",
        "DELETE FROM strategy_brief_runs WHERE brief_id IN (SELECT id FROM strategy_briefs WHERE strategy_id LIKE 'followed-it-%')",
        "DELETE FROM strategy_briefs WHERE strategy_id LIKE 'followed-it-%'",
        "DELETE FROM strategy_active_versions WHERE id LIKE 'followed-it-%'",
        "DELETE FROM strategy_promotions WHERE id LIKE 'followed-it-%'",
        "DELETE FROM strategies WHERE id LIKE 'followed-it-%'",
        "DELETE FROM oms_orders WHERE order_id LIKE 'fit-%'",
        "DELETE FROM universe_facts WHERE symbol LIKE 'FIT%'",
    ] {
        sqlx::query(q).execute(pool).await.unwrap();
    }
}

fn tradable() -> AssetFacts {
    AssetFacts {
        listing: Listing::Tradable,
        shortable: Some(true),
    }
}

/// `FITA`..`FITE`, then `FITRA`..`FITRP` for the race.
const RACERS: usize = 16;

fn racer(i: usize) -> String {
    format!("FITR{}", (b'A' + i as u8) as char)
}

/// The broker's answers: `FITA`..`FITE` and the racers tradable, `FITX`
/// inactive. Anything else is unknown.
fn assets() -> AssetLookup {
    let mut m: HashMap<String, AssetFacts> = ["FITA", "FITB", "FITC", "FITD", "FITE"]
        .into_iter()
        .map(str::to_string)
        .chain((0..RACERS).map(racer))
        .map(|s| (s, tradable()))
        .collect();
    m.insert(
        "FITX".into(),
        AssetFacts {
            listing: Listing::NotTradable("inactive"),
            shortable: None,
        },
    );
    AssetLookup::Fixed(Arc::new(m))
}

fn app_with(pool: &sqlx::PgPool, marketdata: sqlx::PgPool, cap: u32) -> axum::Router {
    router(FollowedState {
        pool: pool.clone(),
        marketdata,
        registry: Arc::new(contracts::registry::Registry::load_default().unwrap()),
        assets: assets(),
        cfg: Arc::new(FollowedConfig {
            cap,
            bot_followed_equities: false,
        }),
    })
}

fn app(pool: &sqlx::PgPool, cap: u32) -> axum::Router {
    app_with(pool, pool.clone(), cap)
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
const VIEWER: Option<&str> = Some("viewer");

async fn follow(app: &axum::Router, instrument: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/followed-equities",
        Some(json!({ "instrument": instrument })),
        ADMIN,
    )
    .await
}

async fn followed_ids(pool: &sqlx::PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT instrument_id FROM followed_equities ORDER BY instrument_id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn an_admin_follows_lists_and_unfollows() {
    let pool = pool().await;
    let app = app(&pool, 20);

    let (s, v) = follow(&app, "fita").await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["instrument_id"], "FITA.US");
    assert_eq!(v["existing"], false);

    // Idempotent: a second follow changes nothing and is not counted twice.
    let (s, v) = follow(&app, "FITA.US").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["existing"], true);
    assert_eq!(followed_ids(&pool).await, ["FITA.US"]);

    let (s, v) = call(&app, "GET", "/followed-equities", None, VIEWER).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["cap"], 20);
    assert_eq!(v["equities"][0]["instrument_id"], "FITA.US");
    assert_eq!(v["equities"][0]["reason"], "operator");
    assert_eq!(v["equities"][0]["followed_by"], "it");
    assert_eq!(v["equities"][0]["history_state"], "none");

    let (s, v) = call(&app, "DELETE", "/followed-equities/FITA.US", None, ADMIN).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(followed_ids(&pool).await.is_empty());
    let (s, v) = call(&app, "DELETE", "/followed-equities/FITA.US", None, ADMIN).await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_followed"))
    );
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn only_an_admin_follows_or_unfollows() {
    let pool = pool().await;
    let app = app(&pool, 20);
    let (s, _) = call(
        &app,
        "POST",
        "/followed-equities",
        Some(json!({ "instrument": "FITA" })),
        VIEWER,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(&app, "DELETE", "/followed-equities/FITA.US", None, VIEWER).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(followed_ids(&pool).await.is_empty());
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn a_follow_the_rules_or_the_broker_refuse_stores_nothing() {
    let pool = pool().await;
    let app = app(&pool, 20);
    for (raw, status, code) in [
        ("AAPL", StatusCode::UNPROCESSABLE_ENTITY, "in_registry"),
        ("BTCUSD", StatusCode::UNPROCESSABLE_ENTITY, "not_an_equity"),
        (
            "NV DA",
            StatusCode::UNPROCESSABLE_ENTITY,
            "malformed_symbol",
        ),
        ("FITX", StatusCode::UNPROCESSABLE_ENTITY, "not_tradable"),
        // Not in the broker's fixed answers: unknown, so it fails closed.
        ("FITZ", StatusCode::SERVICE_UNAVAILABLE, "listing_unknown"),
    ] {
        let (s, v) = follow(&app, raw).await;
        assert_eq!((s, v["error"].as_str()), (status, Some(code)), "{raw}: {v}");
    }
    assert!(followed_ids(&pool).await.is_empty());
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn the_cap_holds() {
    let pool = pool().await;
    let app = app(&pool, 2);
    assert_eq!(follow(&app, "FITA").await.0, StatusCode::CREATED);
    assert_eq!(follow(&app, "FITB").await.0, StatusCode::CREATED);
    let (s, v) = follow(&app, "FITC").await;
    assert_eq!(
        (s, v["error"].as_str()),
        (StatusCode::CONFLICT, Some("cap_reached")),
        "{v}"
    );
    // Re-following one already in the set is not a new one.
    assert_eq!(follow(&app, "FITA").await.0, StatusCode::OK);
    assert_eq!(followed_ids(&pool).await, ["FITA.US", "FITB.US"]);
}

/// Sixteen follows at once, on four threads, against a cap of three: the
/// lock lets exactly three through. Without it, follows that counted before
/// another's insert committed all pass the cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn concurrent_follows_cannot_pass_the_cap() {
    let pool = pool().await;
    let app = app(&pool, 3);
    let start = Arc::new(tokio::sync::Barrier::new(RACERS));
    let calls: Vec<_> = (0..RACERS)
        .map(|i| {
            let (app, start) = (app.clone(), start.clone());
            tokio::spawn(async move {
                start.wait().await;
                follow(&app, &racer(i)).await.0
            })
        })
        .collect();
    let mut codes = Vec::new();
    for c in calls {
        codes.push(c.await.unwrap());
    }
    let created = codes.iter().filter(|c| **c == StatusCode::CREATED).count();
    let capped = codes.iter().filter(|c| **c == StatusCode::CONFLICT).count();
    assert_eq!((created, capped), (3, RACERS - 3), "{codes:?}");
    assert_eq!(followed_ids(&pool).await.len(), 3);
}

async fn open_brief(pool: &sqlx::PgPool, instrument: &str) {
    sqlx::query(
        "INSERT INTO strategy_briefs (id, instrument_id, objective, long_only, long_only_reason, \
           strategy_id, strategy_id_source, expires_at, created_by) \
         VALUES ($1, $2, 'it objective', true, 'operator', 'followed-it-brief', 'operator', \
                 now() + interval '1 hour', 'it')",
    )
    .bind(format!("brief_{:032x}", 1u128))
    .bind(instrument)
    .execute(pool)
    .await
    .unwrap();
}

/// A version of `followed-it-<tag>` trading `instrument`, with `status`.
async fn strategy(pool: &sqlx::PgPool, tag: &str, instrument: &str, status: i16) -> String {
    let mut spec: Value = serde_json::from_str(include_str!(
        "../../../contracts/schemas/examples/v0.2/short-spy-trend.json"
    ))
    .unwrap();
    let id = format!("followed-it-{tag}");
    spec["id"] = json!(id);
    spec["universe"]["symbols"] = json!([instrument]);
    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, $3)")
        .bind(&id)
        .bind(&spec)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn unfollow_refusal(app: &axum::Router, id: &str) -> (StatusCode, Value) {
    call(
        app,
        "DELETE",
        &format!("/followed-equities/{id}"),
        None,
        ADMIN,
    )
    .await
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn an_open_brief_holds_its_equity() {
    let pool = pool().await;
    let app = app(&pool, 20);
    assert_eq!(follow(&app, "FITA").await.0, StatusCode::CREATED);
    open_brief(&pool, "FITA.US").await;
    let (s, v) = unfollow_refusal(&app, "FITA.US").await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "held");
    assert_eq!(v["held_by"], json!(["open_brief"]));

    // Once the brief is over, nothing holds it.
    sqlx::query(
        "UPDATE strategy_briefs SET status = 'cancelled' WHERE strategy_id = 'followed-it-brief'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(unfollow_refusal(&app, "FITA.US").await.0, StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn an_approved_or_active_strategy_holds_its_equity_and_a_rejected_one_does_not() {
    let pool = pool().await;
    let app = app(&pool, 20);
    for s in ["FITA", "FITB", "FITC"] {
        assert_eq!(follow(&app, s).await.0, StatusCode::CREATED);
    }
    // Approved (1).
    strategy(&pool, "approved", "FITA.US", 1).await;
    // Candidate (0), but activated: the active pointer holds it too.
    let active = strategy(&pool, "active", "FITB.US", 0).await;
    sqlx::query(
        "INSERT INTO strategy_active_versions (id, version, activated_by) VALUES ($1, 1, 'it')",
    )
    .bind(&active)
    .execute(&pool)
    .await
    .unwrap();
    // Rejected (2) and never active: holds nothing.
    strategy(&pool, "rejected", "FITC.US", 2).await;

    for id in ["FITA.US", "FITB.US"] {
        let (s, v) = unfollow_refusal(&app, id).await;
        assert_eq!(s, StatusCode::CONFLICT, "{id}: {v}");
        assert_eq!(v["held_by"], json!(["strategy"]), "{id}");
    }
    assert_eq!(unfollow_refusal(&app, "FITC.US").await.0, StatusCode::OK);
}

async fn order(pool: &sqlx::PgPool, id: &str, instrument: &str, status: i16, filled: i32) {
    sqlx::query(
        "INSERT INTO oms_orders (order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns) \
         VALUES ($1, $2, 1, $3, 1, 1, $4, 1)",
    )
    .bind(id)
    .bind(instrument)
    .bind(status)
    .bind(rust_decimal::Decimal::from(filled))
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn a_working_order_or_a_position_holds_its_equity() {
    let pool = pool().await;
    let app = app(&pool, 20);
    for s in ["FITA", "FITB", "FITC"] {
        assert_eq!(follow(&app, s).await.0, StatusCode::CREATED);
    }
    // ACCEPTED (2), nothing filled: a working order.
    order(&pool, "fit-working", "FITA.US", 2, 0).await;
    // FILLED (4) buy of 1: a position of 1.
    order(&pool, "fit-filled", "FITB.US", 4, 1).await;
    // CANCELED (5), nothing filled: holds nothing.
    order(&pool, "fit-cancelled", "FITC.US", 5, 0).await;

    let (s, v) = unfollow_refusal(&app, "FITA.US").await;
    assert_eq!(
        (s, v["held_by"].clone()),
        (StatusCode::CONFLICT, json!(["open_order"])),
        "{v}"
    );
    let (s, v) = unfollow_refusal(&app, "FITB.US").await;
    assert_eq!(
        (s, v["held_by"].clone()),
        (StatusCode::CONFLICT, json!(["position"])),
        "{v}"
    );
    assert_eq!(unfollow_refusal(&app, "FITC.US").await.0, StatusCode::OK);
}

async fn fact(pool: &sqlx::PgPool, symbol: &str, adv20: Option<i64>) {
    sqlx::query(
        "INSERT INTO universe_facts (symbol, exchange, asset_class, cap_tier, adv20, as_of) \
         VALUES ($1, 'NASDAQ', 'CS', 'large', $2, '2026-10-16')",
    )
    .bind(symbol)
    .bind(adv20.map(rust_decimal::Decimal::from))
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn search_ranks_an_exact_match_then_the_most_traded_and_marks_each_hit() {
    let pool = pool().await;
    let app = app(&pool, 20);
    fact(&pool, "FIT", Some(10)).await;
    fact(&pool, "FITA", Some(5_000_000)).await;
    fact(&pool, "FITB", Some(9_000_000)).await;
    fact(&pool, "FITC", None).await;
    assert_eq!(follow(&app, "FITA").await.0, StatusCode::CREATED);

    let (s, v) = call(&app, "GET", "/universe/search?q=fit", None, VIEWER).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["query"], "FIT");
    let ids: Vec<&str> = v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["instrument_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["FIT.US", "FITB.US", "FITA.US", "FITC.US"]);
    let a = &v["hits"][2];
    assert_eq!(a["status"], "followed");
    assert_eq!(a["history_state"], "none");
    assert_eq!(a["exchange"], "NASDAQ");
    assert_eq!(a["security_type"], "CS");
    assert_eq!(a["adv20"], "5000000");
    assert_eq!(v["hits"][1]["status"], "none");
    assert!(
        v["hits"][3].get("adv20").is_none(),
        "no ADV20 is absent, not zero"
    );

    let (_, v) = call(&app, "GET", "/universe/search?q=fit&limit=2", None, VIEWER).await;
    assert_eq!(v["hits"].as_array().unwrap().len(), 2);
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn search_marks_registry_instruments_and_finds_crypto_pairs() {
    let pool = pool().await;
    let app = app(&pool, 20);
    let (s, v) = call(&app, "GET", "/universe/search?q=btc", None, VIEWER).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["hits"][0]["instrument_id"], "BTC-USD.X");
    assert_eq!(v["hits"][0]["asset_class"], "crypto");
    assert_eq!(v["hits"][0]["status"], "registry");
}

#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn a_bad_query_is_refused_and_an_unreachable_stock_list_is_an_outage() {
    let pool = pool().await;
    let app = app(&pool, 20);
    for q in ["", "N%25", "N_", "TOOLONGSYMBOLX"] {
        let (s, _) = call(
            &app,
            "GET",
            &format!("/universe/search?q={q}"),
            None,
            VIEWER,
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{q:?}");
    }
    let dead = PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_secs(1))
        .connect_lazy("postgres://nobody@127.0.0.1:1/nothing")
        .unwrap();
    let app = app_with(&pool, dead, 20);
    let (s, v) = call(&app, "GET", "/universe/search?q=fit", None, VIEWER).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    assert_eq!(v["error"], "marketdata_unavailable");
}
