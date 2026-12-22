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
    sqlx::query("TRUNCATE watch_events, watch_news, watch_board, watch_grades, watch_recommendations, watch_scores, watch_sweeps, watch_morning, watch_short_volume, watch_earnings, watch_eps_surprises, watch_reviews RESTART IDENTITY")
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

/// A one-role run fingerprint whose id is `id`.
fn print(id: &str) -> contracts::run_fingerprint::RunFingerprint {
    use contracts::run_fingerprint::{RoleFingerprint, RunFingerprint, SCHEME};
    RunFingerprint {
        scheme: SCHEME,
        roles: vec![RoleFingerprint {
            role: "r".into(),
            id: id.into(),
            prompt: "p".into(),
            model: "m".into(),
            tier: "cheap".into(),
            max_tokens: 1,
            temperature: "0".into(),
            input: "i".into(),
            calls: 1,
        }],
    }
}

/// The stored run's first role id, read the way migration 0043 says to.
async fn stored_role_id(pool: &sqlx::PgPool, table: &str, id: i64) -> Option<String> {
    sqlx::query_scalar(&format!(
        "SELECT fingerprint -> 'roles' -> 0 ->> 'id' FROM {table} WHERE id = $1"
    ))
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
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
        fingerprint: None,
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
        fingerprint: None,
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
    db::fail(
        &pool,
        failing.id,
        d("0.001"),
        "unparseable",
        Some(&print("dddd")),
    )
    .await
    .unwrap();
    assert_eq!(
        stored_role_id(&pool, "watch_news", failing.id)
            .await
            .as_deref(),
        Some("dddd")
    );
    assert!(matches!(
        db::fail(&pool, failing.id, d("0"), "again", None).await,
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

fn new_rec(key: &str, action: &str) -> contracts::watch::NewRecommendation {
    contracts::watch::NewRecommendation {
        dedupe_key: key.into(),
        source: "rules".into(),
        action: action.into(),
        horizon: "1-5d".into(),
        why: "Direction +45 (1-5d); risk normal.".into(),
        evidence_for: vec!["breadth 70% above 20-day".into()],
        evidence_against: vec![],
        invalidation: vec!["direction back under +20".into()],
        issued_at_ns: (Utc::now() - Duration::hours(2))
            .timestamp_nanos_opt()
            .unwrap(),
        expires_at_ns: None,
        soxl_price: d("40"),
        scores: Some(serde_json::json!({"direction": 45})),
        model: None,
        constituent_prices: [("NVDA", "100"), ("AMD", "50")]
            .iter()
            .map(|(k, v)| (k.to_string(), d(v)))
            .collect(),
        constituent_weights: [("NVDA", "60"), ("AMD", "40")]
            .iter()
            .map(|(k, v)| (k.to_string(), d(v)))
            .collect(),
        version: Some(2),
    }
}

#[tokio::test]
#[ignore]
async fn recommendations_are_graded_by_core_api_and_add_up_to_a_record() {
    use contracts::watch::NewGrade;
    use core_api::watch::desk;
    let pool = pool().await;
    let a = desk::insert_recommendation(&pool, &new_rec("r1", "consider_entry"))
        .await
        .unwrap()
        .unwrap();
    assert!(
        desk::insert_recommendation(&pool, &new_rec("r1", "consider_entry"))
            .await
            .unwrap()
            .is_none(),
        "a repost is a no-op"
    );
    let b = desk::insert_recommendation(&pool, &new_rec("r2", "stay_flat"))
        .await
        .unwrap()
        .unwrap();
    let now = Utc::now().timestamp_nanos_opt().unwrap();
    // NVDA +2%, AMD -1%: 0.6*2 - 0.4*1 = +0.8% on the index weights. SOXL
    // falls, and does not decide the call.
    let prices =
        |nvda: &str, amd: &str| -> std::collections::BTreeMap<String, rust_decimal::Decimal> {
            [("NVDA", nvda), ("AMD", amd)]
                .iter()
                .map(|(k, v)| (k.to_string(), d(v)))
                .collect()
        };
    let g = |h: &str, p: &str| NewGrade {
        horizon: h.into(),
        at_ns: now,
        price: d(p),
        constituent_prices: prices("102", "49.5"),
    };
    let ga = desk::insert_grade(&pool, a, &g("1h", "39"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ga.composite_return_pct, Some(d("0.80")));
    assert_eq!(ga.constituents_used, Some(2));
    assert_eq!(
        (ga.return_pct, ga.hit),
        (d("-2.50"), Some(true)),
        "judged on the composite"
    );
    assert!(
        desk::insert_grade(&pool, a, &g("1h", "30"))
            .await
            .unwrap()
            .is_none(),
        "written once"
    );
    let gb = desk::insert_grade(&pool, b, &g("1h", "39"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(gb.hit, Some(false), "stay flat, and the constituents rose");
    assert!(matches!(
        desk::insert_grade(&pool, b, &g("2h", "41")).await,
        Err(desk::GradeError::Bad(_))
    ));
    // Pricing only AMD (40% of the weight) is not enough.
    let thin = NewGrade {
        horizon: "close".into(),
        at_ns: now,
        price: d("39"),
        constituent_prices: [("AMD".to_string(), d("49"))].into_iter().collect(),
    };
    assert!(matches!(
        desk::insert_grade(&pool, a, &thin).await,
        Err(desk::GradeError::Bad(_))
    ));
    let early = NewGrade {
        horizon: "close".into(),
        at_ns: 0,
        price: d("41"),
        constituent_prices: prices("1", "1"),
    };
    assert!(matches!(
        desk::insert_grade(&pool, a, &early).await,
        Err(desk::GradeError::Bad(_))
    ));

    let open = desk::open_grades(&pool).await.unwrap();
    assert_eq!(open.len(), 2);
    assert_eq!(open[0].graded, vec!["1h".to_string()]);

    let recs = desk::list_recommendations(&pool, Some("rules"), 10)
        .await
        .unwrap();
    assert_eq!(recs.len(), 2);
    let ra = recs.iter().find(|r| r.id == a).unwrap();
    assert_eq!(ra.grades.len(), 1);
    assert_eq!(
        ra.invalidation,
        vec!["direction back under +20".to_string()]
    );

    let rec = desk::record(&pool).await.unwrap();
    let row = rec.iter().find(|r| r.action == "consider_entry").unwrap();
    assert_eq!(
        (row.graded, row.hits, row.hit_rate_pct),
        (1, 1, Some(d("100.0")))
    );
    assert_eq!(row.mean_return_pct, Some(d("-2.50")));
    assert_eq!(row.mean_composite_return_pct, Some(d("0.80")));
}

#[tokio::test]
#[ignore]
async fn the_record_never_pools_versions_and_names_the_current_ones() {
    use contracts::watch::NewGrade;
    use core_api::watch::{desk, sweep};
    let pool = pool().await;
    for (key, version, nvda) in [
        ("a", Some(1), "110"),
        ("b", Some(2), "90"),
        ("c", None, "110"),
    ] {
        let mut r = new_rec(key, "consider_entry");
        r.version = version;
        let id = desk::insert_recommendation(&pool, &r)
            .await
            .unwrap()
            .unwrap();
        let g = NewGrade {
            horizon: "1d".into(),
            at_ns: Utc::now().timestamp_nanos_opt().unwrap(),
            price: d("41"),
            constituent_prices: [("NVDA", nvda), ("AMD", "50")]
                .iter()
                .map(|(k, v)| (k.to_string(), d(v)))
                .collect(),
        };
        desk::insert_grade(&pool, id, &g).await.unwrap().unwrap();
    }
    let rec = desk::record(&pool).await.unwrap();
    assert_eq!(
        rec.iter()
            .map(|r| (r.version, r.graded, r.hits))
            .collect::<Vec<_>>(),
        vec![(Some(2), 1, 0), (Some(1), 1, 1), (None, 1, 1)],
        "newest first, unversioned last, never summed"
    );
    let versions = desk::record_versions(&pool).await.unwrap();
    let current: Vec<_> = versions
        .iter()
        .filter(|v| v.current)
        .map(|v| (v.source.as_str(), v.version, v.recommendations))
        .collect();
    assert_eq!(
        current,
        vec![("rules", Some(2), 1), ("sweep", Some(sweep::VERSION), 0)],
        "a sweep version with nothing yet is still the current one"
    );
}

/// Migration 0044 labels what was stored before the column, with the run
/// log's two corrections and the rules' cut at W10's deploy.
#[tokio::test]
#[ignore]
async fn stored_recommendations_get_the_versions_the_run_log_gives_them() {
    let pool = pool().await;
    for (id, version, created) in [
        (1, 2, "2026-11-30 19:00+00"),
        (2, 2, "2026-11-30 21:00+00"),
        (3, 5, "2026-12-01 10:00+00"),
        (4, 5, "2026-12-01 18:00+00"),
        (5, 9, "2026-12-10 18:00+00"),
    ] {
        sqlx::query(
            "INSERT INTO watch_sweeps (id, state, tier, wake, input, run_cap_usd, version, created_at) \
             VALUES ($1, 'done', 'cheap', 'w', '{}', 0, $2, $3::timestamptz)",
        )
        .bind(id as i64)
        .bind(version)
        .bind(created)
        .execute(&pool)
        .await
        .unwrap();
        let mut r = new_rec(&format!("sweep:{id}"), "wait");
        r.source = "sweep".into();
        r.version = None;
        core_api::watch::desk::insert_recommendation(&pool, &r)
            .await
            .unwrap();
    }
    for (as_of, name) in [
        ("2026-12-02 00:00+00", "Watch events (24h)"),
        ("2026-12-03 20:00+00", "Earnings by next session"),
    ] {
        sqlx::query(
            "INSERT INTO watch_scores (as_of, risk_level, stance, payload) \
             VALUES ($1::timestamptz, 'low', 'wait', $2)",
        )
        .bind(as_of)
        .bind(serde_json::json!({"risk": {"contributions": [{"name": name, "value": "low"}]}}))
        .execute(&pool)
        .await
        .unwrap();
    }
    for (key, issued) in [
        ("r-old", "2026-12-03 19:00+00"),
        ("r-new", "2026-12-03 21:00+00"),
    ] {
        let mut r = new_rec(key, "wait");
        r.version = None;
        core_api::watch::desk::insert_recommendation(&pool, &r)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE watch_recommendations SET issued_at = $2::timestamptz WHERE dedupe_key = $1",
        )
        .bind(key)
        .bind(issued)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::raw_sql(include_str!(
        "../migrations/0044_recommendation_versions.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let got: Vec<(String, Option<i32>)> =
        sqlx::query_as("SELECT dedupe_key, version FROM watch_recommendations ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    let got: Vec<(&str, Option<i32>)> = got.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    assert_eq!(
        got,
        vec![
            ("sweep:1", Some(1)),
            ("sweep:2", Some(2)),
            ("sweep:3", Some(5)),
            ("sweep:4", Some(6)),
            ("sweep:5", Some(9)),
            ("r-old", Some(1)),
            ("r-new", Some(2)),
        ]
    );
}

#[tokio::test]
#[ignore]
async fn scores_keep_a_history_and_the_latest() {
    use contracts::watch::{DeskScores, NewsMood, RiskScore};
    use core_api::watch::desk;
    let pool = pool().await;
    assert!(desk::latest_scores(&pool).await.unwrap().is_none());
    for (i, stance) in ["wait", "consider_entry"].iter().enumerate() {
        let s = DeskScores {
            as_of_ns: (Utc::now() - Duration::minutes(10 - i as i64))
                .timestamp_nanos_opt()
                .unwrap(),
            direction: None,
            risk: RiskScore {
                level: "normal".into(),
                contributions: vec![],
            },
            mood: NewsMood {
                value: None,
                positive: 0,
                neutral: 0,
                negative: 0,
                major: 0,
            },
            stance: stance.to_string(),
            why: "w".into(),
            soxl_last: None,
        };
        desk::insert_scores(&pool, &s).await.unwrap();
    }
    let latest = desk::latest_scores(&pool).await.unwrap().unwrap();
    assert_eq!(latest["stance"], "consider_entry");
    let h = desk::score_history(&pool, 1).await.unwrap();
    assert_eq!(
        h.iter().map(|p| p.stance.as_str()).collect::<Vec<_>>(),
        vec!["wait", "consider_entry"]
    );
}

fn sweep_cfg() -> core_api::watch::sweep::SweepConfig {
    core_api::watch::sweep::SweepConfig {
        enabled: true,
        interval_mins: 30,
        min_gap_mins: 5,
        lease_secs: 300,
        daily_cap_usd: d("5"),
    }
}

fn sweep_out(action: &str) -> contracts::watch::SweepOutput {
    contracts::watch::SweepOutput {
        risk_level: "elevated".into(),
        action: action.into(),
        horizon: "1-5d".into(),
        thesis: "Breadth is thin and the composite sits under its 20-day average.".into(),
        evidence_for: vec!["3 of 10 heaviest names above SMA20".into()],
        evidence_against: vec![],
        invalidation: vec!["composite closes above SMA20".into()],
        expires_in_mins: 60,
    }
}

async fn board_with_prices(pool: &sqlx::PgPool) {
    let board = serde_json::json!({
        "as_of_ns": 0, "move_window_mins": 30,
        "weights": { "NVDA": "8.21", "AMD": "9.22" },
        "rows": [
            { "symbol": "INDEX", "role": "composite", "last": "82" },
            { "symbol": "SOXL", "role": "fund", "last": "40.5" },
            { "symbol": "NVDA", "role": "constituent", "last": "150" },
            { "symbol": "AMD", "role": "constituent", "last": "210" }
        ]
    });
    sqlx::query("INSERT INTO watch_board (board, heartbeat) VALUES ($1, '{}')")
        .bind(board)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore]
async fn a_sweep_is_claimed_when_due_and_a_changed_answer_becomes_a_recommendation() {
    use core_api::watch::sweep::{self, Claim as SClaim};
    let pool = pool().await;
    board_with_prices(&pool).await;
    let cfg = sweep_cfg();
    let claim = |cap: &str| {
        let pool = pool.clone();
        let cfg = cfg.clone();
        let cap = d(cap);
        async move {
            sweep::claim(
                &pool,
                &cfg,
                d("0.05"),
                d("0.50"),
                cap,
                day_start(),
                Utc::now(),
            )
            .await
            .unwrap()
        }
    };

    // The first sweep is due at once, on the cheap tier with nothing waking it.
    let SClaim::Work(c) = claim("10").await else {
        panic!("first sweep not due")
    };
    assert_eq!(c.tier, "cheap");
    assert_eq!(c.input.wake, "first sweep");
    assert_eq!(
        c.input.board.len(),
        3,
        "SOXL's own row is not in the snapshot"
    );
    // Not due again inside the interval.
    assert!(matches!(claim("10").await, SClaim::NotDue));

    let rec = sweep::report(
        &pool,
        c.id,
        &contracts::watch::SweepReport {
            output: sweep_out("no_new_entries"),
            cost_usd: d("0.01"),
            model: Some("claude-haiku-5-5".into()),
            fingerprint: Some(print("aaaa")),
        },
    )
    .await
    .unwrap();
    let rec_id = rec.expect("the first answer is a change");
    assert_eq!(
        stored_role_id(&pool, "watch_sweeps", c.id).await.as_deref(),
        Some("aaaa")
    );
    // The recommendation carries the version its sweep was claimed under.
    let v: Option<i32> =
        sqlx::query_scalar("SELECT version FROM watch_recommendations WHERE id = $1")
            .bind(rec_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(v, Some(sweep::VERSION));
    let agents = core_api::watch::desk::record_agents(&pool).await.unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(
        (agents[0].version, agents[0].id.as_str(), agents[0].runs),
        (sweep::VERSION, "aaaa", 1)
    );
    let recs = core_api::watch::desk::list_recommendations(&pool, None, 10)
        .await
        .unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].id, rec_id);
    assert_eq!(recs[0].source, "sweep");
    assert_eq!(recs[0].soxl_price, d("40.5"));
    // A second report of the same sweep is refused.
    assert!(matches!(
        sweep::report(
            &pool,
            c.id,
            &contracts::watch::SweepReport {
                output: sweep_out("wait"),
                cost_usd: d("0"),
                model: None,
                fingerprint: None,
            }
        )
        .await,
        Err(sweep::SweepError::NotClaimed(_))
    ));

    // A page wakes the next one early, past the minimum gap, on the frontier tier.
    sqlx::query("UPDATE watch_sweeps SET created_at = now() - interval '6 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let mut page = ev("page-1", true);
    page.severity = "page".into();
    db::insert_events(&pool, &[page]).await.unwrap();
    let SClaim::Work(c2) = claim("10").await else {
        panic!("a page should wake a sweep")
    };
    assert_eq!(c2.tier, "frontier");
    assert!(c2.input.wake.contains("1 page(s)"), "{}", c2.input.wake);
    assert_eq!(
        c2.input.previous.as_ref().map(|p| p.action.as_str()),
        Some("no_new_entries")
    );
    assert_eq!(c2.input.events.len(), 1);

    // The same action again is no new recommendation.
    let rec = sweep::report(
        &pool,
        c2.id,
        &contracts::watch::SweepReport {
            output: sweep_out("no_new_entries"),
            cost_usd: d("0.20"),
            model: Some("claude-opus-5-5".into()),
            fingerprint: None,
        },
    )
    .await
    .unwrap();
    assert!(rec.is_none());

    // Sweep spend shares the desk's cap with triage: 0.21 spent, a frontier
    // claim (0.50) would pass a 0.60 cap.
    let (spent, _, _) = db::budget(&pool, day_start()).await.unwrap();
    assert_eq!(spent, d("0.21"));
    sqlx::query("UPDATE watch_sweeps SET created_at = now() - interval '6 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let mut page = ev("page-2", true);
    page.severity = "page".into();
    db::insert_events(&pool, &[page]).await.unwrap();
    assert!(matches!(
        claim("0.60").await,
        SClaim::BudgetExhausted { .. }
    ));

    // And the sweep's own share: under the desk's $10, over a $0.60 sweep cap.
    let mut tight = sweep_cfg();
    tight.daily_cap_usd = d("0.60");
    assert!(matches!(
        sweep::claim(
            &pool,
            &tight,
            d("0.05"),
            d("0.50"),
            d("10"),
            day_start(),
            Utc::now()
        )
        .await
        .unwrap(),
        SClaim::BudgetExhausted { .. }
    ));

    let listed = sweep::list(&pool, 10).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[1].recommendation_id, Some(rec_id));
}

#[tokio::test]
#[ignore]
async fn a_lapsed_sweep_fails_at_its_cap() {
    use core_api::watch::sweep::{self, Claim as SClaim};
    let pool = pool().await;
    let cfg = sweep_cfg();
    let SClaim::Work(c) = sweep::claim(
        &pool,
        &cfg,
        d("0.05"),
        d("0.50"),
        d("10"),
        day_start(),
        Utc::now(),
    )
    .await
    .unwrap() else {
        panic!("first sweep not due")
    };
    sqlx::query("UPDATE watch_sweeps SET lease_until = now() - interval '1 second', created_at = now() - interval '31 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    // The next claim settles it at its cap before deciding.
    let _ = sweep::claim(
        &pool,
        &cfg,
        d("0.05"),
        d("0.50"),
        d("10"),
        day_start(),
        Utc::now(),
    )
    .await
    .unwrap();
    let all = sweep::list(&pool, 10).await.unwrap();
    let lapsed = all.iter().find(|s| s.id == c.id).unwrap();
    assert_eq!(lapsed.state, "failed");
    assert_eq!(lapsed.error.as_deref(), Some("lease_lapsed"));
    assert_eq!(lapsed.cost_usd, d("0.05"));
    // Failing an already-failed sweep is refused.
    assert!(matches!(
        sweep::fail(&pool, c.id, d("0"), "late", None).await,
        Err(sweep::SweepError::NotClaimed(_))
    ));
}

fn morning_cfg() -> core_api::watch::morning::MorningConfig {
    core_api::watch::morning::MorningConfig {
        enabled: true,
        hour_pt: 5,
        lease_secs: 300,
    }
}

fn morning_out() -> contracts::watch::MorningOutput {
    contracts::watch::MorningOutput {
        headline: "Semis bounce on thin breadth; risk still extreme".into(),
        summary: "The composite rose but sits under its 50-day average.".into(),
        risk_level: "extreme".into(),
        overnight: vec!["NVDA up 2%".into()],
        watch_today: vec!["The composite against its 20-day average".into()],
        risks: vec!["A reversal on a 3x fund".into()],
    }
}

#[tokio::test]
#[ignore]
async fn the_morning_brief_is_once_a_day_retries_after_a_failure_and_shares_the_cap() {
    use core_api::watch::morning::{self, Claim as MClaim};
    let pool = pool().await;
    board_with_prices(&pool).await;
    sqlx::query("INSERT INTO watch_recommendations (dedupe_key, source, action, horizon, why, evidence_for, evidence_against, invalidation, issued_at, soxl_price) VALUES ('r1', 'rules', 'wait', '1-5d', 'why', '[]', '[]', '[]', now() - interval '1 hour', 40)")
        .execute(&pool)
        .await
        .unwrap();
    let cfg = morning_cfg();
    // Real time, so the database's now() agrees; the hour is tested in the
    // unit tests. Hour 0 makes it due at any time of day.
    let cfg0 = core_api::watch::morning::MorningConfig { hour_pt: 0, ..cfg };
    let now = Utc::now();
    let claim = |cap: &str| {
        let pool = pool.clone();
        let cfg = cfg0.clone();
        let cap = d(cap);
        async move {
            morning::claim(&pool, &cfg, d("0.50"), cap, day_start(), Utc::now())
                .await
                .unwrap()
        }
    };

    // The fund's own event, a sweep read and a "why" that name it: all left
    // out. A constituent's event stays.
    let mut fund_ev = ev("soxl-vol", false);
    fund_ev.symbol = "SOXL".into();
    fund_ev.kind = "volume".into();
    fund_ev.title = "SOXL VOLUME 3.8X PACE".into();
    db::insert_events(&pool, &[fund_ev, ev("nvda-move", false)])
        .await
        .unwrap();
    sqlx::query("INSERT INTO watch_sweeps (state, tier, wake, input, run_cap_usd, output, finished_at) VALUES ('done', 'cheap', 'x', '{}', 0.05, '{\"action\": \"wait\", \"thesis\": \"Soxl ATR is 31%\"}', now()), ('done', 'cheap', 'x', '{}', 0.05, '{\"action\": \"wait\", \"thesis\": \"Breadth thin\"}', now())")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO watch_recommendations (dedupe_key, source, action, horizon, why, evidence_for, evidence_against, invalidation, issued_at, soxl_price) VALUES ('r2', 'sweep', 'wait', '1-5d', 'SOXL fell 47%', '[]', '[]', '[]', now() - interval '1 hour', 40)")
        .execute(&pool)
        .await
        .unwrap();

    let MClaim::Work(c) = claim("10").await else {
        panic!("brief not due")
    };
    // SOXL's flows may come in (its volume alert); its price (40.5) never
    // does, and a read from before version 3 that names it is dropped.
    let text = serde_json::to_string(&c.input).unwrap();
    assert!(!text.contains("40.5"), "no fund price: {text}");
    assert_eq!(c.input.events.len(), 2, "the fund's volume alert stays");
    assert_eq!(
        c.input.sweeps.len(),
        1,
        "the pre-version-3 read naming SOXL is dropped"
    );
    assert_eq!(c.input.flows.len(), 1);
    assert_eq!(c.day, morning::pt_day(now).to_string());
    assert_eq!(c.input.board.len(), 3, "no SOXL row");
    assert_eq!(c.input.recommendations.len(), 1);
    assert!(
        !c.input.recommendations[0].to_string().contains("soxl"),
        "no SOXL price or move"
    );
    // One in flight: not due again.
    assert!(matches!(claim("10").await, MClaim::NotDue));

    // A failure: due again only after the retry wait.
    morning::fail(&pool, c.id, d("0.02"), "unparseable", Some(&print("bbbb")))
        .await
        .unwrap();
    assert_eq!(
        stored_role_id(&pool, "watch_morning", c.id)
            .await
            .as_deref(),
        Some("bbbb")
    );
    assert!(matches!(claim("10").await, MClaim::NotDue));
    sqlx::query("UPDATE watch_morning SET created_at = now() - interval '11 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    // The shared cap: 0.02 spent, a 0.50 claim passes a 0.51 cap.
    assert!(matches!(
        claim("0.51").await,
        MClaim::BudgetExhausted { .. }
    ));
    let MClaim::Work(c2) = claim("10").await else {
        panic!("retry not due")
    };
    morning::report(
        &pool,
        c2.id,
        &contracts::watch::MorningReport {
            output: morning_out(),
            cost_usd: d("0.04"),
            model: Some("claude-opus-5-5".into()),
            fingerprint: None,
        },
    )
    .await
    .unwrap();
    // Done for the day, however long after.
    sqlx::query("UPDATE watch_morning SET created_at = now() - interval '2 hours'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(claim("10").await, MClaim::NotDue));
    assert!(matches!(
        morning::report(
            &pool,
            c2.id,
            &contracts::watch::MorningReport {
                output: morning_out(),
                cost_usd: d("0"),
                model: None,
                fingerprint: None,
            }
        )
        .await,
        Err(morning::MorningError::NotClaimed(_))
    ));

    let (spent, _, _) = db::budget(&pool, day_start()).await.unwrap();
    assert_eq!(spent, d("0.06"));
    let briefs = morning::list(&pool, 7).await.unwrap();
    assert_eq!(briefs.len(), 2);
    assert_eq!(briefs[0].state, "done");
    assert_eq!(briefs[0].output.as_ref().unwrap().risk_level, "extreme");
}

#[tokio::test]
#[ignore]
async fn the_funds_come_in_as_flows_never_price() {
    use core_api::watch::sweep::{self, Claim as SClaim};
    let pool = pool().await;
    let board = serde_json::json!({
        "as_of_ns": 0, "move_window_mins": 30,
        "weights": { "NVDA": "8.21" },
        "rows": [
            { "symbol": "INDEX", "role": "composite", "last": "82" },
            { "symbol": "SOXL", "role": "fund", "last": "40.5", "change_pct": "-6.1", "atr_pct": "31.08", "rel_volume": "2.4" },
            { "symbol": "SOXS", "role": "inverse", "last": "9.87", "change_pct": "5.9", "rel_volume": "1.1" },
            { "symbol": "NVDA", "role": "constituent", "last": "150" }
        ]
    });
    sqlx::query("INSERT INTO watch_board (board, heartbeat) VALUES ($1, '{}')")
        .bind(board)
        .execute(&pool)
        .await
        .unwrap();
    // Short-sale volume: SOXL 50% on the latest day against 40% before.
    let mut rows = Vec::new();
    for (i, (short, total)) in [(50, 100), (40, 100), (40, 100), (40, 100)]
        .iter()
        .enumerate()
    {
        let day = (chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
            - chrono::Duration::days(i as i64))
        .to_string();
        rows.push(contracts::watch::ShortVolumeDay {
            day,
            symbol: "SOXL".into(),
            short_volume: *short,
            short_exempt_volume: 0,
            total_volume: *total,
        });
    }
    assert_eq!(db::upsert_short_volume(&pool, &rows).await.unwrap(), 4);
    // Read again: replaced, not doubled.
    db::upsert_short_volume(&pool, &rows[..1]).await.unwrap();
    assert_eq!(
        db::short_volume_days(&pool, chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap())
            .await
            .unwrap()
            .len(),
        4
    );
    // The fund's volume alert comes in; its move alert does not.
    let mut vol = ev("soxl-vol", false);
    vol.symbol = "SOXL".into();
    vol.kind = "volume".into();
    vol.title = "SOXL VOLUME 3.1X PACE".into();
    let mut mv = ev("soxl-move", false);
    mv.symbol = "SOXL".into();
    mv.title = "SOXL DOWN 2 ATR".into();
    db::insert_events(&pool, &[vol, mv, ev("nvda", false)])
        .await
        .unwrap();

    let SClaim::Work(c) = sweep::claim(
        &pool,
        &sweep_cfg(),
        d("0.05"),
        d("0.50"),
        d("10"),
        day_start(),
        Utc::now(),
    )
    .await
    .unwrap() else {
        panic!("first sweep not due")
    };
    let text = serde_json::to_string(&c.input).unwrap();
    for price in ["40.5", "9.87", "-6.1", "5.9", "31.08"] {
        assert!(
            !text.contains(price),
            "no fund price, change or ATR ({price}): {text}"
        );
    }
    let titles: Vec<&str> = c
        .input
        .events
        .iter()
        .filter_map(|e| e["title"].as_str())
        .collect();
    assert!(titles.contains(&"SOXL VOLUME 3.1X PACE"));
    assert!(!titles.contains(&"SOXL DOWN 2 ATR"));
    assert_eq!(c.input.board.len(), 2, "the composite and NVDA only");
    assert_eq!(c.input.flows.len(), 2);
    let soxl = &c.input.flows[0];
    assert_eq!(soxl["symbol"], "SOXL");
    assert_eq!(soxl["rel_volume"], "2.4");
    assert_eq!(soxl["short_sales"]["off_exchange_short_share_pct"], "50");
    assert_eq!(soxl["short_sales"]["average_prior_sessions_pct"], "40");
    assert_eq!(soxl["short_sales"]["prior_sessions"], 3);
    let soxs = &c.input.flows[1];
    assert_eq!(soxs["symbol"], "SOXS");
    assert!(soxs["role"].as_str().unwrap().starts_with("inverse"));
    assert!(soxs["short_sales"].is_null(), "no data yet");
    let version: i32 = sqlx::query_scalar("SELECT version FROM watch_sweeps WHERE id = $1")
        .bind(c.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(version, sweep::VERSION);
}

#[tokio::test]
#[ignore]
async fn the_stocks_short_share_is_weighted_by_the_index_against_each_names_own_average() {
    let pool = pool().await;
    let board: contracts::watch::WatchBoard = serde_json::from_value(serde_json::json!({
        "as_of_ns": 0, "move_window_mins": 30,
        "weights": { "NVDA": "8", "AMD": "2", "TER": "1" },
        "rows": [{ "symbol": "INDEX", "role": "composite", "last": "82" }]
    }))
    .unwrap();
    let day = |i: i64| {
        (chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap() - chrono::Duration::days(i))
            .to_string()
    };
    let row = |d: String, sym: &str, short: i64| contracts::watch::ShortVolumeDay {
        day: d,
        symbol: sym.into(),
        short_volume: short,
        short_exempt_volume: 0,
        total_volume: 100,
    };
    let rows = vec![
        row(day(0), "NVDA", 60),
        row(day(1), "NVDA", 40),
        row(day(2), "NVDA", 40),
        row(day(0), "AMD", 30),
        row(day(1), "AMD", 50),
        row(day(2), "AMD", 50),
        // TER has no row on the latest day: left out, its weight uncovered.
        row(day(1), "TER", 90),
        row(day(2), "TER", 90),
        // A name outside the index never counts.
        row(day(0), "AAPL", 99),
        row(day(1), "AAPL", 1),
    ];
    db::upsert_short_volume(&pool, &rows).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let v = core_api::watch::sweep::stock_shorts(&mut tx, &board)
        .await
        .unwrap()
        .expect("data for the latest day");
    let s = &v["short_sales"];
    assert_eq!(s["day"], "2026-11-30");
    // (8×60 + 2×30) / 10 = 54; (8×40 + 2×50) / 10 = 42; 10 of 11 weight.
    assert_eq!(s["off_exchange_short_share_pct"], "54");
    assert_eq!(s["average_prior_sessions_pct"], "42");
    assert_eq!(s["weight_covered_pct"], "91");
    assert_eq!(s["heavy_names_rising_most"][0]["symbol"], "NVDA");
    assert_eq!(s["heavy_names_rising_most"].as_array().unwrap().len(), 1);
    assert_eq!(s["heavy_names_falling_most"][0]["symbol"], "AMD");
    assert!(!v.to_string().contains("AAPL"));
}

#[tokio::test]
#[ignore]
async fn recommendations_after_a_cursor_come_oldest_first() {
    let pool = pool().await;
    for (k, action) in [("a", "wait"), ("b", "no_new_entries"), ("c", "stay_flat")] {
        sqlx::query("INSERT INTO watch_recommendations (dedupe_key, source, action, horizon, why, evidence_for, evidence_against, invalidation, issued_at, soxl_price) VALUES ($1, 'rules', $2, '1-5d', 'why', '[]', '[]', '[]', now(), 40)")
            .bind(k)
            .bind(action)
            .execute(&pool)
            .await
            .unwrap();
    }
    let all = core_api::watch::desk::list_recommendations(&pool, None, 10)
        .await
        .unwrap();
    assert_eq!(
        all.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![3, 2, 1],
        "newest first"
    );
    let after = core_api::watch::desk::list_recommendations_after(&pool, None, Some(1), 10)
        .await
        .unwrap();
    assert_eq!(
        after.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![2, 3],
        "after 1, oldest first"
    );
    let none = core_api::watch::desk::list_recommendations_after(&pool, None, Some(3), 10)
        .await
        .unwrap();
    assert!(none.is_empty());
}

#[tokio::test]
#[ignore]
async fn the_earnings_section_weighs_who_reports_soon_and_how_the_last_ones_landed() {
    use contracts::watch::WatchEarnings;
    let pool = pool().await;
    let board: contracts::watch::WatchBoard = serde_json::from_value(serde_json::json!({
        "as_of_ns": 0, "move_window_mins": 30,
        "weights": { "NVDA": "8.21", "AMD": "9.22", "TER": "2.83" },
        "rows": [{ "symbol": "INDEX", "role": "composite", "last": "82" }]
    }))
    .unwrap();
    let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let row = |sym: &str, days: i64, time: &str, est: &str, act: Option<&str>| WatchEarnings {
        symbol: sym.into(),
        date: (today + chrono::Duration::days(days)).to_string(),
        time: time.into(),
        eps_estimate: Some(d(est)),
        eps_actual: act.map(d),
        revenue_estimate: None,
        revenue_actual: None,
        fiscal_quarter: Some(3),
        fiscal_year: Some(2027),
    };
    let rows = vec![
        row("NVDA", 2, "after_close", "0.80", None),
        row("TER", 9, "before_open", "1.10", None),
        row("AMD", -1, "after_close", "1.00", Some("1.10")),
        row("AAPL", 1, "after_close", "2.00", None), // not in the index
    ];
    assert_eq!(db::upsert_earnings(&pool, &rows).await.unwrap(), 4);
    // A re-read replaces, never doubles.
    db::upsert_earnings(&pool, &rows[..1]).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let e = core_api::watch::sweep::earnings_section(&mut tx, &board, today)
        .await
        .unwrap()
        .expect("rows in the window");
    let up = e["upcoming_next_10_days"].as_array().unwrap();
    assert_eq!(
        up.iter()
            .map(|r| r["symbol"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["NVDA", "TER"]
    );
    assert_eq!(up[0]["days_away"], 2);
    assert_eq!(up[0]["time"], "after_close");
    // Only NVDA is inside seven days.
    assert_eq!(e["index_weight_reporting_next_7_days_pct"], "8.21");
    let done = e["reported_last_5_days"].as_array().unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["symbol"], "AMD");
    // (1.10 − 1.00) / 1.00 = +10%.
    assert_eq!(done[0]["eps_surprise_pct"], "10");
    assert!(!e.to_string().contains("AAPL"));
}

#[tokio::test]
#[ignore]
async fn the_board_s_market_reaches_the_sweep_snapshot() {
    use core_api::watch::sweep::{self, Claim as SClaim};
    let pool = pool().await;
    let board = serde_json::json!({
        "as_of_ns": 0, "move_window_mins": 30, "weights": { "NVDA": "8.21" },
        "rows": [{ "symbol": "INDEX", "role": "composite", "last": "82" }],
        "market": {
            "today": "2026-11-26",
            "today_session": null,
            "next_session": { "date": "2026-11-27", "open": "09:30", "close": "13:00" }
        }
    });
    sqlx::query("INSERT INTO watch_board (board, heartbeat) VALUES ($1, '{}')")
        .bind(board)
        .execute(&pool)
        .await
        .unwrap();
    let SClaim::Work(c) = sweep::claim(
        &pool,
        &sweep_cfg(),
        d("0.05"),
        d("0.50"),
        d("10"),
        day_start(),
        Utc::now(),
    )
    .await
    .unwrap() else {
        panic!("first sweep not due")
    };
    let m = c.input.market.expect("the board's market");
    assert_eq!(m.today, "2026-11-26");
    assert!(m.today_session.is_none(), "closed: Thanksgiving");
    assert!(m.next_session.unwrap().early_close());
}

#[tokio::test]
#[ignore]
async fn fundamentals_upsert_by_symbol_and_keep_raw_only_on_request() {
    use contracts::watch::WatchFundamentals;
    use rust_decimal::Decimal;
    use std::str::FromStr;
    let pool = pool().await;
    sqlx::query("DELETE FROM watch_fundamentals")
        .execute(&pool)
        .await
        .unwrap();
    let row = |as_of: &str, pe: &str| WatchFundamentals {
        symbol: "NVDA".into(),
        as_of: as_of.into(),
        revenue_growth_ttm_yoy: Some(Decimal::from_str("62.5").unwrap()),
        revenue_growth_quarterly_yoy: None,
        gross_margin_ttm: Some(Decimal::from_str("75.3").unwrap()),
        operating_margin_ttm: None,
        net_margin_ttm: None,
        pe_ttm: Some(Decimal::from_str(pe).unwrap()),
        ps_ttm: None,
        forward_pe: Some(Decimal::from_str("14.47479").unwrap()),
        forward_peg: None,
        raw: Some(serde_json::json!({ "peTTM": 41.2 })),
    };
    core_api::watch::db::upsert_fundamentals(&pool, &[row("2026-12-02", "40.1")])
        .await
        .unwrap();
    core_api::watch::db::upsert_fundamentals(&pool, &[row("2026-12-03", "41.2")])
        .await
        .unwrap();
    let plain = core_api::watch::db::list_fundamentals(&pool, false)
        .await
        .unwrap();
    assert_eq!(plain.len(), 1, "one row per symbol");
    assert_eq!(plain[0].as_of, "2026-12-03");
    assert_eq!(plain[0].pe_ttm, Some(Decimal::from_str("41.2").unwrap()));
    assert_eq!(
        plain[0].forward_pe,
        Some(Decimal::from_str("14.47479").unwrap())
    );
    assert_eq!(plain[0].forward_peg, None);
    assert!(plain[0].raw.is_none());
    let raw = core_api::watch::db::list_fundamentals(&pool, true)
        .await
        .unwrap();
    assert_eq!(raw[0].raw, Some(serde_json::json!({ "peTTM": 41.2 })));
}

#[tokio::test]
#[ignore]
async fn a_wave_of_pages_is_one_take_and_a_later_page_its_own() {
    use core_api::watch::review::{self, Claim, ReviewConfig};
    let pool = pool().await;
    let cfg = ReviewConfig {
        enabled: true,
        daily_max: 6,
        daily_cap_usd: d("2"),
        max_age_mins: 60,
        wave_mins: 10,
        settle_mins: 0,
        lease_secs: 300,
    };
    let page = |key: &str, sym: &str, ago_mins: i64| NewWatchEvent {
        severity: "page".into(),
        kind: "gap".into(),
        symbol: sym.into(),
        title: format!("{sym} GAP DOWN 4.2% AFTER HOURS"),
        observed_at_ns: (Utc::now() - Duration::minutes(ago_mins))
            .timestamp_nanos_opt()
            .unwrap(),
        ..ev(key, true)
    };
    // A warning is not reviewed; nothing to do yet.
    db::insert_events(&pool, &[ev("w", true)]).await.unwrap();
    let claim = || review::claim(&pool, &cfg, d("0.50"), d("10"), day_start(), Utc::now());
    assert!(matches!(claim().await.unwrap(), Claim::NotDue));
    // A wave at 30 and 25 minutes ago, and a separate page 5 minutes ago.
    db::insert_events(
        &pool,
        &[
            page("p1", "NVDA", 30),
            page("p2", "AMD", 25),
            page("p3", "MU", 5),
        ],
    )
    .await
    .unwrap();
    let Claim::Work(c) = claim().await.unwrap() else {
        panic!("the oldest page is due")
    };
    assert_eq!(c.input.event["symbol"], "NVDA");
    assert_eq!(c.input.wave.len(), 1, "AMD rides with it");
    assert_eq!(c.input.wave[0]["symbol"], "AMD");
    // One at a time.
    assert!(matches!(claim().await.unwrap(), Claim::NotDue));
    review::report(
        &pool,
        c.id,
        &contracts::watch::ReviewReport {
            output: contracts::watch::ReviewOutput {
                take: "Two heavy names down after hours.".into(),
                confirms: vec!["They hold at the open".into()],
                undoes: vec![],
            },
            cost_usd: d("0.07"),
            model: Some("claude-opus-5-5".into()),
            fingerprint: None,
        },
    )
    .await
    .unwrap();
    // The later page is its own take; AMD is never taken up again.
    let Claim::Work(c2) = claim().await.unwrap() else {
        panic!("the later page is due")
    };
    assert_eq!(c2.input.event["symbol"], "MU");
    assert!(c2.input.wave.is_empty());
    review::fail(&pool, c2.id, d("0.01"), "unparseable", Some(&print("cccc")))
        .await
        .unwrap();
    assert_eq!(
        stored_role_id(&pool, "watch_reviews", c2.id)
            .await
            .as_deref(),
        Some("cccc")
    );
    // A failed attempt waits five minutes before its second.
    assert!(matches!(claim().await.unwrap(), Claim::NotDue));
    let done = review::list_done(&pool, None, 20).await.unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].symbol, "NVDA");
    assert_eq!(done[0].event_title, "NVDA GAP DOWN 4.2% AFTER HOURS");
    assert_eq!(done[0].wave_symbols, vec!["NVDA", "AMD"]);
    assert!(review::list_done(&pool, Some(done[0].id), 20)
        .await
        .unwrap()
        .is_empty());
    // The desk's spend counts the reviews.
    let (spent, _, _) = db::budget(&pool, day_start()).await.unwrap();
    assert_eq!(spent, d("0.08"));
}

#[tokio::test]
#[ignore]
async fn a_page_waits_to_settle_before_it_is_taken_up() {
    use core_api::watch::review::{self, Claim, ReviewConfig};
    let pool = pool().await;
    let cfg = ReviewConfig {
        enabled: true,
        daily_max: 6,
        daily_cap_usd: d("2"),
        max_age_mins: 60,
        wave_mins: 10,
        settle_mins: 2,
        lease_secs: 300,
    };
    let page = NewWatchEvent {
        severity: "page".into(),
        ..ev("p", true)
    };
    db::insert_events(&pool, &[page]).await.unwrap();
    let r = review::claim(&pool, &cfg, d("0.50"), d("10"), day_start(), Utc::now())
        .await
        .unwrap();
    assert!(matches!(r, Claim::NotDue), "just written: not settled");
    let later = Utc::now() + Duration::minutes(3);
    let r = review::claim(&pool, &cfg, d("0.50"), d("10"), day_start(), later)
        .await
        .unwrap();
    assert!(matches!(r, Claim::Work(_)), "{r:?}");
}

#[tokio::test]
#[ignore]
async fn reviews_stop_at_their_own_daily_cap() {
    use core_api::watch::review::{self, Claim, ReviewConfig};
    let pool = pool().await;
    let cfg = ReviewConfig {
        enabled: true,
        daily_max: 6,
        daily_cap_usd: d("0.40"),
        max_age_mins: 60,
        wave_mins: 10,
        settle_mins: 0,
        lease_secs: 300,
    };
    let page = NewWatchEvent {
        severity: "page".into(),
        ..ev("p", true)
    };
    db::insert_events(&pool, &[page]).await.unwrap();
    let r = review::claim(&pool, &cfg, d("0.50"), d("10"), day_start(), Utc::now())
        .await
        .unwrap();
    assert!(matches!(r, Claim::BudgetExhausted { .. }), "{r:?}");
}

#[tokio::test]
#[ignore]
async fn eps_surprises_upsert_by_fiscal_quarter_and_read_newest_first() {
    let pool = pool().await;
    let row = |q: i64, act: &str| contracts::watch::WatchEpsSurprise {
        symbol: "NVDA".into(),
        fiscal_year: 2027,
        fiscal_quarter: q,
        period: "2026-10-31".into(),
        eps_estimate: Some(d("2.5")),
        eps_actual: Some(d(act)),
    };
    db::upsert_eps_surprises(&pool, &[row(2, "2.2"), row(3, "2.6")])
        .await
        .unwrap();
    // A restated quarter replaces, never duplicates.
    db::upsert_eps_surprises(&pool, &[row(3, "2.68")])
        .await
        .unwrap();
    let got = db::list_eps_surprises_for(&pool, "NVDA", 8).await.unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].fiscal_quarter, 3);
    assert_eq!(got[0].eps_actual, Some(d("2.68")));
    assert!(db::list_eps_surprises_for(&pool, "AMD", 8)
        .await
        .unwrap()
        .is_empty());
}
