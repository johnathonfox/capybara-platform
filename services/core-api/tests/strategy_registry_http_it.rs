//! Postgres-gated `/strategies` HTTP integration via tower oneshot. Run with a
//! throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test strategy_registry_http_it -- --ignored`.

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use core_api::strategy_registry::{router, StrategyRegistryState};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE strategy_promotions, strategies")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    v: serde_json::Value,
) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&v).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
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
    let app = router(StrategyRegistryState { pool });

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
    let app = router(StrategyRegistryState { pool });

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
    let app = router(StrategyRegistryState { pool });

    let resp = post_json(&app, "/strategies", serde_json::json!({"nonsense": true})).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
#[ignore]
async fn register_then_list_then_get_then_promote_full_flow() {
    let pool = pool().await;
    let app = router(StrategyRegistryState { pool });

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
        serde_json::json!({"verdict": "Pass"}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = get(&app, "/strategies?status=approved").await;
    assert_eq!(resp.status(), StatusCode::OK);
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
