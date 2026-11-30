//! Postgres-gated index watch store (DECISIONS 44, migration 0031).
//! Run with `SUBMIT_TEST_URL=postgres://trading:trading@localhost:5432/trading \
//!    cargo test -p core-api --test watch_db_it -- --ignored --test-threads=1`.
//!
//! Events and news deduplicate; news is queued for triage only when triage
//! is on and it is fresh; a claim respects the day's cap; a triage becomes
//! an event by core-api's rule alone; a lapsed claim fails at its cap.

use chrono::{Duration, Utc};
use contracts::watch::{NewWatchEvent, NewWatchNews, NewsTriage, TriageReport};
use core_api::watch::db::{self, Claim, EventQuery, WatchDbError};
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use std::str::FromStr;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE watch_events, watch_news, watch_board RESTART IDENTITY")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn ev(key: &str, notify: bool) -> NewWatchEvent {
    NewWatchEvent {
        dedupe_key: key.into(),
        kind: "move".into(),
        symbol: "NVDA".into(),
        severity: "warn".into(),
        title: "NVDA DOWN 1.6 ATR IN 30 MIN".into(),
        detail: "x".into(),
        url: None,
        observed_at_ns: Utc::now().timestamp_nanos_opt().unwrap(),
        notify,
    }
}

fn news(key: &str, age: Duration) -> NewWatchNews {
    NewWatchNews {
        dedupe_key: key.into(),
        published_at_ns: (Utc::now() - age).timestamp_nanos_opt().unwrap(),
        publisher: Some("Benzinga".into()),
        headline: format!("headline {key}"),
        summary: None,
        url: Some(format!("https://example.com/{key}")),
        symbols: vec!["NVDA".into(), "AMD".into()],
    }
}

fn day_start() -> chrono::DateTime<Utc> {
    Utc::now() - Duration::hours(1)
}

#[tokio::test]
#[ignore]
async fn events_dedupe_and_the_cursor_reads_oldest_first() {
    let pool = pool().await;
    assert_eq!(db::latest_event_id(&pool).await.unwrap(), 0);
    let n = db::insert_events(&pool, &[ev("a", true), ev("b", false), ev("a", true)])
        .await
        .unwrap();
    assert_eq!(n, 2);
    let n = db::insert_events(&pool, &[ev("a", true), ev("c", true)])
        .await
        .unwrap();
    assert_eq!(n, 1);
    // A skipped conflict still spends a sequence value: ids are ordered,
    // not dense.
    let latest = db::latest_event_id(&pool).await.unwrap();

    let after = db::list_events(
        &pool,
        &EventQuery {
            after_id: Some(0),
            notify_only: true,
            limit: 50,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let titles: Vec<bool> = after.iter().map(|e| e.notify).collect();
    assert_eq!(titles, vec![true, true], "notify-only");
    assert!(after[0].id < after[1].id, "oldest first after the cursor");
    assert_eq!(after[1].id, latest);
    let none_after = db::list_events(
        &pool,
        &EventQuery {
            after_id: Some(latest),
            limit: 50,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(none_after.is_empty());

    let newest = db::list_events(
        &pool,
        &EventQuery {
            symbol: Some("NVDA".into()),
            limit: 2,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(newest.len(), 2);
    assert_eq!(newest[0].id, latest, "newest first without a cursor");
    assert!(!newest[1].notify);
}

#[tokio::test]
#[ignore]
async fn news_is_queued_only_when_triage_is_on_and_fresh() {
    let pool = pool().await;
    let now = Utc::now();
    let n = db::insert_news(
        &pool,
        &[
            news("fresh", Duration::minutes(5)),
            news("old", Duration::hours(8)),
            news("fresh", Duration::minutes(5)),
        ],
        true,
        6 * 3600,
        now,
    )
    .await
    .unwrap();
    assert_eq!(n, 2);
    db::insert_news(
        &pool,
        &[news("off", Duration::minutes(1))],
        false,
        6 * 3600,
        now,
    )
    .await
    .unwrap();
    let items = db::list_news(&pool, Some("AMD"), 10).await.unwrap();
    let states: Vec<(String, String)> = items
        .iter()
        .map(|i| (i.headline.clone(), i.triage_state.clone()))
        .collect();
    assert_eq!(
        states,
        vec![
            ("headline off".into(), "skipped".into()),
            ("headline fresh".into(), "pending".into()),
            ("headline old".into(), "skipped".into()),
        ]
    );
    let (_, _, pending) = db::budget(&pool, day_start()).await.unwrap();
    assert_eq!(pending, 1);
}

#[tokio::test]
#[ignore]
async fn a_triage_becomes_an_event_by_the_rule_and_the_cap_holds() {
    let pool = pool().await;
    db::insert_news(
        &pool,
        &[
            news("one", Duration::minutes(3)),
            news("two", Duration::minutes(2)),
        ],
        true,
        6 * 3600,
        Utc::now(),
    )
    .await
    .unwrap();

    // The cap: 0.10 + 0.10 reserved would pass a 0.15 cap.
    let first = match db::claim(&pool, d("0.10"), d("0.15"), day_start(), 120)
        .await
        .unwrap()
    {
        Claim::Work { item, remaining } => {
            assert_eq!(remaining, d("0.05"));
            item
        }
        other => panic!("expected work, got {other:?}"),
    };
    assert_eq!(first.headline, "headline two", "newest first");
    match db::claim(&pool, d("0.10"), d("0.15"), day_start(), 120)
        .await
        .unwrap()
    {
        Claim::BudgetExhausted { reserved, .. } => assert_eq!(reserved, d("0.10")),
        other => panic!("expected the cap, got {other:?}"),
    }

    let rep = TriageReport {
        triage: NewsTriage {
            sentiment: "negative".into(),
            impact: "major".into(),
            note: "Export restrictions widened".into(),
        },
        cost_usd: d("0.0004"),
        model: Some("deepseek-chat".into()),
    };
    let (item, event) = db::report(&pool, first.id, &rep).await.unwrap();
    assert_eq!(item.triage_state, "done");
    let event = event.expect("negative major is an event");
    assert_eq!(event.severity, "page");
    assert!(event.notify);
    assert_eq!(event.news_id, Some(first.id));
    assert_eq!(event.symbol, "NVDA,AMD");

    // A second report for the same item is refused: it is no longer claimed.
    assert!(matches!(
        db::report(&pool, first.id, &rep).await,
        Err(WatchDbError::NotClaimed(_))
    ));

    // The spend is the reported cost, so the next claim fits now.
    let second = match db::claim(&pool, d("0.10"), d("0.15"), day_start(), 120)
        .await
        .unwrap()
    {
        Claim::Work { item, .. } => item,
        other => panic!("expected work, got {other:?}"),
    };
    let quiet = TriageReport {
        triage: NewsTriage {
            sentiment: "positive".into(),
            impact: "minor".into(),
            note: String::new(),
        },
        cost_usd: d("0.0003"),
        model: None,
    };
    let (_, event) = db::report(&pool, second.id, &quiet).await.unwrap();
    assert!(event.is_none(), "positive minor stays on the board");
    let (spent, reserved, pending) = db::budget(&pool, day_start()).await.unwrap();
    assert_eq!((spent, reserved, pending), (d("0.0007"), d("0"), 0));
}

#[tokio::test]
#[ignore]
async fn a_lapsed_claim_fails_at_its_cap_and_a_failure_is_recorded() {
    let pool = pool().await;
    db::insert_news(
        &pool,
        &[
            news("lapse", Duration::minutes(3)),
            news("fails", Duration::minutes(4)),
        ],
        true,
        6 * 3600,
        Utc::now(),
    )
    .await
    .unwrap();
    let Claim::Work { item: lapsing, .. } = db::claim(&pool, d("0.05"), d("10"), day_start(), 0)
        .await
        .unwrap()
    else {
        panic!("expected work")
    };
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    // The next claim settles the lapsed one first.
    let Claim::Work { item: failing, .. } = db::claim(&pool, d("0.05"), d("10"), day_start(), 120)
        .await
        .unwrap()
    else {
        panic!("expected work")
    };
    assert_ne!(lapsing.id, failing.id);
    db::fail(&pool, failing.id, d("0.001"), "unparseable")
        .await
        .unwrap();
    assert!(matches!(
        db::fail(&pool, failing.id, d("0"), "again").await,
        Err(WatchDbError::NotClaimed(_))
    ));
    let items = db::list_news(&pool, None, 10).await.unwrap();
    let by = |id| items.iter().find(|i| i.id == id).unwrap();
    assert_eq!(by(lapsing.id).triage_state, "failed");
    assert_eq!(by(lapsing.id).triage_error.as_deref(), Some("lease_lapsed"));
    assert_eq!(by(failing.id).triage_error.as_deref(), Some("unparseable"));
    let (spent, _, _) = db::budget(&pool, day_start()).await.unwrap();
    assert_eq!(spent, d("0.051"));
}

#[tokio::test]
#[ignore]
async fn the_board_is_one_row_replaced() {
    let pool = pool().await;
    assert!(db::get_board(&pool).await.unwrap().is_none());
    let hb = serde_json::json!({"last_tick_ns": 1});
    db::put_board(&pool, &serde_json::json!({"rows": [1]}), &hb)
        .await
        .unwrap();
    db::put_board(&pool, &serde_json::json!({"rows": [2]}), &hb)
        .await
        .unwrap();
    let (board, _, _) = db::get_board(&pool).await.unwrap().unwrap();
    assert_eq!(board, serde_json::json!({"rows": [2]}));
}
