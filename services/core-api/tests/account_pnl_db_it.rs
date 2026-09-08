//! Postgres-gated `GET /account/pnl` assembly test (`F-14`). Run with a
//! throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test account_pnl_db_it -- --ignored`.
//!
//! Exercises `account_pnl::fetch` against a live pool — the pool-only DB-IT
//! convention `leaderboard_db_it.rs` and `orders_db_it.rs` share — rather than
//! the axum handler, which adds a broker client this assembly never touches.
//!
//! **Isolation is by INSTRUMENT, and it has to be.** `leaderboard_db_it.rs`
//! isolates by strategy id and warns that this is not enough because FIFO
//! matches per instrument; here it would not even be relevant, because
//! `realized_pnl_by_instrument` aggregates across every strategy AND every
//! untagged order on the account. So each test seeds its own synthetic
//! instrument id and asserts only that row.
//!
//! **Account-wide totals are asserted as DELTAS, and that needs
//! `--test-threads=1`.** `SUBMIT_TEST_URL` may point at the shared local
//! `capybara-pg`, where `account_costs` already holds real rows, so an absolute
//! `costs_total` would pass only on an empty database. But a delta is not safe
//! under parallelism either: `account_costs` is account-wide BY DESIGN — the
//! whole point of B5-BL9a is that these fees cannot be attributed — so two
//! tests inserting costs concurrently perturb each other's before/after. That
//! is not hypothetical; it was measured here (a concurrent `-5` turned an
//! expected `+0.21` into `-4.79`). `leaderboard_db_it.rs` carries the same
//! requirement for the same class of reason.
//!
//! ```text
//! cargo test -p core-api --test account_pnl_db_it -- --ignored --test-threads=1
//! ```
//!
//! After a failed run, which skips its own cleanup, remove rows whose
//! `order_id` / `broker_activity_id` start with `it-acctpnl`.

use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;

use core_api::account_pnl;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

/// `side`: 1 = buy, 2 = sell. `status` 4 = Filled.
async fn seed_fill(
    pool: &sqlx::PgPool,
    order_id: &str,
    instrument_id: &str,
    side: i16,
    qty: &str,
    px: &str,
    ts_ns: i64,
) {
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, $2, $3, $4, 4, 1, $5::numeric, $5::numeric, $6::numeric, $7)",
    )
    .bind(order_id)
    .bind(format!("b-{order_id}"))
    .bind(instrument_id)
    .bind(side)
    .bind(qty)
    .bind(px)
    .bind(ts_ns)
    .execute(pool)
    .await
    .unwrap();
}

async fn cleanup_funding(pool: &sqlx::PgPool, ids: &[&str]) {
    for id in ids {
        sqlx::query("DELETE FROM account_funding WHERE broker_activity_id = $1")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn cleanup(pool: &sqlx::PgPool, order_ids: &[&str], cost_ids: &[&str]) {
    for oid in order_ids {
        sqlx::query("DELETE FROM oms_orders WHERE order_id = $1")
            .bind(oid)
            .execute(pool)
            .await
            .unwrap();
    }
    for cid in cost_ids {
        sqlx::query("DELETE FROM account_costs WHERE broker_activity_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
    }
}

fn row_for<'a>(
    view: &'a account_pnl::AccountPnlView,
    instrument_id: &str,
) -> Option<&'a account_pnl::InstrumentPnlView> {
    view.by_instrument
        .iter()
        .find(|r| r.instrument_id == instrument_id)
}

/// A closed round trip shows up as one instrument row carrying its realized
/// P&L. This is the whole point of the endpoint: the panel could previously
/// show the equity change but never which symbol produced it.
#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn a_closed_round_trip_appears_as_an_instrument_row() {
    let pool = pool().await;
    let inst = unique("IT-ACCTPNL");
    let buy = unique("it-acctpnl-buy");
    let sell = unique("it-acctpnl-sell");

    seed_fill(&pool, &buy, &inst, 1, "2", "100", 1).await;
    seed_fill(&pool, &sell, &inst, 2, "2", "115", 2).await;

    let view = account_pnl::fetch(&pool).await.unwrap();
    let row = row_for(&view, &inst).expect("the seeded instrument must appear");
    assert_eq!(row.realized_pnl, "30", "2 units, 100 -> 115");
    assert!(view.account_wide);

    cleanup(&pool, &[&buy, &sell], &[]).await;
}

/// An OPEN position realizes nothing, so it must not appear at all. A zero row
/// would read as "this symbol made nothing" when the truth is "this symbol has
/// not closed anything yet".
#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn an_open_position_produces_no_row() {
    let pool = pool().await;
    let inst = unique("IT-ACCTPNL-OPEN");
    let buy = unique("it-acctpnl-open-buy");

    seed_fill(&pool, &buy, &inst, 1, "1", "100", 1).await;

    let view = account_pnl::fetch(&pool).await.unwrap();
    assert!(
        row_for(&view, &inst).is_none(),
        "an unclosed lot must not be reported as realized"
    );

    cleanup(&pool, &[&buy], &[]).await;
}

/// The costs already sitting in `account_costs` reach the view. Before this
/// endpoint, `account_costs::totals_by_kind` had been written and had **never
/// had a caller** — every fee the reconcile sweep recorded was invisible.
///
/// Asserted as a delta so the test holds on a database that already has real
/// fee rows.
#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn recorded_costs_reach_the_view_and_keep_their_sign() {
    let pool = pool().await;
    let before: Decimal = account_pnl::fetch(&pool)
        .await
        .unwrap()
        .costs_total
        .parse()
        .unwrap();

    let charge = unique("it-acctpnl-fee");
    let rebate = unique("it-acctpnl-rebate");
    for (id, amount) in [(&charge, "-0.04"), (&rebate, "0.25")] {
        sqlx::query(
            "INSERT INTO account_costs (broker_activity_id, kind, net_amount, description, ts_ns)
             VALUES ($1, 1, $2::numeric, 'it', 1)",
        )
        .bind(id)
        .bind(amount)
        .execute(&pool)
        .await
        .unwrap();
    }

    let after: Decimal = account_pnl::fetch(&pool)
        .await
        .unwrap()
        .costs_total
        .parse()
        .unwrap();
    assert_eq!(
        after - before,
        "0.21".parse::<Decimal>().unwrap(),
        "a rebate must add, not be abs()'d into a charge"
    );

    cleanup(&pool, &[], &[&charge, &rebate]).await;
}

/// Costs are reported beside realized P&L, never folded into it. Folding would
/// imply a per-instrument allocation that `submit::account_costs` explicitly
/// refuses to invent.
#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn a_cost_does_not_move_an_instruments_realized_pnl() {
    let pool = pool().await;
    let inst = unique("IT-ACCTPNL-SEP");
    let buy = unique("it-acctpnl-sep-buy");
    let sell = unique("it-acctpnl-sep-sell");
    let fee = unique("it-acctpnl-sep-fee");

    seed_fill(&pool, &buy, &inst, 1, "1", "10", 1).await;
    seed_fill(&pool, &sell, &inst, 2, "1", "12", 2).await;
    sqlx::query(
        "INSERT INTO account_costs (broker_activity_id, kind, net_amount, description, ts_ns)
         VALUES ($1, 2, '-5'::numeric, 'it', 1)",
    )
    .bind(&fee)
    .execute(&pool)
    .await
    .unwrap();

    let view = account_pnl::fetch(&pool).await.unwrap();
    assert_eq!(
        row_for(&view, &inst).expect("row present").realized_pnl,
        "2",
        "the -5 fee must not be netted into this instrument"
    );

    cleanup(&pool, &[&buy, &sell], &[&fee]).await;
}

/// Read-only, and the one test that can be pointed at the REAL ledger.
///
/// Everything above seeds its own rows; this one asserts only invariants that
/// must hold whatever the database contains, so it can be run against a
/// populated trading database (port-forwarded from k3d, say) to see the
/// endpoint's actual answer without writing to it.
///
/// The invariant that matters: `realized_pnl_total` is the sum of the rows.
/// If they can disagree the panel shows a total no row explains, which is the
/// shape of every "looks fine, means nothing" defect this repo keeps finding.
#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn the_total_always_equals_the_sum_of_the_rows() {
    let pool = pool().await;
    let view = account_pnl::fetch(&pool).await.unwrap();

    let summed: Decimal = view
        .by_instrument
        .iter()
        .map(|r| r.realized_pnl.parse::<Decimal>().expect("row parses"))
        .sum();
    let stated: Decimal = view.realized_pnl_total.parse().expect("total parses");
    assert_eq!(summed, stated, "the total must be explained by the rows");

    let costs: Decimal = view
        .costs
        .iter()
        .map(|c| c.net_amount.parse::<Decimal>().expect("cost parses"))
        .sum();
    assert_eq!(costs, view.costs_total.parse().unwrap());

    assert!(view.account_wide);
    // Printed so a live run reports what it actually saw, rather than only
    // that an invariant held over an empty table.
    println!(
        "instruments={} realized_total={} costs={} costs_total={}",
        view.by_instrument.len(),
        view.realized_pnl_total,
        view.costs.len(),
        view.costs_total
    );
    for r in &view.by_instrument {
        println!("  {} {}", r.instrument_id, r.realized_pnl);
    }
    for c in &view.costs {
        println!("  cost[{}] {} {}", c.kind, c.label, c.net_amount);
    }
}

/// `net_total` distinguishes "never ingested" from "net zero" (`F-14a`).
///
/// This is the test that matters: collapsing the two lets an all-time P&L be
/// computed against an assumed zero, which reports the entire account balance
/// as profit. On the real account that is a $30,000 error.
///
/// Runs only against a database whose `account_funding` is EMPTY — a populated
/// one cannot exhibit the `None` case, so the test skips rather than asserting
/// something weaker and calling it covered.
#[tokio::test]
#[ignore = "requires SUBMIT_TEST_URL"]
async fn funding_distinguishes_never_ingested_from_net_zero() {
    let pool = pool().await;
    if core_api::submit::account_funding::net_total(&pool)
        .await
        .unwrap()
        .is_some()
    {
        eprintln!("skipping: account_funding is already populated");
        return;
    }

    assert_eq!(
        core_api::submit::account_funding::net_total(&pool)
            .await
            .unwrap(),
        None,
        "an empty table must be None, never Some(0)"
    );

    let deposit = unique("it-acctpnl-jnlc-in");
    let withdrawal = unique("it-acctpnl-jnlc-out");
    for (id, amount) in [(&deposit, "30000"), (&withdrawal, "-500")] {
        let f = core_api::submit::account_funding::AccountFunding {
            broker_activity_id: id.clone(),
            net_amount: amount.parse().unwrap(),
            description: String::new(),
            ts_ns: 1,
        };
        assert!(
            core_api::submit::account_funding::insert_funding(&pool, &f)
                .await
                .unwrap(),
            "first insert writes"
        );
        assert!(
            !core_api::submit::account_funding::insert_funding(&pool, &f)
                .await
                .unwrap(),
            "re-ingestion is a no-op by CONSTRAINT -- the funding walk re-reads \
             from account inception on EVERY sweep, so this is load-bearing"
        );
    }

    assert_eq!(
        core_api::submit::account_funding::net_total(&pool)
            .await
            .unwrap(),
        Some("29500".parse::<Decimal>().unwrap()),
        "a withdrawal must subtract"
    );

    let view = account_pnl::fetch(&pool).await.unwrap();
    assert_eq!(view.funding_total, Some("29500".to_string()));

    cleanup_funding(&pool, &[&deposit, &withdrawal]).await;
}
