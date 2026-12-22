//! Postgres-gated `/ideas` integration via tower oneshot. Run with a
//! throwaway postgres and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test ideas_http_it -- --ignored --test-threads=1`.
//!
//! Every test uses its own random symbol and deletes only its own rows.
//! `pool()` also deletes the daily-scan setting (DECISIONS 26), so a failed
//! pause test cannot leave scan candidates refused for the rest.
use std::sync::Arc;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use contracts::admin_settings::{idea_daily_scan, IDEA_DAILY_SCAN};
use core_api::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
use core_api::ideas::{router, IdeasConfig, IdeasState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    unpause(&pool).await;
    pool
}

/// Pause the daily scan as an admin's change would leave it (the settings
/// routes themselves are `settings_http_it`'s).
async fn pause(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO admin_settings (key, value, updated_by) VALUES ($1, $2, 'it')
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(IDEA_DAILY_SCAN)
    .bind(idea_daily_scan::PAUSED)
    .execute(pool)
    .await
    .unwrap();
}

/// Back to the default: no row.
async fn unpause(pool: &sqlx::PgPool) {
    sqlx::query("DELETE FROM admin_settings WHERE key = $1")
        .bind(IDEA_DAILY_SCAN)
        .execute(pool)
        .await
        .unwrap();
}

fn cfg() -> IdeasConfig {
    let mut c = IdeasConfig::from_env();
    c.daily_cost_cap_usd = Decimal::from(1_000_000);
    c.adhoc_daily_max = 1_000_000;
    c.max_attempts = 3;
    c
}

fn app(pool: &sqlx::PgPool, c: IdeasConfig) -> axum::Router {
    router(IdeasState {
        pool: pool.clone(),
        cfg: Arc::new(c),
    })
}

/// A symbol no other test (or real data) uses: Z + 6 random letters.
fn symbol() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mut s = String::from("Z");
    let mut x = n;
    for _ in 0..6 {
        s.push((b'A' + (x % 26) as u8) as char);
        x /= 26;
    }
    s
}

async fn cleanup(pool: &sqlx::PgPool, sym: &str) {
    for q in [
        "DELETE FROM idea_runs WHERE idea_id IN (SELECT id FROM trade_ideas WHERE symbol = $1)",
        "DELETE FROM trade_idea_contexts WHERE idea_id IN (SELECT id FROM trade_ideas WHERE symbol = $1)",
        "DELETE FROM trade_ideas WHERE symbol = $1",
    ] {
        sqlx::query(q).bind(sym).execute(pool).await.unwrap();
    }
    sqlx::query("DELETE FROM oms_orders WHERE instrument_id = $1")
        .bind(format!("{sym}.US"))
        .execute(pool)
        .await
        .unwrap();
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

const HUMAN: Option<&str> = Some(ROLE_ADMIN);
const SERVICE: Option<&str> = Some(ROLE_SERVICE);

fn good_idea(sym: &str) -> Value {
    json!({
        "idea_version": "0.1", "symbol": sym, "direction": "long", "rating": "BUY",
        "confidence": "medium", "entry": "100.00", "stop": "96.00", "target": "108.00",
        "horizon_days": 5, "rationale": "test", "stated_metrics": {"risk_reward": "2.0"}
    })
}

/// Analyze -> context -> claim, returning (idea id, run id).
async fn to_analyzing(app: &axum::Router, sym: &str) -> (String, i64) {
    to_analyzing_with(
        app,
        sym,
        json!({"reference_px": "99.50", "shortable": true, "atr14": "3.00", "earnings_in_days": 40}),
    )
    .await
}

/// [`to_analyzing`] with the context's facts given.
async fn to_analyzing_with(app: &axum::Router, sym: &str, facts: Value) -> (String, i64) {
    let (s, v) = call(
        app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": sym})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    let (s, v) = call(app, "POST", "/ideas/context/claim?limit=20", None, SERVICE).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        v["ideas"].as_array().unwrap().iter().any(|i| i["id"] == id),
        "{v}"
    );
    let ctx = json!({
        "as_of_session": "2026-10-01",
        "facts": facts,
        "payload": {"bars": []}, "source_status": {"news": "ok"}
    });
    let (s, v) = call(
        app,
        "PUT",
        &format!("/ideas/{id}/context"),
        Some(ctx),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // Claim until ours comes up (other ready rows may exist from other runs).
    for _ in 0..50 {
        let (s, v) = call(app, "POST", "/ideas/claim", None, SERVICE).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if v["claimed"]["idea"]["id"] == id.as_str() {
            assert_eq!(v["claimed"]["context"]["reference_px"], "99.50");
            return (id, v["claimed"]["run_id"].as_i64().unwrap());
        }
    }
    panic!("never claimed {id}");
}

#[tokio::test]
#[ignore]
async fn roles_are_enforced_both_ways() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let sym = symbol();
    // The service token can't queue work, and nobody unauthenticated can.
    let (s, _) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": sym})),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": sym})),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // A human, admin included, can't post worker results or claim work.
    let (s, _) = call(&app, "POST", "/ideas/claim", None, HUMAN).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(
        &app,
        "POST",
        "/ideas/candidates",
        Some(json!({"scan_date": "2026-10-01", "candidates": []})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Reads are open to any authenticated caller.
    let (s, _) = call(&app, "GET", "/ideas", None, SERVICE).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&app, "GET", "/ideas/budget", None, HUMAN).await;
    assert_eq!(s, StatusCode::OK);
    cleanup(&pool, &sym).await;
}

#[tokio::test]
#[ignore]
async fn the_full_lifecycle_and_core_api_judges_for_itself() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let sym = symbol();

    // Second request for the same symbol returns the open idea.
    let (id, run) = to_analyzing(&app, &sym).await;
    let (s, v) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": sym.to_lowercase()})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["id"], id.as_str());
    assert_eq!(v["existing"], true);

    // The runner claims Fail; core-api's own gate passes it, and its verdict wins.
    let body = json!({
        "run": {"run_id": run, "cost_usd": "0.37", "tokens_in": 1200, "tokens_out": 400,
                "runner_gate": {"verdict": "Fail"}},
        "idea": good_idea(&sym)
    });
    let (s, v) = call(
        &app,
        "POST",
        &format!("/ideas/{id}/result"),
        Some(body),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["idea"]["status"], "analyzed");
    assert_eq!(v["idea"]["gate"]["verdict"], "Pass");
    assert_eq!(v["idea"]["entry_px"], "100.00");
    assert_eq!(v["idea"]["direction"], "long");

    // Loading is the operator's, and repeatable.
    let (s, _) = call(&app, "POST", &format!("/ideas/{id}/loaded"), None, SERVICE).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    for _ in 0..2 {
        let (s, v) = call(&app, "POST", &format!("/ideas/{id}/loaded"), None, HUMAN).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["status"], "loaded");
    }

    // The detail shows the run's cost, the context facts and the market
    // view, not the payload.
    let (s, v) = call(&app, "GET", &format!("/ideas/{id}"), None, HUMAN).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["runs"][0]["cost_usd"], "0.37");
    assert_eq!(v["runs"][0]["outcome"], "analyzed");
    assert_eq!(v["context"]["reference_px"], "99.50");
    assert!(v["context"].get("payload").is_none());
    // This context stored no bars, signals or news: each is a null.
    let market = v["context"]["market"].as_object().expect("a market view");
    assert_eq!(market.len(), 4, "{market:?}");
    assert!(market.values().all(|x| x.is_null()), "{market:?}");

    // A late duplicate result is refused, but its cost still counts.
    let body = json!({"run": {"run_id": run, "cost_usd": "0.10"}, "idea": good_idea(&sym)});
    let (s, _) = call(
        &app,
        "POST",
        &format!("/ideas/{id}/result"),
        Some(body),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (_, v) = call(&app, "GET", &format!("/ideas/{id}"), None, HUMAN).await;
    assert_eq!(v["runs"][0]["cost_usd"], "0.47");
    cleanup(&pool, &sym).await;
}

#[tokio::test]
#[ignore]
async fn a_report_already_out_is_stored_and_flagged_not_unknown() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let sym = symbol();
    let (id, run) = to_analyzing_with(
        &app,
        &sym,
        json!({"reference_px": "99.50", "shortable": true, "atr14": "3.00",
               "earnings_in_days": null, "earnings_reported_days_ago": 1}),
    )
    .await;
    let body = json!({"run": {"run_id": run, "cost_usd": "0.1"}, "idea": good_idea(&sym)});
    let (s, v) = call(
        &app,
        "POST",
        &format!("/ideas/{id}/result"),
        Some(body),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["idea"]["gate"]["verdict"], "Pass");
    let flags = &v["idea"]["gate"]["flags"];
    assert_eq!(
        flags,
        &json!([{"EarningsReported": {"days_ago": 1}}]),
        "{v}"
    );
    let (_, v) = call(&app, "GET", &format!("/ideas/{id}"), None, HUMAN).await;
    assert_eq!(v["context"]["earnings_reported_days_ago"], 1);
    cleanup(&pool, &sym).await;
}

#[tokio::test]
#[ignore]
async fn an_inflated_stated_risk_reward_is_rejected_whatever_the_runner_says() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let sym = symbol();
    let (id, run) = to_analyzing(&app, &sym).await;
    let mut idea = good_idea(&sym);
    idea["stated_metrics"]["risk_reward"] = "4.0".into(); // real one is 2.0
    let body = json!({"run": {"run_id": run, "cost_usd": "0.2", "runner_gate": {"verdict": "Pass"}}, "idea": idea});
    let (s, v) = call(
        &app,
        "POST",
        &format!("/ideas/{id}/result"),
        Some(body),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["idea"]["status"], "rejected");
    assert_eq!(v["idea"]["status_reason"], "gate");
    assert_eq!(v["idea"]["gate"]["verdict"], "Fail");
    // A rejected idea can't be loaded into the ticket.
    let (s, _) = call(&app, "POST", &format!("/ideas/{id}/loaded"), None, HUMAN).await;
    assert_eq!(s, StatusCode::CONFLICT);
    cleanup(&pool, &sym).await;
}

#[tokio::test]
#[ignore]
async fn the_daily_budget_stops_new_claims() {
    let pool = pool().await;
    let sym = symbol();
    let open = app(&pool, cfg());
    let (id, run) = to_analyzing(&open, &sym).await;
    // Whatever was spent today, this run takes it over a cap set just above
    // what existed before it.
    let before: Decimal = sqlx::query_scalar("SELECT COALESCE(SUM(cost_usd),0) FROM idea_runs WHERE started_at >= now() - interval '2 days'")
        .fetch_one(&pool).await.unwrap();
    let mut c = cfg();
    c.daily_cost_cap_usd = before + Decimal::from(1);
    let capped = app(&pool, c);
    let body = json!({"run": {"run_id": run, "cost_usd": "5"}, "rejection_reason": "risk manager declined"});
    let (s, v) = call(
        &capped,
        "POST",
        &format!("/ideas/{id}/result"),
        Some(body),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["idea"]["status"], "rejected");
    let (s, v) = call(&capped, "POST", "/ideas/claim", None, SERVICE).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "budget_exhausted");
    cleanup(&pool, &sym).await;
}

#[tokio::test]
#[ignore]
async fn failures_retry_then_give_up_and_unretryable_ones_fail_at_once() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let sym = symbol();
    let (id, run) = to_analyzing(&app, &sym).await;
    let body =
        json!({"run": {"run_id": run, "cost_usd": "0.05"}, "reason": "timeout", "retryable": true});
    let (s, v) = call(
        &app,
        "POST",
        &format!("/ideas/{id}/fail"),
        Some(body),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["idea"]["status"], "ready");
    assert_eq!(v["idea"]["attempts"], 1);
    cleanup(&pool, &sym).await;

    // The scout reports a symbol it can't trade: no retry.
    let sym = symbol();
    let (s, v) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": sym})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let id = v["id"].as_str().unwrap().to_string();
    let (_, _) = call(&app, "POST", "/ideas/context/claim?limit=20", None, SERVICE).await;
    let (s, v) = call(
        &app,
        "POST",
        &format!("/ideas/{id}/fail"),
        Some(json!({"reason": "not_tradable", "retryable": false})),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["idea"]["status"], "failed");
    cleanup(&pool, &sym).await;
}

#[tokio::test]
#[ignore]
async fn the_sweep_expires_and_recovers_lapsed_leases_as_state_next_says() {
    use core_api::ideas::state::{next, Event, IdeaStatus};
    let pool = pool().await;
    let c = cfg();
    let app = app(&pool, c.clone());

    // Analyzing with a dead lease -> back to ready, attempts + 1.
    let sym = symbol();
    let (id, _run) = to_analyzing(&app, &sym).await;
    sqlx::query("UPDATE trade_ideas SET lease_until = now() - interval '1 minute' WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    core_api::ideas::db::sweep(&pool, c.max_attempts)
        .await
        .unwrap();
    let (_, v) = call(&app, "GET", &format!("/ideas/{id}"), None, HUMAN).await;
    let expected = next(
        IdeaStatus::Analyzing,
        Event::LeaseLapsed { attempts_after: 1 },
        c.max_attempts,
    )
    .unwrap();
    assert_eq!(v["idea"]["status"], expected.as_str());
    assert_eq!(v["idea"]["attempts"], 1);
    assert_eq!(v["runs"][0]["outcome"], "lapsed");

    // Past expiry: readers see expired before the sweep, and after it.
    sqlx::query("UPDATE trade_ideas SET expires_at = now() - interval '1 minute' WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let (_, v) = call(&app, "GET", &format!("/ideas/{id}"), None, HUMAN).await;
    assert_eq!(v["idea"]["status"], "ready");
    assert_eq!(v["idea"]["effective_status"], "expired");
    let (s, _) = call(&app, "POST", &format!("/ideas/{id}/dismiss"), None, HUMAN).await;
    assert_eq!(s, StatusCode::CONFLICT, "an expired idea can't be acted on");
    core_api::ideas::db::sweep(&pool, c.max_attempts)
        .await
        .unwrap();
    let (_, v) = call(&app, "GET", &format!("/ideas/{id}"), None, HUMAN).await;
    assert_eq!(v["idea"]["status"], "expired");
    cleanup(&pool, &sym).await;
}

#[tokio::test]
#[ignore]
async fn held_symbols_need_an_explicit_override_and_scans_skip_them() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let sym = symbol();
    sqlx::query("INSERT INTO oms_orders (order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
                 VALUES ($1, $2, 1, 4, 0, 10, 10, 1)")
        .bind(format!("it-{sym}")).bind(format!("{sym}.US")).execute(&pool).await.unwrap();
    let (s, _) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": sym})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let body = json!({"scan_date": "2026-10-01", "candidates": [{"symbol": sym, "direction_hint": "long"}]});
    let (s, v) = call(&app, "POST", "/ideas/candidates", Some(body), SERVICE).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["dropped"]["held"][0], sym.as_str());
    let (s, _) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": sym, "allow_held": true})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    sqlx::query("DELETE FROM oms_orders WHERE order_id = $1")
        .bind(format!("it-{sym}"))
        .execute(&pool)
        .await
        .unwrap();
    cleanup(&pool, &sym).await;
}

#[tokio::test]
#[ignore]
async fn scan_candidates_dedupe_and_respect_the_cooldown() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let (a, b) = (symbol(), symbol());
    let body = json!({"scan_date": "2026-10-01", "universe": 8000, "ranked": 300,
        "candidates": [{"symbol": a, "direction_hint": "long", "rank_score": "12.5"}, {"symbol": "btc/usd"}],
        "dropped": {"spread": 40}});
    let (s, v) = call(
        &app,
        "POST",
        "/ideas/candidates",
        Some(body.clone()),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["inserted"][0]["symbol"], a.as_str());
    assert_eq!(v["dropped"]["malformed_symbol"][0], "btc/usd");
    // Posting again: already open.
    let (_, v) = call(&app, "POST", "/ideas/candidates", Some(body), SERVICE).await;
    assert_eq!(v["dropped"]["already_open"][0], a.as_str());
    // Dismiss b's idea; a scan within the cooldown skips it.
    let (_, v) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": b})),
        HUMAN,
    )
    .await;
    let id = v["id"].as_str().unwrap().to_string();
    let (s, _) = call(&app, "POST", &format!("/ideas/{id}/dismiss"), None, HUMAN).await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = call(
        &app,
        "POST",
        "/ideas/candidates",
        Some(json!({"scan_date": "2026-10-01", "candidates": [{"symbol": b}]})),
        SERVICE,
    )
    .await;
    assert_eq!(v["dropped"]["cooldown"][0], b.as_str());
    let scanned: i32 =
        sqlx::query_scalar("SELECT inserted FROM idea_scans WHERE session_date = '2026-10-01'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(scanned >= 1);
    cleanup(&pool, &a).await;
    cleanup(&pool, &b).await;
}

#[tokio::test]
#[ignore]
async fn the_latest_scan_reports_how_its_ideas_stand() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    // A session far in the future is always "latest" while this test runs.
    let date = "2099-12-31";
    let a = symbol();
    let (s, v) = call(
        &app,
        "POST",
        "/ideas/candidates",
        Some(json!({"scan_date": date, "universe": 12601, "ranked": 36,
            "candidates": [{"symbol": a, "direction_hint": "long"}], "dropped": {"spread": 3}})),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    // Any signed-in reader may see it; the service token can too.
    let (s, v) = call(&app, "GET", "/ideas/scans/latest", None, HUMAN).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let scan = &v["scan"];
    assert_eq!(scan["session_date"], date);
    assert_eq!(scan["universe"], 12601);
    assert_eq!(scan["ranked"], 36);
    assert_eq!(scan["inserted"], 1);
    assert_eq!(scan["dropped"]["spread"], 3);
    assert_eq!(scan["ideas"]["pending"], 1, "{scan}");

    cleanup(&pool, &a).await;
    sqlx::query("DELETE FROM idea_scans WHERE session_date = $1::date")
        .bind(date)
        .execute(&pool)
        .await
        .unwrap();
}

/// UI gap #76: the run log lists runs across ideas, newest first, with an
/// error class and never the error text, the transcript or the runner's gate.
#[tokio::test]
#[ignore]
async fn the_run_log_lists_runs_across_ideas_as_classes_not_text() {
    let pool = pool().await;
    let app = app(&pool, cfg());

    let a = symbol();
    let (ida, runa) = to_analyzing(&app, &a).await;
    let body = json!({
        "run": {"run_id": runa, "cost_usd": "0.42", "tokens_in": 1200, "tokens_out": 400,
                "models": ["m-frontier", "m-cheap"], "transcript": [{"role": "bull", "text": "SECRET-TRANSCRIPT"}],
                "fingerprint": {"scheme": 1, "roles": [{"role": "r", "id": "ffff", "prompt": "p",
                    "model": "m", "tier": "cheap", "max_tokens": 1, "temperature": "0",
                    "input": "i", "calls": 1}]},
                "runner_gate": {"verdict": "Pass"}},
        "idea": good_idea(&a)
    });
    let (s, v) = call(
        &app,
        "POST",
        &format!("/ideas/{ida}/result"),
        Some(body),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id_stored: Option<String> = sqlx::query_scalar(
        "SELECT fingerprint -> 'roles' -> 0 ->> 'id' FROM idea_runs WHERE run_id = $1",
    )
    .bind(runa)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(id_stored.as_deref(), Some("ffff"));

    let b = symbol();
    let (idb, runb) = to_analyzing(&app, &b).await;
    let body = json!({"run": {"run_id": runb, "cost_usd": "0.01"},
                      "reason": "llm: throttled", "retryable": false});
    let (s, v) = call(
        &app,
        "POST",
        &format!("/ideas/{idb}/fail"),
        Some(body),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    let c = symbol();
    let (idc, _) = to_analyzing(&app, &c).await; // left open

    let (s, page) = call(&app, "GET", "/ideas/runs?limit=500", None, HUMAN).await;
    assert_eq!(s, StatusCode::OK, "{page}");
    let text = page.to_string();
    assert!(
        !text.contains("SECRET-TRANSCRIPT"),
        "no transcript in the log"
    );
    assert!(
        !text.contains("llm: throttled"),
        "no raw error text in the log"
    );
    let runs = page["runs"].as_array().unwrap();
    let row = |id: &str| {
        runs.iter()
            .find(|r| r["idea_id"] == id)
            .unwrap_or_else(|| panic!("{id} missing from {page}"))
            .clone()
    };
    let ra = row(&ida);
    assert_eq!(ra["symbol"], a.as_str());
    assert_eq!(ra["cost_usd"], "0.42");
    assert_eq!(ra["models"], json!(["m-frontier", "m-cheap"]));
    assert_eq!(ra["outcome"], "analyzed");
    assert!(ra["error_class"].is_null());
    assert!(
        ra.get("error").is_none()
            && ra.get("transcript").is_none()
            && ra.get("runner_gate").is_none()
    );
    let rb = row(&idb);
    assert_eq!(
        (rb["outcome"].as_str(), rb["error_class"].as_str()),
        (Some("failed"), Some("throttled"))
    );
    let rc = row(&idc);
    assert!(
        rc["outcome"].is_null() && rc["finished_at"].is_null(),
        "{rc}"
    );
    // Newest first: c started after b, b after a.
    let pos = |id: &str| runs.iter().position(|r| r["idea_id"] == id).unwrap();
    assert!(pos(&idc) < pos(&idb) && pos(&idb) < pos(&ida));

    assert!(page["totals"]["runs"].as_i64().unwrap() >= 3);
    assert!(page["totals"]["open"].as_i64().unwrap() >= 1);
    assert!(page["totals"]["by_outcome"]["failed"].as_i64().unwrap() >= 1);
    let today = chrono::Utc::now()
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive()
        .to_string();
    assert_eq!(page["by_day"][0]["day_et"], today.as_str(), "{page}");

    // One row a page: the newest, and more to come.
    let (s, one) = call(&app, "GET", "/ideas/runs?limit=0", None, HUMAN).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(one["runs"].as_array().unwrap().len(), 1);
    assert_eq!(one["has_more"], true);
    assert_eq!(one["limit"], 1);

    let (s, _) = call(&app, "GET", "/ideas/runs?since=yesterday", None, HUMAN).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, far) = call(
        &app,
        "GET",
        "/ideas/runs?since=2001-01-01T00:00:00Z",
        None,
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_ne!(
        far["since"], "2001-01-01T00:00:00+00:00",
        "clamped to the max window"
    );

    let (s, _) = call(&app, "GET", "/ideas/runs", None, SERVICE).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    for sym in [a, b, c] {
        cleanup(&pool, &sym).await;
    }
}

/// Context-claim until nothing pending is left to claim, returning every id
/// handed out. Each call moves what it returns to gathering, so this ends.
async fn drain_context(app: &axum::Router) -> Vec<String> {
    let mut seen = Vec::new();
    for _ in 0..100 {
        let (s, v) = call(app, "POST", "/ideas/context/claim?limit=20", None, SERVICE).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let ideas = v["ideas"].as_array().unwrap();
        if ideas.is_empty() {
            return seen;
        }
        seen.extend(ideas.iter().map(|i| i["id"].as_str().unwrap().to_string()));
    }
    panic!("context claims never ran dry");
}

/// Analysis-claim until a 204, returning every id handed out.
async fn drain_analysis(app: &axum::Router) -> Vec<String> {
    let mut seen = Vec::new();
    for _ in 0..200 {
        let (s, v) = call(app, "POST", "/ideas/claim", None, SERVICE).await;
        if s == StatusCode::NO_CONTENT {
            return seen;
        }
        assert_eq!(s, StatusCode::OK, "{v}");
        seen.push(v["claimed"]["idea"]["id"].as_str().unwrap().to_string());
    }
    panic!("analysis claims never ran dry");
}

async fn store_context(app: &axum::Router, id: &str) {
    let ctx = json!({
        "as_of_session": "2026-10-01",
        "facts": {"reference_px": "99.50", "shortable": true, "atr14": "3.00", "earnings_in_days": 40},
        "payload": {"bars": []}, "source_status": {"news": "ok"}
    });
    let (s, v) = call(
        app,
        "PUT",
        &format!("/ideas/{id}/context"),
        Some(ctx),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

/// Post one scan candidate for `sym` on `date`, returning its idea id.
async fn scan_idea(app: &axum::Router, date: &str, sym: &str) -> String {
    let (s, v) = call(
        app,
        "POST",
        "/ideas/candidates",
        Some(json!({"scan_date": date, "candidates": [{"symbol": sym, "direction_hint": "long"}]})),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["inserted"][0]["symbol"], sym, "{v}");
    v["inserted"][0]["id"].as_str().unwrap().to_string()
}

async fn idea(app: &axum::Router, id: &str) -> Value {
    let (s, v) = call(app, "GET", &format!("/ideas/{id}"), None, HUMAN).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v["idea"].clone()
}

/// DECISIONS 26: while an admin has paused the daily scan, core-api takes no
/// scan candidates and hands out no scan idea for context or grading, unless
/// the operator asks for it with Analyze; ad hoc ideas run as ever, and an
/// unpause releases what was held.
#[tokio::test]
#[ignore]
async fn the_daily_scan_pause_holds_scan_ideas_but_not_the_operators() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    // Far-future sessions no real scan writes; both rows are removed below.
    let (posted, refused) = ("2099-12-29", "2099-12-30");
    let (a, b, c, d) = (symbol(), symbol(), symbol(), symbol());

    // Before the pause: scan idea A taken to ready, scan idea D pending,
    // ad hoc idea B pending.
    let id_a = scan_idea(&app, posted, &a).await;
    assert!(drain_context(&app).await.contains(&id_a));
    store_context(&app, &id_a).await;
    assert_eq!(idea(&app, &id_a).await["status"], "ready");
    let id_d = scan_idea(&app, posted, &d).await;
    let (s, v) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": b})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id_b = v["id"].as_str().unwrap().to_string();

    pause(&pool).await;

    // Candidates are refused whole: no idea, and the scan is not recorded.
    let (s, v) = call(
        &app,
        "POST",
        "/ideas/candidates",
        Some(json!({"scan_date": refused, "universe": 100, "ranked": 10,
            "candidates": [{"symbol": c, "direction_hint": "long"}]})),
        SERVICE,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v, json!({"error": "scan_paused"}));
    let scans: i64 =
        sqlx::query_scalar("SELECT count(*) FROM idea_scans WHERE session_date = $1::date")
            .bind(refused)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(scans, 0, "a refused scan records no idea_scans row");
    let ideas_c: i64 = sqlx::query_scalar("SELECT count(*) FROM trade_ideas WHERE symbol = $1")
        .bind(&c)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ideas_c, 0);

    // Context: the ad hoc idea is gathered, the pending scan idea held.
    let gathered = drain_context(&app).await;
    assert!(gathered.contains(&id_b), "{gathered:?}");
    assert!(
        !gathered.contains(&id_d),
        "a scan idea gathered while paused"
    );
    assert_eq!(idea(&app, &id_d).await["status"], "pending");

    // Grading: the ad hoc idea is claimed, the ready scan idea held.
    store_context(&app, &id_b).await;
    let claimed = drain_analysis(&app).await;
    assert!(claimed.contains(&id_b), "{claimed:?}");
    assert!(!claimed.contains(&id_a), "a scan idea claimed while paused");
    assert_eq!(idea(&app, &id_a).await["status"], "ready");

    // Analyze on A's symbol returns the scan idea and makes it the
    // operator's request: claimable while paused, and not counted against
    // the ad hoc cap.
    let (_, before) = call(&app, "GET", "/ideas/budget", None, HUMAN).await;
    let (s, v) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": a})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v, json!({"id": id_a, "existing": true}));
    let row = idea(&app, &id_a).await;
    assert_eq!(
        (row["origin"].as_str(), row["requested_by"].as_str()),
        (Some("scan"), Some("it"))
    );
    let (_, after) = call(&app, "GET", "/ideas/budget", None, HUMAN).await;
    assert_eq!(after["adhoc_today"], before["adhoc_today"]);
    let claimed = drain_analysis(&app).await;
    assert!(
        claimed.contains(&id_a),
        "a requested scan idea is claimable: {claimed:?}"
    );

    // Unpaused, the held scan idea is gathered and graded as before. Analyze
    // marks it while not paused too.
    unpause(&pool).await;
    let gathered = drain_context(&app).await;
    assert!(gathered.contains(&id_d), "{gathered:?}");
    store_context(&app, &id_d).await;
    assert!(idea(&app, &id_d).await["requested_by"].is_null());
    let (s, _) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": d})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(idea(&app, &id_d).await["requested_by"], "it");
    let claimed = drain_analysis(&app).await;
    assert!(claimed.contains(&id_d), "{claimed:?}");

    for sym in [a, b, c, d] {
        cleanup(&pool, &sym).await;
    }
    sqlx::query("DELETE FROM idea_scans WHERE session_date IN ($1::date, $2::date)")
        .bind(posted)
        .bind(refused)
        .execute(&pool)
        .await
        .unwrap();
    unpause(&pool).await;
}

/// Unpaused, a ready scan idea is claimable as ever, and Analyze leaves a
/// scan idea already being analysed unmarked.
#[tokio::test]
#[ignore]
async fn analyze_marks_a_scan_idea_still_being_analysed() {
    let pool = pool().await;
    let app = app(&pool, cfg());
    let date = "2099-12-28";
    let sym = symbol();
    let id = scan_idea(&app, date, &sym).await;
    assert!(drain_context(&app).await.contains(&id));
    store_context(&app, &id).await;
    let claimed = drain_analysis(&app).await;
    assert!(
        claimed.contains(&id),
        "unpaused, a scan idea is claimed: {claimed:?}"
    );
    // Analyzing now: Analyze returns it and marks it, so a run that lapses
    // back to ready while the scan is paused is not held.
    let (s, v) = call(
        &app,
        "POST",
        "/ideas/analyze",
        Some(json!({"symbol": sym})),
        HUMAN,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["id"], id.as_str());
    let row = idea(&app, &id).await;
    assert_eq!(row["status"], "analyzing");
    assert!(!row["requested_by"].is_null(), "{row}");
    cleanup(&pool, &sym).await;
    sqlx::query("DELETE FROM idea_scans WHERE session_date = $1::date")
        .bind(date)
        .execute(&pool)
        .await
        .unwrap();
}
