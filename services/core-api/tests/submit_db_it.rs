//! Postgres-gated submission-ledger tests. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test submit_db_it -- --ignored --test-threads=1`.
//!
//! **`--test-threads=1` is required, not optional.** Every test here calls
//! `pool()`, which TRUNCATEs the shared tables, so running them in parallel has
//! each test wiping the rows the others are mid-way through asserting on. The
//! failures that produces look exactly like a real regression in whatever you
//! just changed -- verified on 2026-08-04, when all six pre-existing tests
//! failed in parallel on an unmodified `main`.

use core_api::risk::request::OrderRequest;
use core_api::submit::db;
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    // `position_adjustments` belongs here because `net_position(s)` now sums it
    // alongside `oms_orders` (B5-BL9). Leaving it out let a row from another
    // test FILE leak into this one's enumeration -- caught 2026-08-06 when
    // `net_positions_returns_only_nonzero_nets_across_instruments` saw an extra
    // instrument it never inserted.
    sqlx::query("TRUNCATE order_submissions, order_rejections, oms_orders, position_adjustments")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

fn req() -> OrderRequest {
    OrderRequest {
        instrument_id: "AAPL.US".into(),
        side: "buy".into(),
        order_type: "market".into(),
        qty: Some("10".into()),
        time_in_force: "day".into(),
        ..Default::default()
    }
}

#[tokio::test]
#[ignore]
async fn write_ahead_dedups_a_duplicate_client_order_id() {
    let pool = pool().await;
    let first = db::write_ahead(&pool, "capy-x", &req(), None, None)
        .await
        .unwrap();
    assert!(matches!(first, db::WriteAhead::Inserted));
    let second = db::write_ahead(&pool, "capy-x", &req(), None, None)
        .await
        .unwrap();
    assert!(matches!(second, db::WriteAhead::Duplicate(_)));
}

#[tokio::test]
#[ignore]
async fn write_ahead_persists_strategy_id_for_a_bot_order_and_null_for_manual() {
    let pool = pool().await;

    // Bot order: strategy_id passed through the dedicated bind param.
    db::write_ahead(&pool, "capy-bot", &req(), Some("btc-reversion-v1"), Some(3))
        .await
        .unwrap();
    let bot_strategy_id: Option<String> = sqlx::query_scalar(
        "SELECT strategy_id FROM order_submissions WHERE client_order_id='capy-bot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bot_strategy_id.as_deref(), Some("btc-reversion-v1"));

    // Manual order: no strategy_id supplied -> column stays NULL.
    db::write_ahead(&pool, "capy-manual", &req(), None, None)
        .await
        .unwrap();
    let manual_strategy_id: Option<String> = sqlx::query_scalar(
        "SELECT strategy_id FROM order_submissions WHERE client_order_id='capy-manual'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(manual_strategy_id, None);
}

/// R-BL5's versioned attribution key, at the DB. THREE shapes are legal and
/// must stay distinguishable in the column: a registry-mode bot order carries
/// both id and version; a FILE-mode bot order carries an id with a NULL version
/// -- the "attributed to a strategy, version unrecorded" bucket, which must
/// never read as version 1; and a manual order carries neither.
#[tokio::test]
#[ignore]
async fn write_ahead_persists_strategy_version_and_keeps_null_distinct_from_one() {
    let pool = pool().await;

    async fn version_of(pool: &sqlx::PgPool, coid: &str) -> Option<i32> {
        sqlx::query_scalar(
            "SELECT strategy_version FROM order_submissions WHERE client_order_id=$1",
        )
        .bind(coid)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    db::write_ahead(&pool, "capy-v3", &req(), Some("btc-reversion-v1"), Some(3))
        .await
        .unwrap();
    assert_eq!(version_of(&pool, "capy-v3").await, Some(3));

    // File-mode bot: attributed, but no version recorded. NULL, not 1.
    db::write_ahead(&pool, "capy-vnull", &req(), Some("btc-reversion-v1"), None)
        .await
        .unwrap();
    assert_eq!(
        version_of(&pool, "capy-vnull").await,
        None,
        "an unrecorded version must persist as NULL, never be defaulted to 1"
    );

    db::write_ahead(&pool, "capy-vmanual", &req(), None, None)
        .await
        .unwrap();
    assert_eq!(version_of(&pool, "capy-vmanual").await, None);
}

#[tokio::test]
#[ignore]
async fn record_rejection_persists_codes() {
    let pool = pool().await;
    let msgs = serde_json::json!(["too big"]);
    db::record_rejection(&pool, "capy-r", &req(), &["exceeds_qty"], &msgs, 7)
        .await
        .unwrap();
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM order_rejections WHERE client_order_id='capy-r'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
#[ignore]
async fn net_position_sums_filled_buys_minus_sells() {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    let pool = pool().await;
    // Two filled orders on AAPL: buy 10, sell 4 → net 6.
    for (oid, side, filled) in [("o1", 1i16, "10"), ("o2", 2i16, "4")] {
        sqlx::query(
            "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
             VALUES ($1,'b','AAPL.US',$2,4,1,'10',$3::numeric,0)")
            .bind(oid).bind(side).bind(filled).execute(&pool).await.unwrap();
    }
    let net = db::net_position(&pool, "AAPL.US").await.unwrap();
    assert_eq!(net, Decimal::from_str("6").unwrap());
}

#[tokio::test]
#[ignore]
async fn net_positions_returns_only_nonzero_nets_across_instruments() {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    let pool = pool().await;
    // AAPL: buy 10, sell 4 -> net 6 (non-zero, included).
    // MSFT: buy 5, sell 5 -> net 0 (excluded).
    let rows = [
        ("o1", "AAPL.US", 1i16, "10"),
        ("o2", "AAPL.US", 2i16, "4"),
        ("o3", "MSFT.US", 1i16, "5"),
        ("o4", "MSFT.US", 2i16, "5"),
    ];
    for (oid, inst, side, filled) in rows {
        sqlx::query(
            "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin, qty, filled_qty, ts_ns)
             VALUES ($1,'b',$2,$3,4,1,'10',$4::numeric,0)")
            .bind(oid).bind(inst).bind(side).bind(filled).execute(&pool).await.unwrap();
    }
    let mut nets = db::net_positions(&pool).await.unwrap();
    nets.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(nets.len(), 1);
    assert_eq!(nets[0].0, "AAPL.US");
    assert_eq!(nets[0].1, Decimal::from_str("6").unwrap());
}

#[tokio::test]
#[ignore]
async fn pending_submissions_returns_only_pending_rows() {
    let pool = pool().await;
    db::write_ahead(&pool, "capy-pending", &req(), None, None)
        .await
        .unwrap();
    db::write_ahead(&pool, "capy-done", &req(), None, None)
        .await
        .unwrap();
    db::mark_submitted(&pool, "capy-done", "b-1", 200)
        .await
        .unwrap();
    let rows = db::pending_submissions(&pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client_order_id, "capy-pending");
    assert!(rows[0].ts_submitted > 0);
}

// ---------------------------------------------------------------------------
// R-BL9: the protective-stop ledger.
//
// These cover the seam the pure planner cannot: which rows the fill trigger and
// the sweep actually SEE. A planner that plans perfectly protects nothing if
// the query that feeds it returns the wrong set — and the failure direction
// here is a live position nobody looks at again.
// ---------------------------------------------------------------------------

use contracts::proto::orders::Status;
use core_api::submit::protect;
use rust_decimal::Decimal;

/// Project an entry into `oms_orders` the way the OMS would, so the protective
/// queries' join has something to find.
async fn project(pool: &sqlx::PgPool, order_id: &str, status: Status, filled_qty: &str) {
    sqlx::query(
        "INSERT INTO oms_orders
           (order_id, broker_order_id, instrument_id, side, status, origin,
            qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns, updated_at)
         VALUES ($1, 'brk-1', 'BTC-USD.X', 1, $2, 1, '1', $3, NULL, NULL, '', 1, now())
         ON CONFLICT (order_id) DO UPDATE
           SET status = EXCLUDED.status, filled_qty = EXCLUDED.filled_qty",
    )
    .bind(order_id)
    .bind(status as i16)
    .bind(filled_qty.parse::<Decimal>().unwrap())
    .execute(pool)
    .await
    .unwrap();
}

fn crypto_req_with_stop(stop: Option<&str>) -> OrderRequest {
    OrderRequest {
        instrument_id: "BTC-USD.X".into(),
        side: "buy".into(),
        order_type: "market".into(),
        qty: Some("0.01".into()),
        time_in_force: "gtc".into(),
        protective_stop_px: stop.map(|s| s.to_string()),
        ..Default::default()
    }
}

/// The trigger sees a filled entry that asked for a stop — and does NOT see a
/// manual order that asked for none. A manual order appearing here would have
/// core-api placing stops nobody requested.
#[tokio::test]
#[ignore]
async fn wanted_finds_a_filled_bot_entry_and_ignores_a_manual_one() {
    let pool = pool().await;

    db::write_ahead(
        &pool,
        "capy-bot",
        &crypto_req_with_stop(Some("59000")),
        None,
        None,
    )
    .await
    .unwrap();
    db::write_ahead(
        &pool,
        "capy-manual",
        &crypto_req_with_stop(None),
        None,
        None,
    )
    .await
    .unwrap();
    project(&pool, "capy-bot", Status::Filled, "0.01").await;
    project(&pool, "capy-manual", Status::Filled, "0.01").await;

    let w = protect::db::wanted(&pool, "capy-bot")
        .await
        .unwrap()
        .expect("a filled entry that asked for a stop is wanted");
    assert_eq!(w.instrument_id, "BTC-USD.X");
    assert_eq!(w.side, 1, "the side that OPENED the position");
    assert_eq!(w.stop_px, "59000".parse::<Decimal>().unwrap());
    assert_eq!(w.filled_qty, "0.01".parse::<Decimal>().unwrap());
    assert_eq!(w.status, Status::Filled as i32);

    assert!(
        protect::db::wanted(&pool, "capy-manual")
            .await
            .unwrap()
            .is_none(),
        "a manual order asked for no protection and must never be given any"
    );
}

/// An entry with no OMS projection yet cannot have filled, so it is not wanted.
/// The INNER join is what enforces this; a LEFT join would surface an unfilled
/// order with a NULL status and invite a stop against a position that does not
/// exist.
#[tokio::test]
#[ignore]
async fn wanted_skips_an_entry_the_oms_has_not_projected() {
    let pool = pool().await;
    db::write_ahead(
        &pool,
        "capy-unfilled",
        &crypto_req_with_stop(Some("59000")),
        None,
        None,
    )
    .await
    .unwrap();
    assert!(protect::db::wanted(&pool, "capy-unfilled")
        .await
        .unwrap()
        .is_none());
}

/// Recording is a one-shot, and a recorded entry drops out of both queries.
/// If it did not, every sweep would re-place a stop that already rests at the
/// broker.
#[tokio::test]
#[ignore]
async fn record_placed_is_one_shot_and_retires_the_row() {
    let pool = pool().await;
    db::write_ahead(
        &pool,
        "capy-bot",
        &crypto_req_with_stop(Some("59000")),
        None,
        None,
    )
    .await
    .unwrap();
    project(&pool, "capy-bot", Status::Filled, "0.01").await;

    assert!(
        protect::db::record_placed(&pool, "capy-bot", "brk-prot-1")
            .await
            .unwrap(),
        "first write wins"
    );
    assert!(
        !protect::db::record_placed(&pool, "capy-bot", "brk-prot-2")
            .await
            .unwrap(),
        "a racing second write must NOT overwrite the recorded broker order"
    );

    assert!(
        protect::db::wanted(&pool, "capy-bot")
            .await
            .unwrap()
            .is_none(),
        "the fill trigger never re-places over a recorded stop"
    );
    // The SWEEP still sees the row, with its recorded id, so it can check that
    // order against the broker (#76). It used to vanish here for good.
    let swept = protect::db::all_wanted(&pool).await.unwrap();
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].protective_order_id.as_deref(), Some("brk-prot-1"));

    let recorded: String = sqlx::query_scalar(
        "SELECT protective_order_id FROM order_submissions WHERE client_order_id='capy-bot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded, "brk-prot-1",
        "the loser must not clobber the winner"
    );
}

/// The sweep enumerates every filled entry that wanted a stop, INCLUDING those
/// with one recorded, and says which is which. Dropping recorded rows made a
/// stop cancelled by panic, cancel-all or the broker a permanent blind spot
/// (#76): only the broker can say whether a recorded stop still rests.
#[tokio::test]
#[ignore]
async fn all_wanted_includes_recorded_rows_and_names_their_order() {
    let pool = pool().await;
    for id in ["capy-a", "capy-b", "capy-c"] {
        db::write_ahead(&pool, id, &crypto_req_with_stop(Some("59000")), None, None)
            .await
            .unwrap();
        project(&pool, id, Status::Filled, "0.01").await;
    }
    protect::db::record_placed(&pool, "capy-b", "brk-prot")
        .await
        .unwrap();

    let rows: Vec<(String, Option<String>)> = protect::db::all_wanted(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|w| (w.client_order_id, w.protective_order_id))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("capy-a".to_string(), None),
            ("capy-b".to_string(), Some("brk-prot".to_string())),
            ("capy-c".to_string(), None),
        ]
    );
}

/// A partially-filled entry is still wanted by the QUERY — the terminal check
/// lives in `should_protect`, not in SQL. Splitting them that way keeps the
/// decision unit-testable; this pins that the row is not silently filtered out
/// of the ledger before that decision is ever made.
#[tokio::test]
#[ignore]
async fn a_partial_fill_is_still_visible_to_the_sweep() {
    let pool = pool().await;
    db::write_ahead(
        &pool,
        "capy-partial",
        &crypto_req_with_stop(Some("59000")),
        None,
        None,
    )
    .await
    .unwrap();
    project(&pool, "capy-partial", Status::PartiallyFilled, "0.004").await;

    let w = protect::db::wanted(&pool, "capy-partial")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(w.status, Status::PartiallyFilled as i32);
    assert!(
        !protect::should_protect(Status::PartiallyFilled, w.filled_qty),
        "visible to the sweep, but not yet protectable"
    );
}

/// R-BL11: cancelling a protective order must put the position BACK in the
/// sweep's view. `protective_order_id` was a one-way latch, which was safe only
/// while cancelling was inseparable from closing — R-BL10 makes the crypto exit
/// cancel FIRST, so a close that then fails would leave a live position with a
/// recorded-but-dead stop and nothing looking for it.
#[tokio::test]
#[ignore]
async fn cancelling_a_protective_order_re_arms_the_sweep() {
    let pool = pool().await;
    db::write_ahead(
        &pool,
        "capy-bot",
        &crypto_req_with_stop(Some("59000")),
        None,
        None,
    )
    .await
    .unwrap();
    project(&pool, "capy-bot", Status::Filled, "0.01").await;
    protect::db::record_placed(&pool, "capy-bot", "brk-prot-1")
        .await
        .unwrap();
    assert_eq!(
        protect::db::all_wanted(&pool).await.unwrap()[0]
            .protective_order_id
            .as_deref(),
        Some("brk-prot-1"),
        "recorded as protected"
    );

    let cleared = protect::db::clear_canceled_protection(&pool, &["brk-prot-1".to_string()])
        .await
        .unwrap();
    assert_eq!(cleared, 1);

    let back = protect::db::all_wanted(&pool).await.unwrap();
    let ids: Vec<String> = back.iter().map(|w| w.client_order_id.clone()).collect();

    // ...and on a FRESH key. Alpaca reserves a client_order_id even after its
    // order is cancelled, so re-arming WITHOUT bumping this produces a
    // re-placement the broker refuses as a duplicate -- and the recovery path
    // then resolves the CANCELLED order and records it as live protection.
    // Observed exactly that way live on 2026-08-04: the ledger read
    // "protected" with nothing resting at the broker.
    assert_eq!(back[0].attempt, 1, "the re-arm must free a new broker key");
    assert_eq!(back[0].protective_order_id, None, "no longer recorded");
    assert_ne!(
        protect::protective_client_order_id("capy-bot", 0),
        protect::protective_client_order_id("capy-bot", back[0].attempt),
        "a re-armed position must be able to get a NEW broker order"
    );

    assert_eq!(
        ids,
        vec!["capy-bot".to_string()],
        "still in the sweep's view"
    );
}

/// Scoped to ids the broker CONFIRMED cancelled. An unrelated cancel must not
/// un-record a stop that is still resting — that would have the sweep place a
/// second stop against a position already guarded by the first.
#[tokio::test]
#[ignore]
async fn clearing_only_touches_the_orders_actually_cancelled() {
    let pool = pool().await;
    for (id, prot) in [("capy-a", "brk-prot-a"), ("capy-b", "brk-prot-b")] {
        db::write_ahead(&pool, id, &crypto_req_with_stop(Some("59000")), None, None)
            .await
            .unwrap();
        project(&pool, id, Status::Filled, "0.01").await;
        protect::db::record_placed(&pool, id, prot).await.unwrap();
    }

    let cleared = protect::db::clear_canceled_protection(&pool, &["brk-prot-a".to_string()])
        .await
        .unwrap();
    assert_eq!(cleared, 1);

    let recorded = || async {
        protect::db::all_wanted(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|w| (w.client_order_id, w.protective_order_id))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        recorded().await,
        vec![
            ("capy-a".to_string(), None),
            ("capy-b".to_string(), Some("brk-prot-b".to_string())),
        ],
        "capy-b is still protected"
    );

    // An empty cancel list is a no-op, not a wildcard that clears everything.
    assert_eq!(
        protect::db::clear_canceled_protection(&pool, &[])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        recorded().await[1].1.as_deref(),
        Some("brk-prot-b"),
        "an empty list clears nothing"
    );
}

/// #76. The sweep found a recorded stop the broker no longer holds live. Clear
/// exactly that id and move to a fresh key attempt -- and only if the row
/// still names it, so a concurrent writer's newer record is never wiped.
#[tokio::test]
#[ignore]
async fn clear_dead_protection_clears_only_the_named_dead_order() {
    let pool = pool().await;
    db::write_ahead(
        &pool,
        "capy-bot",
        &crypto_req_with_stop(Some("59000")),
        None,
        None,
    )
    .await
    .unwrap();
    project(&pool, "capy-bot", Status::Filled, "0.01").await;
    protect::db::record_placed(&pool, "capy-bot", "brk-prot-0")
        .await
        .unwrap();

    assert_eq!(
        protect::db::clear_dead_protection(&pool, "capy-bot", "some-other-order")
            .await
            .unwrap(),
        None,
        "a different id is someone else's record: leave it"
    );
    assert_eq!(
        protect::db::all_wanted(&pool).await.unwrap()[0]
            .protective_order_id
            .as_deref(),
        Some("brk-prot-0")
    );

    assert_eq!(
        protect::db::clear_dead_protection(&pool, "capy-bot", "brk-prot-0")
            .await
            .unwrap(),
        Some(1),
        "returns the NEW attempt, read back from the row"
    );
    let w = &protect::db::all_wanted(&pool).await.unwrap()[0];
    assert_eq!(w.protective_order_id, None);
    assert_eq!(
        w.attempt, 1,
        "a fresh broker key, or Alpaca refuses the re-arm"
    );
    assert!(
        protect::db::wanted(&pool, "capy-bot")
            .await
            .unwrap()
            .is_some(),
        "and the fill trigger may place again"
    );

    assert_eq!(
        protect::db::clear_dead_protection(&pool, "capy-bot", "brk-prot-0")
            .await
            .unwrap(),
        None,
        "already cleared: a second clear must not bump the attempt again"
    );
    assert_eq!(protect::db::all_wanted(&pool).await.unwrap()[0].attempt, 1);
}

/// #79. The instrument lock is exclusive per instrument, released when the
/// holder drops it, and never blocks a different instrument.
#[tokio::test]
#[ignore]
async fn the_instrument_lock_is_exclusive_per_instrument_and_released_on_drop() {
    let pool = pool().await;
    let held = protect::db::try_lock_instrument(&pool, "AAPL.US")
        .await
        .unwrap()
        .expect("free at first");

    assert!(
        protect::db::try_lock_instrument(&pool, "AAPL.US")
            .await
            .unwrap()
            .is_none(),
        "a second taker must not get it while a close holds it"
    );
    assert!(
        protect::db::try_lock_instrument(&pool, "SPY.US")
            .await
            .unwrap()
            .is_some(),
        "another instrument is unaffected"
    );
    let started = std::time::Instant::now();
    assert!(
        protect::db::lock_instrument(&pool, "AAPL.US", std::time::Duration::from_millis(300))
            .await
            .unwrap()
            .is_none(),
        "the waiting form gives up at its deadline"
    );
    assert!(started.elapsed() >= std::time::Duration::from_millis(300));

    drop(held);
    assert!(
        protect::db::lock_instrument(&pool, "AAPL.US", std::time::Duration::from_secs(2))
            .await
            .unwrap()
            .is_some(),
        "released when the holder drops it"
    );
}
