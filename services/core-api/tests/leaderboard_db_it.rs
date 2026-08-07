//! Postgres-gated `GET /leaderboard` aggregation test. Run with a throwaway
//! postgres:16 and `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test leaderboard_db_it -- --ignored`.
//!
//! Exercises `leaderboard::fetch_metrics` directly against a live pool
//! (mirrors `orders_db_it.rs`/`strategy_registry_db_it.rs`'s pool-only DB-IT
//! convention) rather than the axum handler, which needs only a `PgPool` and
//! carries no broker/registry dependency.
//!
//! **Run with `--test-threads=1`, and clean up after a failure.** Unique
//! strategy ids are NOT enough isolation here: `fetch_metrics` FIFO-matches per
//! INSTRUMENT across every strategy, and every test below seeds `BTC-USD.X` at
//! `ts_ns` 1 and 2. A test that fails skips its own `cleanup`, and its rows
//! then interleave into the next run's lot book and produce a wrong
//! `realized_pnl` that looks like a real regression somewhere else entirely
//! (observed 2026-08-04 while mutation-testing this suite). After any failed
//! run:
//!
//! ```sql
//! DELETE FROM oms_orders        WHERE order_id        LIKE 'it-leaderboard%';
//! DELETE FROM order_submissions WHERE client_order_id LIKE 'it-leaderboard%';
//! DELETE FROM strategy_promotions WHERE id            LIKE 'it-leaderboard%';
//! DELETE FROM strategies        WHERE id              LIKE 'it-leaderboard%';
//! ```

use core_api::leaderboard::{fetch_fills, fetch_metrics};
use sqlx::postgres::PgPoolOptions;

/// Like `strategy_registry_db_it.rs`'s `pool_no_truncate`: `SUBMIT_TEST_URL`
/// points at the shared local `capybara-pg` container, not a disposable
/// per-run Postgres, so this test must not wipe rows other tests or manual
/// runs left behind. It uses a unique strategy id and deletes only its own
/// rows.
async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A strategy id that can't collide with another test or a manual run:
/// `prefix` + current nanosecond timestamp.
fn unique_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

async fn cleanup(pool: &sqlx::PgPool, id: &str, order_ids: &[&str]) {
    for oid in order_ids {
        sqlx::query("DELETE FROM oms_orders WHERE order_id = $1")
            .bind(oid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM order_submissions WHERE client_order_id = $1")
            .bind(oid)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM strategy_promotions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM strategies WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

/// Seeds one strategy + one promotion report (a real `BacktestSummary` JSON
/// shape) + two filled `oms_orders` (a sell and a buy) whose
/// `order_submissions.strategy_id` both point at the strategy, i.e. BOTH legs
/// are attributed. This is the "manual round-trip, fully tagged" shape (as
/// opposed to the bot-bracket "open tagged / close untagged" shape covered by
/// `fetch_metrics_attributes_untagged_close_leg_pnl_to_the_opening_strategy`
/// below), and asserts realized_pnl is the FIFO P&L of that round trip: a
/// sell of qty 1 @ 100 opens a short lot (strategy attributed), the buy of
/// qty 2 @ 30 closes 1 unit of that short lot for +70 realized and opens a
/// new long lot of qty 1 @ 30 (unrealized) -> realized_pnl = 70. Also asserts
/// the backtest metrics parsed off the promotion report.
#[tokio::test]
#[ignore]
async fn fetch_metrics_computes_fifo_realized_pnl_and_parses_latest_backtest() {
    let pool = pool().await;
    let id = unique_id("it-leaderboard");
    let sell_id = format!("{id}-sell");
    let buy_id = format!("{id}-buy");

    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 0)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    let report = serde_json::json!({
        "spec_id": id,
        "version": 1,
        "backtest": {"sharpe": "1.5", "max_drawdown_pct": "12.5", "total_return_pct": "30", "num_trades": 7},
        "verdict": "Pass",
    });
    sqlx::query(
        "INSERT INTO strategy_promotions (id, version, report, verdict) VALUES ($1, 1, $2, 0)",
    )
    .bind(&id)
    .bind(&report)
    .execute(&pool)
    .await
    .unwrap();

    // order_submissions carries the strategy_id attribution (Task 1/2); the
    // client_order_id is the join key to oms_orders.order_id.
    for oid in [&sell_id, &buy_id] {
        sqlx::query(
            "INSERT INTO order_submissions
                (client_order_id, instrument_id, side, request, status, ts_submitted, strategy_id)
             VALUES ($1, 'BTC-USD.X', 1, '{}'::jsonb, 'submitted', 0, $2)",
        )
        .bind(oid)
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    }

    // A sell of qty 1 @ 100 opens a short lot (strategy-attributed), then a
    // buy of qty 2 @ 30: 1 unit closes the short lot for +70 realized
    // (100-30), the remaining 1 unit opens a new long lot (unrealized) ->
    // realized_pnl = 70. side: 1=Buy, 2=Sell (contracts proto ordering);
    // status: 4=Filled (matches orders_db_it.rs's fixtures).
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, 'b-sell', 'BTC-USD.X', 2, 4, 1, '1'::numeric, '1'::numeric, '100'::numeric, 1)",
    )
    .bind(&sell_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, 'b-buy', 'BTC-USD.X', 1, 4, 1, '2'::numeric, '2'::numeric, '30'::numeric, 2)",
    )
    .bind(&buy_id)
    .execute(&pool)
    .await
    .unwrap();

    let metrics = fetch_metrics(&pool).await.unwrap();
    let m = metrics
        .iter()
        .find(|m| m.id == id)
        .expect("seeded strategy present in fetch_metrics output");

    assert_eq!(m.realized_pnl, "70".parse().unwrap());
    assert_eq!(m.sharpe, Some("1.5".parse().unwrap()));
    assert_eq!(m.total_return_pct, Some("30".parse().unwrap()));
    assert_eq!(m.max_drawdown_pct, Some("12.5".parse().unwrap()));
    assert_eq!(m.num_trades, Some(7));

    cleanup(&pool, &id, &[&sell_id, &buy_id]).await;
}

/// A registry strategy with no promotion report is still listed, just
/// unranked (`sharpe: None` etc.), and with no fills its realized_pnl is 0 —
/// never dropped from the cohort.
#[tokio::test]
#[ignore]
async fn fetch_metrics_lists_unpromoted_strategy_with_zero_realized_pnl() {
    let pool = pool().await;
    let id = unique_id("it-leaderboard-unpromoted");

    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 0)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    let metrics = fetch_metrics(&pool).await.unwrap();
    let m = metrics
        .iter()
        .find(|m| m.id == id)
        .expect("seeded strategy present in fetch_metrics output");

    assert_eq!(m.sharpe, None);
    assert_eq!(m.total_return_pct, None);
    assert_eq!(m.max_drawdown_pct, None);
    assert_eq!(m.num_trades, None);
    assert_eq!(m.realized_pnl, "0".parse().unwrap());

    cleanup(&pool, &id, &[]).await;
}

/// The bot-bracket shape (per cardinal rule #6): an OPEN order tagged with
/// the bot's strategy_id via `order_submissions`, followed by a later
/// closing order in the SAME instrument that has NO `order_submissions` row
/// at all (simulating a broker-generated bracket/OCO close leg, which is
/// never inserted into `order_submissions`). Buy 1 @ 100 (opener, tagged)
/// then sell 1 @ 120 (untagged closer) -> the FIFO engine must still
/// attribute the full +20 realized P&L to the strategy that opened the lot,
/// because P&L accrues to whoever OPENED the matched lot, not whoever closed
/// it (see leaderboard.rs module doc / fifo.rs).
#[tokio::test]
#[ignore]
async fn fetch_metrics_attributes_untagged_close_leg_pnl_to_the_opening_strategy() {
    let pool = pool().await;
    let id = unique_id("it-leaderboard-bracket");
    let open_id = format!("{id}-open");
    let close_id = format!("{id}-close");

    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 0)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    // Only the OPENER gets an order_submissions row (strategy-tagged); the
    // closer gets none, matching how a broker bracket/OCO child leg never
    // touches order_submissions.
    sqlx::query(
        "INSERT INTO order_submissions
            (client_order_id, instrument_id, side, request, status, ts_submitted, strategy_id)
         VALUES ($1, 'BTC-USD.X', 1, '{}'::jsonb, 'submitted', 0, $2)",
    )
    .bind(&open_id)
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();

    // Opener: buy 1 @ 100 (side 1=Buy). Closer: sell 1 @ 120 (side 2=Sell),
    // later ts_ns, no order_submissions row -> untagged. status 4=Filled.
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, 'b-open', 'BTC-USD.X', 1, 4, 1, '1'::numeric, '1'::numeric, '100'::numeric, 1)",
    )
    .bind(&open_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, 'b-close', 'BTC-USD.X', 2, 4, 1, '1'::numeric, '1'::numeric, '120'::numeric, 2)",
    )
    .bind(&close_id)
    .execute(&pool)
    .await
    .unwrap();

    let metrics = fetch_metrics(&pool).await.unwrap();
    let m = metrics
        .iter()
        .find(|m| m.id == id)
        .expect("seeded strategy present in fetch_metrics output");

    assert_eq!(m.realized_pnl, "20".parse().unwrap());

    cleanup(&pool, &id, &[&open_id, &close_id]).await;
}

/// R-BL5: `order_submissions.strategy_version` must survive the join and reach
/// the FIFO attribution key.
///
/// **Why this test exists.** A mutation check on 2026-08-04 built every key
/// with `version: None` and left 354 unit tests and all three leaderboard DB
/// tests green. The reason is structural, not an oversight in those tests:
/// `fetch_metrics` returns per-id sums, and per-id sums are version-invariant
/// by construction, so no assertion on its output can ever observe the version.
/// From R-BL5's handover onward, per-version buckets decide real money
/// attribution — so the key itself has to be asserted, at the one seam where it
/// is built.
///
/// Both shapes are covered in one seeding, because the distinction is the whole
/// point: a versioned bot order keys to `Some(2)`, and a file-mode bot order
/// keys to `None` — the "attributed to a strategy, version unrecorded" bucket,
/// which must never silently become version 1.
#[tokio::test]
#[ignore]
async fn fetch_fills_carries_the_strategy_version_onto_the_attribution_key() {
    let pool = pool().await;
    let id = unique_id("it-leaderboard-version");
    let versioned_id = format!("{id}-v2");
    let unversioned_id = format!("{id}-vnull");

    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 0)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    // A registry-mode bot order: id AND version.
    sqlx::query(
        "INSERT INTO order_submissions
            (client_order_id, instrument_id, side, request, status, ts_submitted,
             strategy_id, strategy_version)
         VALUES ($1, 'BTC-USD.X', 1, '{}'::jsonb, 'submitted', 0, $2, 2)",
    )
    .bind(&versioned_id)
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();

    // A file-mode bot order: id, no version.
    sqlx::query(
        "INSERT INTO order_submissions
            (client_order_id, instrument_id, side, request, status, ts_submitted,
             strategy_id, strategy_version)
         VALUES ($1, 'BTC-USD.X', 1, '{}'::jsonb, 'submitted', 0, $2, NULL)",
    )
    .bind(&unversioned_id)
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();

    for (oid, broker, ts) in [
        (&versioned_id, "b-v2", 1_i64),
        (&unversioned_id, "b-vnull", 2_i64),
    ] {
        sqlx::query(
            "INSERT INTO oms_orders
                (order_id, broker_order_id, instrument_id, side, status, origin,
                 qty, filled_qty, avg_fill_px, ts_ns)
             VALUES ($1, $2, 'BTC-USD.X', 1, 4, 1, '1'::numeric, '1'::numeric, '100'::numeric, $3)",
        )
        .bind(oid)
        .bind(broker)
        .bind(ts)
        .execute(&pool)
        .await
        .unwrap();
    }

    let fills = fetch_fills(&pool).await.unwrap();

    let versioned = fills
        .iter()
        .find(|f| matches!(&f.source, core_api::leaderboard::fifo::FillSource::Order(o) if o == &versioned_id))
        .expect("the versioned fill must be returned");
    assert_eq!(
        versioned
            .strategy
            .as_ref()
            .map(|k| (k.id.as_str(), k.version)),
        Some((id.as_str(), Some(2))),
        "strategy_version must survive the join onto the attribution key"
    );

    let unversioned = fills
        .iter()
        .find(|f| matches!(&f.source, core_api::leaderboard::fifo::FillSource::Order(o) if o == &unversioned_id))
        .expect("the unversioned fill must be returned");
    assert_eq!(
        unversioned
            .strategy
            .as_ref()
            .map(|k| (k.id.as_str(), k.version)),
        Some((id.as_str(), None)),
        "a NULL version is its own bucket and must never be defaulted to 1"
    );

    cleanup(&pool, &id, &[&versioned_id, &unversioned_id]).await;
}

/// R-BL5 slice 4: a `strategy_handovers` row must replay into the correct
/// SYNTHETIC PAIR — one fill consuming the old version's lots, one opening
/// equivalent lots for the new version, both at the mark.
///
/// **Why this is a DB test and not a unit test.** `fifo`'s handover tests build
/// the pair inside their own test module, mirroring `fetch_fills`. That proves
/// the ENGINE handles a correctly-built pair; it cannot catch `fetch_fills`
/// building the wrong one. Swapping the two sides there — the single most
/// likely mistake, and one that silently inverts who earned what — would leave
/// every unit test green. This is the same gap shape a mutation check found in
/// the version key earlier the same day.
///
/// A SHORT is used deliberately: `qty < 0` is the branch that inverts both
/// sides, and B4-C1 is a standing reminder that the short path gets less
/// exercise than the long one.
#[tokio::test]
#[ignore]
async fn fetch_fills_replays_a_handover_row_into_a_correctly_sided_synthetic_pair() {
    let pool = pool().await;
    let id = unique_id("it-leaderboard-handover");

    sqlx::query(
        "INSERT INTO strategy_handovers
            (instrument_id, from_id, from_version, to_id, to_version, qty, mark_px, ts_ns)
         VALUES ('BTC-USD.X', $1, 2, $1, 3, '-1.5'::numeric, '65000'::numeric, 4242)",
    )
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();

    let fills = fetch_fills(&pool).await.unwrap();
    let mut pair: Vec<_> = fills
        .iter()
        .filter(|f| f.strategy.as_ref().is_some_and(|k| k.id == id))
        .collect();
    pair.sort_by_key(|f| f.source.sort_key());

    assert_eq!(
        pair.len(),
        2,
        "one handover row replays into exactly two fills"
    );

    // Both are synthetic: they moved no money and touched no broker.
    assert!(
        pair.iter().all(|f| f.source.is_synthetic()),
        "handover fills must not masquerade as real orders"
    );
    assert!(pair.iter().all(|f| f.ts_ns == 4242));

    // A SHORT (-1.5) is consumed by a BUY and reopened by a SELL.
    let (close, open) = (pair[0], pair[1]);
    assert_eq!(
        close.strategy.as_ref().unwrap().version,
        Some(2),
        "the first fill closes the OLD version's lots"
    );
    assert_eq!(
        close.side,
        core_api::leaderboard::fifo::Side::Buy,
        "covering a short is a buy"
    );
    assert_eq!(
        open.strategy.as_ref().unwrap().version,
        Some(3),
        "the second fill opens for the NEW version"
    );
    assert_eq!(
        open.side,
        core_api::leaderboard::fifo::Side::Sell,
        "reopening a short is a sell"
    );

    // Absolute quantity and the shared mark.
    let one_five: rust_decimal::Decimal = "1.5".parse().unwrap();
    let mark: rust_decimal::Decimal = "65000".parse().unwrap();
    assert_eq!(close.qty, one_five);
    assert_eq!(open.qty, one_five);
    assert_eq!(close.price, mark);
    assert_eq!(open.price, mark);

    sqlx::query("DELETE FROM strategy_handovers WHERE from_id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
}

/// B5-BL9: the in-kind crypto fee must land as a REAL cost on the strategy
/// that opened the lot, not vanish.
///
/// Seeds the exact shape measured against paper on 2026-08-06 — a 0.0002 buy
/// whose sell can only return 0.0001995, plus the broker's own CFEE record of
/// the 0.0000005 it kept. Both legs trade at the same price, so the round trip
/// realizes nothing on its own and the ONLY P&L is the fee:
/// 0.0000005 * 64000 = 0.032, as a loss.
///
/// Uses `ETH-USD.X` rather than `BTC-USD.X` deliberately: `fetch_fills`
/// FIFO-matches per INSTRUMENT across every strategy, and every other test in
/// this file seeds `BTC-USD.X`, so sharing it would interleave lot books.
#[tokio::test]
#[ignore]
async fn an_in_kind_fee_is_attributed_as_a_cost_to_the_opening_strategy() {
    let pool = pool().await;
    let id = unique_id("it-leaderboard-fee");
    let buy_id = format!("{id}-buy");
    let sell_id = format!("{id}-sell");
    let activity_id = format!("{id}-cfee");

    sqlx::query("INSERT INTO strategies (id, version, spec, status) VALUES ($1, 1, $2, 0)")
        .bind(&id)
        .bind(serde_json::json!({"spec_version": "0.1", "id": id}))
        .execute(&pool)
        .await
        .unwrap();

    for oid in [&buy_id, &sell_id] {
        sqlx::query(
            "INSERT INTO order_submissions
                (client_order_id, instrument_id, side, request, status, ts_submitted, strategy_id)
             VALUES ($1, 'ETH-USD.X', 1, '{}'::jsonb, 'submitted', 0, $2)",
        )
        .bind(oid)
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Reported fills, exactly as the broker stated them: side 1=Buy, 2=Sell,
    // status 4=Filled. The sell can only return what was made available.
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, 'b-buy', 'ETH-USD.X', 1, 4, 1,
                 '0.0002'::numeric, '0.0002'::numeric, '64000'::numeric, 1)",
    )
    .bind(&buy_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, 'b-sell', 'ETH-USD.X', 2, 4, 1,
                 '0.0001995'::numeric, '0.0001995'::numeric, '64000'::numeric, 2)",
    )
    .bind(&sell_id)
    .execute(&pool)
    .await
    .unwrap();

    // The broker's own record of the shave, posted after both fills.
    sqlx::query(
        "INSERT INTO position_adjustments
            (broker_activity_id, instrument_id, qty_delta, price, kind, ts_ns)
         VALUES ($1, 'ETH-USD.X', '-0.0000005'::numeric, '64000'::numeric, 1, 3)",
    )
    .bind(&activity_id)
    .execute(&pool)
    .await
    .unwrap();

    let fills = fetch_fills(&pool).await.unwrap();
    let fee: Vec<_> = fills
        .iter()
        .filter(|f| {
            matches!(&f.source, core_api::leaderboard::fifo::FillSource::FeeInKind(a) if a == &activity_id)
        })
        .collect();
    assert_eq!(fee.len(), 1, "the adjustment must reach FIFO as one fill");
    assert_eq!(
        fee[0].price,
        rust_decimal::Decimal::ZERO,
        "priced at zero, or the fee closes at breakeven and the cost vanishes"
    );

    let pnl = core_api::leaderboard::fifo::realized_pnl_by_id(&fills);
    let expected: rust_decimal::Decimal = "-0.032".parse().unwrap();
    assert_eq!(
        pnl.get(&id),
        Some(&expected),
        "the in-kind fee must be a cost against the opening strategy"
    );

    sqlx::query("DELETE FROM position_adjustments WHERE broker_activity_id = $1")
        .bind(&activity_id)
        .execute(&pool)
        .await
        .unwrap();
    cleanup(&pool, &id, &[&buy_id, &sell_id]).await;
}
