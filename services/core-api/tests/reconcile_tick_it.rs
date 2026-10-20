//! The reconcile loop's WIRING (`reconcile::sweep::tick`).
//!
//! `run` is an infinite loop and untestable by construction, so until now
//! nothing stopped an edit from quietly dropping one of its passes. That exact
//! shape — a call site that was never wired, or stopped being — is this repo's
//! most expensive recurring defect: `PGPASSWORD` reaching no service while every
//! pod looked healthy, and a protective sweep that had been silenced. Both were
//! invisible to a green suite.
//!
//! This drives `tick` against a STUB Alpaca (a local axum server returning
//! canned payloads) plus a real Postgres, and asserts every pass did observable
//! work. Delete any one call from `tick` and this goes red.
//!
//! Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test reconcile_tick_it -- --ignored --test-threads=1`.

use std::sync::Arc;
use std::time::Duration;

use axum::{extract::Query, routing::get, Json, Router};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;

use core_api::reconcile::beat::ReconcileBeat;
use core_api::reconcile::sweep::{ingest_funding, pass, tick, ReconcileDeps};
use core_api::submit::alpaca::TradingClient;
use core_api::submit::protect::ProtectDeps;

/// Shared slot the stub writes the `after` bound it was called with into, so
/// the test can assert a walk's window rather than infer it (funding, and the
/// split walk's, F-43).
type FundingAfter = Arc<std::sync::Mutex<Option<String>>>;

/// The split walk's real page from the paper account: AMTD's 1:60 (F-43).
const SPLIT_PAGE: &str = include_str!("fixtures/alpaca_activities_split_amtd.json");

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE position_adjustments, account_costs, account_funding, oms_orders, order_submissions")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// A stub Alpaca. Each endpoint returns exactly enough for its pass to have
/// something real to do:
///
/// - `/v2/orders` → empty, so reconcile succeeds with nothing to emit (this
///   test is about the wiring, not about order projection, which
///   `reconcile_it.rs` covers).
/// - `/v2/account/activities` → one in-kind CFEE, so the ingest must insert 1.
/// - `/v2/positions` → a holding the ledger does not have, so the divergence
///   check must report 1.
///
/// - `/v2/account/activities?activity_types=JNLC` -> one funding journal, so the
///   funding ingest must insert 1. The `after` it was called with is RECORDED
///   and asserted: that bound is a design decision (`F-14a`), not a detail --
///   the 24h reconcile lookback would silently report lifetime funding as zero
///   forever, and nothing else in the suite would notice.
async fn spawn_stub_alpaca(
    seen_funding_after: FundingAfter,
    seen_split_after: FundingAfter,
) -> String {
    let app = Router::new()
        // `/v2/orders` serves TWO different callers here, so it discriminates
        // on the query the way the activities route does. Only
        // `list_open_orders` sends `status=open` with no `symbols` — reconcile
        // sends `status=all`, and the protective sweep scopes by symbol.
        // Returning the extended orders to everyone would break the
        // `orders_seen == 0` assertion below and feed them to a sweep that is
        // not what this pass is testing.
        .route(
            "/v2/orders",
            get(
                |Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    if q.get("status").map(String::as_str) != Some("open")
                        || q.contains_key("symbols")
                    {
                        return Json(json!([]));
                    }
                    // Both are stale by hours, so the AGE bound alone expires
                    // them and this test does not depend on when it runs.
                    Json(json!([
                        {
                            "id": "ext-bot-1",
                            "client_order_id": "capy-tick-ext-bot",
                            "status": "new",
                            "type": "limit",
                            "side": "buy",
                            "extended_hours": true,
                            "submitted_at": "2026-08-06T04:00:00Z"
                        },
                        {
                            "id": "ext-human-1",
                            "client_order_id": "capy-tick-ext-human",
                            "status": "new",
                            "type": "limit",
                            "side": "buy",
                            "extended_hours": true,
                            "submitted_at": "2026-08-06T04:00:00Z"
                        }
                    ]))
                },
            )
            .delete(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        // Honours `activity_types`, because the ingest now walks CFEE and FEE
        // separately (B5-BL9a). A stub that returned the same page for both
        // would make the CFEE row appear twice and hide which type produced
        // what.
        .route(
            "/v2/account/activities",
            get({
                let seen = seen_funding_after.clone();
                let seen_split = seen_split_after.clone();
                move |Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    match q.get("activity_types").map(String::as_str) {
                        Some("SPLIT") => {
                            *seen_split.lock().unwrap() =
                                Some(q.get("after").cloned().unwrap_or_default());
                            Json(serde_json::from_str(SPLIT_PAGE).unwrap())
                        }
                        Some("CFEE") => Json(json!([{
                            "id": "20260806000000000::tick-test-cfee",
                            "activity_type": "CFEE",
                            "description": "Coin Pair Transaction Fee (Non USD)",
                            "symbol": "BTCUSD",
                            "qty": "-0.0000005",
                            "price": "64000",
                            "net_amount": "0",
                            "created_at": "2026-08-06T04:21:30.064828Z"
                        }])),
                        Some("JNLC") => {
                            // Record the bound the walk actually asked for.
                            *seen.lock().unwrap() =
                                Some(q.get("after").cloned().unwrap_or_default());
                            Json(json!([{
                                "id": "20260326000000000::tick-test-jnlc",
                                "activity_type": "JNLC",
                                "date": "2026-03-26",
                                "net_amount": "30000",
                                "description": "",
                                "status": "executed",
                                "created_at": "2026-03-27T08:22:43.388507Z"
                            }]))
                        }
                        Some("FEE") => Json(json!([{
                            "id": "20260806000000000::tick-test-taf",
                            "activity_type": "FEE",
                            "activity_sub_type": "TAF",
                            "net_amount": "-0.01",
                            "description": "TAF fee for proceed of 4 shares",
                            "created_at": "2026-08-06T04:21:31.000000Z"
                        }])),
                        _ => Json(json!([])),
                    }
                }
            }),
        )
        .route(
            "/v2/positions",
            get(|| async {
                Json(json!([{
                    // Real-shaped: `asset_id`, `exchange`, `asset_class` and
                    // `side` are on every position the broker returns, and the
                    // SDK's `Position` requires them. Omitting them made this
                    // stub parse as an EMPTY position list, so the divergence
                    // pass silently found nothing to diverge.
                    "asset_id": "276e2673-764b-4ab6-a611-caf665ca6340",
                    // "CRYPTO", not "FTXU": `AssetExchange` is a closed enum
                    // with no unknown-value fallback, so an exchange code it
                    // does not model fails the WHOLE position read and the
                    // divergence pass silently reports errors instead of
                    // comparing.
                    "exchange": "CRYPTO",
                    "asset_class": "crypto",
                    "side": "long",
                    "symbol": "BTCUSD",
                    "qty": "0.5",
                    "avg_entry_price": "64000"
                }]))
            }),
        )
        .route(
            "/v2/orders/{id}",
            axum::routing::delete(|| async { axum::http::StatusCode::NO_CONTENT }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    format!("http://{addr}")
}

/// Every pass in `tick` must do observable work. This is a wiring test: the
/// assertions are deliberately about "did this pass run at all", not about the
/// per-pass logic, which is unit-tested next to each function.
#[tokio::test]
#[ignore]
async fn tick_runs_every_pass() {
    let pool = pool().await;
    let seen_funding_after: FundingAfter = Arc::new(std::sync::Mutex::new(None));
    let seen_split_after: FundingAfter = Arc::new(std::sync::Mutex::new(None));
    let base = spawn_stub_alpaca(seen_funding_after.clone(), seen_split_after.clone()).await;

    let client = Arc::new(TradingClient::new(
        base.clone(),
        base,
        "stub-key".to_string(),
        "stub-secret".to_string(),
        Duration::from_millis(1),
        Duration::from_secs(5),
        Duration::from_secs(5),
    ));
    let registry = Arc::new(contracts::registry::Registry::load_default().unwrap());
    // `Producer::connect` only builds a client config -- it does not dial a
    // broker -- so the loop is drivable without Redpanda. Nothing in this test
    // emits, because `/v2/orders` is empty.
    let producer = Arc::new(bus::Producer::connect("localhost:9092").unwrap());

    let deps = ReconcileDeps {
        pool: pool.clone(),
        client: client.clone(),
        producer,
        registry: registry.clone(),
        lookback: Duration::from_secs(86_400),
        pending_grace_ns: 30_000_000_000,
        quote_cache: None,
    };
    let protect = ProtectDeps {
        pool: pool.clone(),
        client,
        registry,
        quote_cache: None,
    };

    // A filled buy the CFEE can attach to: the adjustment only APPLIES when a
    // fill precedes it, and its absence is what made the divergence wrong live.
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ('capy-tick','b','BTC-USD.X',1,4,1,'0.0002','0.0002','64000',1)",
    )
    .execute(&pool)
    .await
    .unwrap();

    // The same entry asked for a post-fill protective stop and has none yet, so
    // the protective sweep has a candidate. Without this the sweep would report
    // `wanted: 0` -- which is ALSO what a deleted call reports, making the
    // assertion below unable to fail. A wiring test whose assertion holds when
    // the call is removed is exactly the shape this repo keeps shipping.
    sqlx::query(
        "INSERT INTO order_submissions
            (client_order_id, instrument_id, side, request, status, ts_submitted, protective_stop_px)
         VALUES ('capy-tick','BTC-USD.X',1,'{}'::jsonb,'submitted',0,'59000'::numeric)",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Two stale extended-hours orders rest at the broker (see the stub). One
    // was placed by a strategy and one by hand -- same shape on the wire, and
    // ONLY the `strategy_id` column tells them apart. An operator may rest an
    // extended limit all session and must not have it cancelled underneath
    // them, so this pass has to cancel exactly one of the two.
    sqlx::query(
        "INSERT INTO order_submissions
            (client_order_id, instrument_id, side, request, status, ts_submitted, strategy_id)
         VALUES
            ('capy-tick-ext-bot','AAPL.US',1,'{}'::jsonb,'submitted',0,'soxl-long-only'),
            ('capy-tick-ext-human','AAPL.US',1,'{}'::jsonb,'submitted',0,NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut watermark: i64 = 0;
    // Through `pass`, the loop's own entry point, so the beat that
    // `GET /system/order-path` reads is proven to be written (gap #45).
    let beat = ReconcileBeat::new(0);
    let stats = pass(&deps, &protect, &mut watermark, &beat).await;
    let recorded = beat.snapshot().expect("the pass recorded a beat");
    assert!(
        recorded.fetch_ok,
        "the empty order page is a successful fetch"
    );
    assert_eq!(recorded.protect_failed, stats.protect.failed);
    // Every part of this pass read and produced: nothing marks it failing.
    assert!(!recorded.protect_read_failed, "{recorded:?}");
    assert!(!recorded.pending_read_failed, "{recorded:?}");
    assert_eq!(recorded.produce_errors, 0, "{recorded:?}");

    // 1. Reconcile ran and succeeded (empty order page).
    let reconcile = stats
        .reconcile
        .expect("reconcile pass must have run and succeeded");
    assert_eq!(reconcile.orders_seen, 0);

    // 2. The protective sweep ran and SAW the candidate. Asserting a non-zero
    //    `wanted` is what makes this able to fail: `ProtectStats::default()` is
    //    all zeros, so a deleted call would satisfy any `== 0` assertion.
    //    Placement itself does not settle here (the stub serves no
    //    `/v2/positions/{symbol}`, so available reads as zero), which is the
    //    correct "not settled yet" outcome and not what this test is about.
    assert_eq!(
        stats.protect.wanted, 1,
        "the protective sweep must have run and seen the unprotected entry"
    );

    // 3. The adjustment ingest ran over BOTH activity types and recorded the
    //    stub CFEE as a position correction and the stub TAF as an
    //    un-attributable account cost (B5-BL9a).
    assert_eq!(
        stats.adjustments.seen, 2,
        "the ingest must walk CFEE and FEE"
    );
    assert_eq!(
        stats.adjustments.inserted, 1,
        "one attributable in-kind fee"
    );
    assert_eq!(
        stats.adjustments.costs_recorded, 1,
        "one un-attributable cash fee, recorded account-wide"
    );
    let adj_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM position_adjustments WHERE instrument_id='BTC-USD.X'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        adj_rows, 1,
        "the ingest must have written through to the DB"
    );

    // 3b. The funding ingest ran (`F-14a`). Asserting a non-zero `inserted` is
    //     what makes this able to fail -- `FundingStats::default()` is all
    //     zeros, so a deleted call would satisfy any `== 0` assertion.
    assert_eq!(
        stats.funding.inserted, 1,
        "the funding ingest must have run and written the journal"
    );
    let funding_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM account_funding")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(funding_rows, 1, "the funding ingest must write through");

    // And it asked from ACCOUNT INCEPTION, not from the reconcile lookback.
    // This is the assertion that stops the walk being "simplified" onto
    // `deps.lookback`: that window defaults to 24h, this account's only journal
    // is from 2026-03-26, and the result would be a lifetime funding of zero
    // -- which reads as the entire account balance being profit, and which no
    // other test here would catch.
    let asked = seen_funding_after.lock().unwrap().clone();
    assert_eq!(
        asked.as_deref(),
        Some("2000-01-01T00:00:00Z"),
        "the funding walk must not be bounded by the reconcile lookback"
    );

    // 3c. The split walk ran (F-43) and recorded both of AMTD's legs, from
    //     account inception like funding: AMTD's legs were already older than
    //     the 24h lookback when a deploy could first have read them.
    assert_eq!(
        stats.splits.inserted, 2,
        "the split walk must have run and written both legs"
    );
    let split_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM position_adjustments WHERE instrument_id='AMTD.US' AND kind=2",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(split_rows, 2, "the split walk must write through");
    assert_eq!(
        seen_split_after.lock().unwrap().as_deref(),
        Some("2000-01-01T00:00:00Z"),
        "the split walk must not be bounded by the reconcile lookback"
    );

    // 4. The divergence check ran: ledger 0.0001995 (0.0002 less the applied
    //    fee) vs the stub broker's 0.5. AMTD's legs are not applied: this
    //    ledger never bought AMTD (`net_position`'s fill guard).
    assert_eq!(
        stats.divergence.diverged, 1,
        "the divergence pass must have run"
    );
    assert_eq!(stats.divergence.errors, 0);

    // 5. The extended-hours expiry ran, and the ownership filter held: both
    //    stale orders were FOUND, only the strategy's was cancelled. Asserting
    //    `expired` as well as `canceled` is deliberate -- if the filter were
    //    inverted or the query silently returned nothing, `canceled` alone
    //    would read 0, which is also what a deleted call reports.
    assert_eq!(
        stats.extended_expiry.expired, 2,
        "both stale extended orders must be found"
    );
    assert_eq!(
        stats.extended_expiry.ours, 1,
        "only the strategy's order is ours to cancel"
    );
    assert_eq!(
        stats.extended_expiry.canceled, 1,
        "the expiry pass must have cancelled it"
    );
    assert_eq!(stats.extended_expiry.errors, 0);

    // Re-ingesting the same activity inserts nothing -- idempotency holds
    // across loop iterations, which is what the running service actually does.
    let second = tick(&deps, &protect, &mut watermark).await;
    assert_eq!(second.adjustments.seen, 2);
    assert_eq!(
        second.adjustments.inserted, 0,
        "a second iteration must not duplicate the adjustment"
    );
    assert_eq!(
        second.adjustments.costs_recorded, 0,
        "nor duplicate the account cost"
    );
    assert_eq!(
        (second.splits.seen, second.splits.inserted),
        (2, 0),
        "the split walk re-reads both legs every sweep and writes neither again"
    );
    // The funding walk re-reads from inception on EVERY sweep by design, so its
    // idempotency is not a nicety -- it is what makes that design affordable.
    assert_eq!(
        second.funding.seen, 1,
        "the funding walk re-reads the same journal every sweep"
    );
    assert_eq!(
        second.funding.inserted, 0,
        "and must not duplicate it -- ON CONFLICT DO NOTHING is load-bearing here"
    );
    // The healthy steady state: the walk saw everything already recorded.
    assert_eq!(
        second.funding.shortfall, 0,
        "a complete re-read is no shortfall"
    );

    sqlx::query("TRUNCATE position_adjustments, account_costs, account_funding, oms_orders, order_submissions")
        .execute(&pool)
        .await
        .unwrap();
}

/// The failure that made `F-14`'s live proof need a DELETE (2026-09-10): the
/// funding walk logs only when it writes, so a broker answer of `[]` is silent
/// -- identical to the healthy steady state. The walk re-reads from inception
/// and the broker never un-journals cash, so seeing FEWER journals than the
/// ledger already holds is a contradiction, and it must be reported.
#[tokio::test]
#[ignore]
async fn funding_walk_reports_a_broker_answer_that_contradicts_the_ledger() {
    let pool = pool().await;
    core_api::submit::account_funding::insert_funding(
        &pool,
        &core_api::submit::account_funding::AccountFunding {
            broker_activity_id: "20260326000000000::shortfall-test-jnlc".to_string(),
            net_amount: "30000".parse().unwrap(),
            description: String::new(),
            ts_ns: 1_774_599_763_388_507_000,
        },
    )
    .await
    .unwrap();

    // A broker that has stopped returning journals: every JNLC page is empty.
    let app = Router::new().route("/v2/account/activities", get(|| async { Json(json!([])) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap()
    });

    let client = Arc::new(TradingClient::new(
        base.clone(),
        base,
        "stub-key".to_string(),
        "stub-secret".to_string(),
        Duration::from_millis(1),
        Duration::from_secs(5),
        Duration::from_secs(5),
    ));
    let deps = ReconcileDeps {
        pool: pool.clone(),
        client,
        producer: Arc::new(bus::Producer::connect("localhost:9092").unwrap()),
        registry: Arc::new(contracts::registry::Registry::load_default().unwrap()),
        lookback: Duration::from_secs(86_400),
        pending_grace_ns: 30_000_000_000,
        quote_cache: None,
    };

    let stats = ingest_funding(&deps).await;

    // Everything else about this walk reads as healthy -- which is the point.
    assert_eq!((stats.seen, stats.inserted, stats.errors), (0, 0, 0));
    assert_eq!(
        stats.shortfall, 1,
        "a walk that sees fewer journals than we hold must say so"
    );

    sqlx::query("TRUNCATE account_funding")
        .execute(&pool)
        .await
        .unwrap();
}
