//! Postgres-gated `/settings/{key}` integration (DECISIONS 26) via tower
//! oneshot. Run with a throwaway postgres and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test settings_http_it -- --ignored --test-threads=1`.
//!
//! The setting is global, so every test starts and ends by deleting the
//! daily-scan key's rows: a failed test cannot leave the pause on for the
//! ideas tests.
use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use contracts::admin_settings::{idea_daily_scan, source, IDEA_DAILY_SCAN};
use core_api::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
use core_api::settings::router;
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

async fn reset(pool: &sqlx::PgPool) {
    for q in [
        "DELETE FROM admin_settings WHERE key = $1",
        "DELETE FROM admin_setting_history WHERE key = $1",
    ] {
        sqlx::query(q)
            .bind(IDEA_DAILY_SCAN)
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn history_rows(pool: &sqlx::PgPool) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT value_old, value_new, changed_by FROM admin_setting_history
         WHERE key = $1 ORDER BY id",
    )
    .bind(IDEA_DAILY_SCAN)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// `who` is `(role, username)`; `None` is unauthenticated.
async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    who: Option<(&str, &str)>,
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
    if let Some((role, username)) = who {
        req.extensions_mut().insert(AuthedUser {
            username: username.into(),
            role: role.into(),
            csrf_token: String::new(),
        });
    }
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

const ADMIN: Option<(&str, &str)> = Some((ROLE_ADMIN, "it-settings"));
const SERVICE: Option<(&str, &str)> = Some((ROLE_SERVICE, "bot-runtime"));
const TRADER: Option<(&str, &str)> = Some(("trader", "it-trader"));
const URI: &str = "/settings/idea_daily_scan";

fn set(value: &str) -> Option<Value> {
    Some(json!({ "value": value }))
}

#[tokio::test]
#[ignore]
async fn an_admin_change_records_one_row_and_the_value_in_force_records_none() {
    let pool = pool().await;
    let app = router(pool.clone());

    // Unset: the default, read by the service principal and an admin alike.
    for who in [SERVICE, ADMIN] {
        let (s, v) = call(&app, "GET", URI, None, who).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["key"], IDEA_DAILY_SCAN);
        assert_eq!(v["value"], idea_daily_scan::ON);
        assert_eq!(v["default"], idea_daily_scan::ON);
        assert_eq!(v["source"], source::DEFAULT);
        assert!(v["set_by"].is_null() && v["set_at"].is_null(), "{v}");
        assert!(v["changed"].is_null(), "a read is not a change: {v}");
    }

    // Setting the default while unset changes nothing and stores no row.
    let (s, v) = call(&app, "POST", URI, set(idea_daily_scan::ON), ADMIN).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (v["changed"].as_bool(), v["source"].as_str()),
        (Some(false), Some(source::DEFAULT))
    );
    assert!(history_rows(&pool).await.is_empty());
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM admin_settings WHERE key = $1")
        .bind(IDEA_DAILY_SCAN)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, 0);

    // Pause: one history row, old being the default in force before.
    let (s, v) = call(&app, "POST", URI, set(idea_daily_scan::PAUSED), ADMIN).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["changed"], true);
    assert_eq!(v["value"], idea_daily_scan::PAUSED);
    assert_eq!(v["source"], source::ADMIN);
    assert_eq!(v["set_by"], "it-settings");
    let set_at = v["set_at"].as_str().unwrap().to_string();
    chrono::DateTime::parse_from_rfc3339(&set_at).expect("RFC 3339");
    assert_eq!(
        history_rows(&pool).await,
        vec![("on".into(), "paused".into(), "it-settings".into())]
    );

    // The same value again: changed false, nothing recorded, nothing moved.
    // idea-scout depends on `set_at` not moving: it reads an `on` changed
    // today after the slot as a day the pause covered.
    let (s, v) = call(&app, "POST", URI, set(idea_daily_scan::PAUSED), ADMIN).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["changed"], false);
    assert_eq!(v["set_at"], set_at.as_str());
    assert_eq!(history_rows(&pool).await.len(), 1);

    // Everyone reads the pause, with who set it.
    let (s, v) = call(&app, "GET", URI, None, SERVICE).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["value"], idea_daily_scan::PAUSED);
    assert_eq!(v["source"], source::ADMIN);
    assert_eq!(v["set_by"], "it-settings");
    assert!(core_api::settings::db::daily_scan_paused(&pool)
        .await
        .unwrap());

    // Resume: a second row, and the history comes newest first.
    let (s, v) = call(&app, "POST", URI, set(idea_daily_scan::ON), ADMIN).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["changed"], true);
    assert_eq!(v["value"], idea_daily_scan::ON);
    assert_eq!(
        v["source"],
        source::ADMIN,
        "set back to on is still an admin's"
    );
    assert_eq!(
        core_api::settings::db::value_of(
            &pool,
            contracts::admin_settings::known(IDEA_DAILY_SCAN).unwrap()
        )
        .await
        .unwrap(),
        idea_daily_scan::ON
    );
    assert!(!core_api::settings::db::daily_scan_paused(&pool)
        .await
        .unwrap());
    let (s, h) = call(&app, "GET", &format!("{URI}/history"), None, ADMIN).await;
    assert_eq!(s, StatusCode::OK, "{h}");
    assert_eq!(h["key"], IDEA_DAILY_SCAN);
    let changes = h["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2, "{h}");
    assert_eq!(
        (
            changes[0]["value_old"].as_str(),
            changes[0]["value_new"].as_str()
        ),
        (Some("paused"), Some("on"))
    );
    assert_eq!(
        (
            changes[1]["value_old"].as_str(),
            changes[1]["value_new"].as_str()
        ),
        (Some("on"), Some("paused"))
    );
    assert!(changes[0]["id"].as_i64() > changes[1]["id"].as_i64());
    for c in changes {
        assert_eq!(c["key"], IDEA_DAILY_SCAN);
        assert_eq!(c["changed_by"], "it-settings");
        chrono::DateTime::parse_from_rfc3339(c["changed_at"].as_str().unwrap()).expect("RFC 3339");
    }
    let (_, h) = call(&app, "GET", &format!("{URI}/history?limit=1"), None, ADMIN).await;
    assert_eq!(h["changes"].as_array().unwrap().len(), 1);
    assert_eq!(h["changes"][0]["value_new"], "on");

    reset(&pool).await;
}

#[tokio::test]
#[ignore]
async fn only_an_admin_may_change_a_setting_or_read_its_history() {
    let pool = pool().await;
    let app = router(pool.clone());
    for who in [TRADER, SERVICE, None] {
        let (s, v) = call(&app, "POST", URI, set(idea_daily_scan::PAUSED), who).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{who:?}: {v}");
        assert_eq!(v["error"], "forbidden");
        let (s, _) = call(&app, "GET", &format!("{URI}/history"), None, who).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{who:?}");
    }
    // Nothing was written, and a trader still reads the setting.
    assert!(history_rows(&pool).await.is_empty());
    let (s, v) = call(&app, "GET", URI, None, TRADER).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["value"], idea_daily_scan::ON);
    assert_eq!(v["source"], source::DEFAULT);
    reset(&pool).await;
}

#[tokio::test]
#[ignore]
async fn an_unknown_key_is_404_and_a_value_the_key_does_not_take_422() {
    let pool = pool().await;
    let app = router(pool.clone());
    for (method, uri, body) in [
        ("GET", "/settings/no_such_setting", None),
        ("POST", "/settings/no_such_setting", set("on")),
        ("GET", "/settings/no_such_setting/history", None),
    ] {
        let (s, v) = call(&app, method, uri, body, ADMIN).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {v}");
        assert_eq!(v["error"], "unknown_setting");
    }
    for bad in ["off", "PAUSED", ""] {
        let (s, v) = call(&app, "POST", URI, set(bad), ADMIN).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad:?}: {v}");
        assert_eq!(v["error"], "bad_value");
    }
    let (s, v) = call(
        &app,
        "POST",
        URI,
        Some(json!({"value": "paused", "by": "someone-else"})),
        ADMIN,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let unknown: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_setting_history WHERE key = 'no_such_setting'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unknown, 0);
    assert!(history_rows(&pool).await.is_empty());
    reset(&pool).await;
}
