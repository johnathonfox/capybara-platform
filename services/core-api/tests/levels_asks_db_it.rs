//! Postgres-gated "Ask the analyst" queue (DECISIONS 24, migration 0028).
//! Run with `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
//!    cargo test -p core-api --test levels_asks_db_it -- --ignored --test-threads=1`.
//!
//! The lifecycle through the real writers: create within the open and daily
//! limits, claim within the daily cost cap, report, and what time decides
//! (an unclaimed ask expires; a lapsed claim fails at its cap).

use chrono::{Duration, Utc};
use contracts::levels_ask::{status, AnalystBar, AnalystContext, AnalystProposal, AnalystRun};
use core_api::analyst::db::{self, Claim, CreateRefused, NewAsk};
use core_api::analyst::http::check_against;
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use std::str::FromStr;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE levels_asks")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn context() -> AnalystContext {
    AnalystContext {
        instrument_id: "AAPL.US".into(),
        symbol: "AAPL".into(),
        side: "buy".into(),
        entry: d("100"),
        from_quote: false,
        atr14: d("2"),
        bars: vec![AnalystBar {
            date: "2026-10-16".into(),
            high: d("101"),
            low: d("99"),
            close: d("100"),
        }],
        rule_stop: d("98"),
        rule_target: d("104"),
        gap_p1_pct: None,
        gap_p99_pct: None,
        gap_samples: None,
    }
}

async fn ask(
    pool: &sqlx::PgPool,
    max_open: i64,
    daily_max: i64,
) -> Result<db::AskRow, CreateRefused> {
    let ctx = context();
    db::create(
        pool,
        NewAsk {
            instrument_id: "AAPL.US",
            side: "buy",
            entry: d("100"),
            from_quote: false,
            context: &ctx,
            created_by: "operator",
        },
        max_open,
        daily_max,
        Utc::now() - Duration::hours(1),
        120,
    )
    .await
    .unwrap()
}

fn run(cost: &str) -> AnalystRun {
    AnalystRun {
        cost_usd: d(cost),
        tokens_in: Some(900),
        tokens_out: Some(200),
        model: Some("claude-test".into()),
        fingerprint: serde_json::from_value(serde_json::json!({"scheme": 1, "roles": [{
            "role": "r", "id": "ffff", "prompt": "p", "model": "m", "tier": "frontier",
            "max_tokens": 1, "temperature": "0", "input": "i", "calls": 1}]}))
        .ok(),
    }
}

#[tokio::test]
#[ignore]
async fn an_ask_is_claimed_answered_and_checked() {
    let pool = pool().await;
    let a = ask(&pool, 2, 20).await.expect("queued");
    assert_eq!(a.status, status::QUEUED);
    assert!(db::is_ask_id(&a.id));
    let day = Utc::now() - Duration::hours(1);
    let Claim::Work {
        ask: claimed,
        remaining,
    } = db::claim(&pool, d("0.25"), d("2"), day, 120, 120)
        .await
        .unwrap()
    else {
        panic!("expected work");
    };
    assert_eq!(claimed.id, a.id);
    assert_eq!(remaining, d("1.75"));
    // Nothing else is queued.
    assert!(matches!(
        db::claim(&pool, d("0.25"), d("2"), day, 120, 120)
            .await
            .unwrap(),
        Claim::Nothing
    ));
    let proposal = AnalystProposal {
        stop: d("97"),
        target: d("106"),
        stated_risk_reward: Some(d("2")),
        rationale: "below the 2-day low".into(),
    };
    let check = check_against(&context(), &proposal);
    let done = db::report_result(&pool, &a.id, &run("0.04"), &proposal, &check)
        .await
        .unwrap();
    let id_stored: Option<String> = sqlx::query_scalar(
        "SELECT fingerprint -> 'roles' -> 0 ->> 'id' FROM levels_asks WHERE id = $1",
    )
    .bind(&a.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(id_stored.as_deref(), Some("ffff"));
    assert_eq!(done.status, status::DONE);
    assert_eq!(done.cost_usd, d("0.04"));
    let view = core_api::analyst::http::view(&db::get(&pool, &a.id, 120).await.unwrap());
    assert_eq!(view.proposal.unwrap().stop, d("97"));
    assert!(view.check.unwrap().ok);
    assert_eq!(view.model.as_deref(), Some("claude-test"));
    // A second report for a finished ask is refused.
    assert!(matches!(
        db::report_fail(&pool, &a.id, &run("0"), "late").await,
        Err(db::AskDbError::NotClaimed(_))
    ));
}

#[tokio::test]
#[ignore]
async fn the_open_and_daily_limits_hold() {
    let pool = pool().await;
    ask(&pool, 2, 3).await.unwrap();
    ask(&pool, 2, 3).await.unwrap();
    assert!(matches!(
        ask(&pool, 2, 3).await,
        Err(CreateRefused::TooManyOpen { open: 2, max: 2 })
    ));
    // Finish one: a third is allowed by the open limit, a fourth is not by
    // the daily one.
    let day = Utc::now() - Duration::hours(1);
    let Claim::Work { ask: a, .. } = db::claim(&pool, d("0.25"), d("2"), day, 120, 120)
        .await
        .unwrap()
    else {
        panic!("expected work");
    };
    db::report_fail(&pool, &a.id, &run("0.01"), "no answer")
        .await
        .unwrap();
    ask(&pool, 2, 3).await.unwrap();
    let Claim::Work { ask: b, .. } = db::claim(&pool, d("0.25"), d("2"), day, 120, 120)
        .await
        .unwrap()
    else {
        panic!("expected work");
    };
    db::report_fail(&pool, &b.id, &run("0.01"), "no answer")
        .await
        .unwrap();
    assert!(matches!(
        ask(&pool, 2, 3).await,
        Err(CreateRefused::DailyMax { today: 3, max: 3 })
    ));
}

#[tokio::test]
#[ignore]
async fn the_daily_cost_cap_counts_spend_and_every_claim_in_flight() {
    let pool = pool().await;
    let day = Utc::now() - Duration::hours(1);
    for _ in 0..2 {
        ask(&pool, 5, 20).await.unwrap();
    }
    // $0.30 cap: one $0.25 claim fits, a second would pass it while the
    // first is in flight.
    let Claim::Work { ask: a, .. } = db::claim(&pool, d("0.25"), d("0.30"), day, 120, 120)
        .await
        .unwrap()
    else {
        panic!("expected work");
    };
    assert!(matches!(
        db::claim(&pool, d("0.25"), d("0.30"), day, 120, 120)
            .await
            .unwrap(),
        Claim::BudgetExhausted { .. }
    ));
    // Reported at $0.04, the next claim fits again ($0.04 + $0.25 <= $0.30).
    db::report_fail(&pool, &a.id, &run("0.04"), "x")
        .await
        .unwrap();
    assert!(matches!(
        db::claim(&pool, d("0.25"), d("0.30"), day, 120, 120)
            .await
            .unwrap(),
        Claim::Work { .. }
    ));
}

#[tokio::test]
#[ignore]
async fn time_expires_an_unclaimed_ask_and_fails_a_lapsed_claim_at_its_cap() {
    let pool = pool().await;
    let a = ask(&pool, 5, 20).await.unwrap();
    sqlx::query("UPDATE levels_asks SET created_at = now() - interval '10 minutes' WHERE id = $1")
        .bind(&a.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        db::get(&pool, &a.id, 120).await.unwrap().status,
        status::EXPIRED
    );

    let b = ask(&pool, 5, 20).await.unwrap();
    let day = Utc::now() - Duration::hours(1);
    assert!(matches!(
        db::claim(&pool, d("0.25"), d("2"), day, 120, 120)
            .await
            .unwrap(),
        Claim::Work { .. }
    ));
    sqlx::query("UPDATE levels_asks SET lease_until = now() - interval '1 second' WHERE id = $1")
        .bind(&b.id)
        .execute(&pool)
        .await
        .unwrap();
    let lapsed = db::get(&pool, &b.id, 120).await.unwrap();
    assert_eq!(lapsed.status, status::FAILED);
    assert_eq!(lapsed.cost_usd, d("0.25"), "counted at its cap");
    // Its late report is refused.
    assert!(matches!(
        db::report_fail(&pool, &b.id, &run("0.02"), "late").await,
        Err(db::AskDbError::NotClaimed(_))
    ));
}
