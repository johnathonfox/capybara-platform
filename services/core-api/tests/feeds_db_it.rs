//! Gap #59: `GET /marketdata/feeds` against a real TimescaleDB built from
//! the consolidator's own migrations. Ignored by default; run with
//! `TIMESCALE_TEST_URL=... cargo test -p core-api --test feeds_db_it -- --ignored --test-threads=1`.
//! Every row uses this file's own instrument ids and is cleaned up by them,
//! so the database can be shared with the consolidator's tests.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::DateTime;
use core_api::marketdata_feeds::{
    bounds, router, MarketdataFeedsConfig, MarketdataFeedsState, Q_BARS, Q_MID, Q_QUOTES, Q_TRADES,
};
use core_api::submit::{gap_check, quote_view};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;

const IDS: [&str; 5] = [
    "IT.FEEDS.SIP",
    "IT.FEEDS.CRYPTO",
    "IT.FEEDS.QUOTE",
    "IT.FEEDS.OLD",
    "IT.FEEDS.LAST",
];
const NS: i64 = 1_000_000_000;

async fn pool() -> PgPool {
    let url = std::env::var("TIMESCALE_TEST_URL").expect("TIMESCALE_TEST_URL");
    let pool = PgPool::connect(&url).await.expect("connect");
    sqlx::migrate!("../consolidator/migrations")
        .run(&pool)
        .await
        .expect("consolidator migrations");
    for table in ["md_trades", "md_quotes", "md_bars_1m", "md_crypto_mid"] {
        sqlx::query(&format!(
            "DELETE FROM {table} WHERE instrument_id = ANY($1)"
        ))
        .bind(IDS.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        .execute(&pool)
        .await
        .expect("cleanup");
    }
    pool
}

fn now_ns() -> i64 {
    common::time::now_unix_ns()
}

/// The distinct chunks an EXPLAIN plan touches. A chunk is named on several
/// plan lines (its scan, its group key, its index), so counting mentions
/// overstates the scan; count chunk names.
fn chunks_in(plan: &str) -> usize {
    let mut names = std::collections::BTreeSet::new();
    for (i, _) in plan.match_indices("_hyper_") {
        // `_hyper_<table>_<n>_chunk`, also the stem of its index names.
        let token: String = plan[i..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if let Some(end) = token.find("_chunk") {
            names.insert(token[..end + "_chunk".len()].to_string());
        }
    }
    names.len()
}

async fn trade(
    pool: &PgPool,
    id: &str,
    source: i16,
    ev_ns: i64,
    recv_ns: i64,
    seq: i64,
    replaces: Option<i64>,
) {
    sqlx::query(
        "INSERT INTO md_trades (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns,
                                price, size, seq, replaces_seq)
         VALUES ($1, $2, $3, $4, $5, 100, 1, $6, $7)",
    )
    .bind(DateTime::from_timestamp_nanos(ev_ns))
    .bind(id)
    .bind(source)
    .bind(ev_ns)
    .bind(recv_ns)
    .bind(sqlx::types::Decimal::from(seq))
    .bind(replaces.map(sqlx::types::Decimal::from))
    .execute(pool)
    .await
    .expect("insert trade");
}

async fn bar(pool: &PgPool, id: &str, source: i16, open_ns: i64, emitted: Option<i64>) {
    sqlx::query(
        "INSERT INTO md_bars_1m (ts_open, instrument_id, span, source, ts_open_ns, open, high,
                                 low, close, volume, trade_count, emitted_trade_count)
         VALUES ($1, $2, '1m', $3, $4, 1, 1, 1, 1, 1, 1, $5)",
    )
    .bind(DateTime::from_timestamp_nanos(open_ns))
    .bind(id)
    .bind(source)
    .bind(open_ns)
    .bind(emitted)
    .execute(pool)
    .await
    .expect("insert bar");
}

fn row<'a>(v: &'a Value, stream: &str, source: Option<&str>, id: &str) -> Option<&'a Value> {
    v["rows"].as_array().unwrap().iter().find(|r| {
        r["stream"] == stream && r["instrument_id"] == id && r["source"].as_str() == source
    })
}

#[tokio::test]
#[ignore]
async fn the_route_reports_what_each_feed_stored() {
    let pool = pool().await;
    let now = now_ns();
    // SIP (1): a trade 30s old counts; a correction's replacement does not;
    // an event 20 min old received just now counts (event-time slack).
    trade(&pool, IDS[0], 1, now - 30 * NS, now - 30 * NS, 1, None).await;
    trade(&pool, IDS[0], 1, now - 31 * NS, now - 20 * NS, 2, Some(1)).await;
    trade(&pool, IDS[0], 1, now - 20 * 60 * NS, now - 5 * NS, 3, None).await;
    // Alpaca crypto (2): a trade received 20 min ago (outside the window),
    // and a live-built bar: count 0, bar present.
    trade(
        &pool,
        IDS[1],
        2,
        now - 20 * 60 * NS,
        now - 20 * 60 * NS,
        1,
        None,
    )
    .await;
    bar(&pool, IDS[1], 2, now - 120 * NS, Some(3)).await;
    // A backfill-style bar (no emitted count): ignored.
    bar(&pool, IDS[3], 1, now - 60 * NS, None).await;
    // A Coinbase (4) quote and a mid.
    sqlx::query(
        "INSERT INTO md_quotes (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns,
                                bid_px, bid_sz, ask_px, ask_sz, seq)
         VALUES ($1, $2, 4, $3, $3, 1, 1, 2, 1, 1)",
    )
    .bind(DateTime::from_timestamp_nanos(now - 10 * NS))
    .bind(IDS[2])
    .bind(now - 10 * NS)
    .execute(&pool)
    .await
    .expect("insert quote");
    sqlx::query(
        "INSERT INTO md_crypto_mid (ts, instrument_id, ts_ns, mid, venue_deviation_bps, venue_count)
         VALUES ($1, $2, $3, 1.5, 0, 2)",
    )
    .bind(DateTime::from_timestamp_nanos(now - 5 * NS))
    .bind(IDS[2])
    .bind(now - 5 * NS)
    .execute(&pool)
    .await
    .expect("insert mid");

    let st = MarketdataFeedsState::new(
        pool.clone(),
        MarketdataFeedsConfig {
            window: Duration::from_secs(900),
            bar_lookback: Duration::from_secs(345_600),
        },
    );
    let resp = router(st)
        .oneshot(
            Request::get("/marketdata/feeds")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();

    let sip = row(&v, "trades", Some("ALPACA_SIP"), IDS[0]).expect("sip row");
    assert_eq!(sip["count_in_window"], 2, "replacement excluded: {v}");
    let crypto = row(&v, "trades", Some("ALPACA_CRYPTO"), IDS[1]).expect("crypto row");
    assert_eq!(crypto["count_in_window"], 0);
    assert_eq!(crypto["last_bar_open_ns"], now - 120 * NS);
    assert!(
        row(&v, "trades", Some("ALPACA_SIP"), IDS[3]).is_none(),
        "backfill bar ignored"
    );
    let quote = row(&v, "quotes", Some("COINBASE"), IDS[2]).expect("quote row");
    assert_eq!(quote["count_in_window"], 1);
    assert!(quote["last_bar_open_ns"].is_null());
    let mid = row(&v, "crypto_mid", None, IDS[2]).expect("mid row");
    assert_eq!(mid["count_in_window"], 1);

    for table in ["md_trades", "md_quotes", "md_bars_1m", "md_crypto_mid"] {
        sqlx::query(&format!(
            "DELETE FROM {table} WHERE instrument_id = ANY($1)"
        ))
        .bind(IDS.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        .execute(&pool)
        .await
        .expect("cleanup");
    }
}

/// Every statement's bounds can exclude chunks outside the window: with the
/// bound values substituted as literals, the plan touches only in-window
/// chunks (`F-17`: no STABLE expression in a hypertable predicate).
#[tokio::test]
#[ignore]
async fn every_statement_excludes_chunks_outside_the_window() {
    let pool = pool().await;
    let now = now_ns();
    for week in 1..8i64 {
        let ns = now - week * 7 * 86_400 * NS;
        trade(&pool, IDS[3], 1, ns, ns, week, None).await;
        bar(&pool, IDS[3], 1, ns, Some(1)).await;
    }
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.chunks WHERE hypertable_name = 'md_trades'",
    )
    .fetch_one(&pool)
    .await
    .expect("count chunks");
    assert!(total >= 4, "need several chunks, got {total}");

    let b = bounds(now, Duration::from_secs(900), Duration::from_secs(345_600));
    for (name, sql, table) in [
        ("trades", Q_TRADES, "md_trades"),
        ("quotes", Q_QUOTES, "md_quotes"),
        ("bars", Q_BARS, "md_bars_1m"),
        ("mid", Q_MID, "md_crypto_mid"),
    ] {
        let lo = if name == "bars" { b.bar_lo } else { b.ev_lo };
        let literal = sql
            .replace(
                "$1::timestamptz",
                &format!("'{}'::timestamptz", lo.to_rfc3339()),
            )
            .replace("$2", &b.recv_lo_ns.to_string());
        assert!(!literal.contains('$'), "{name} still has a bind parameter");
        let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN {literal}"))
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|e| panic!("EXPLAIN {name}: {e}"));
        let plan = plan.join("\n");
        // Old chunks are named by number; count the chunk scans the plan keeps.
        let chunks_in_plan = chunks_in(&plan);
        let all: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM timescaledb_information.chunks WHERE hypertable_name = '{table}'"
        ))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            (chunks_in_plan as i64) < all.max(1) || all <= 1,
            "{name} scans every chunk ({chunks_in_plan} of {all}):\n{plan}"
        );
    }

    // The overnight-gap route's bar price read, bound the same way.
    let lo = DateTime::from_timestamp_nanos(now)
        - chrono::Duration::seconds(gap_check::MAX_BAR_PRICE_AGE_SECS);
    let literal = gap_check::Q_LAST_BAR_CLOSES
        .replace(
            "$2::timestamptz",
            &format!("'{}'::timestamptz", lo.to_rfc3339()),
        )
        .replace("$1", &format!("ARRAY['{}']", IDS[3]));
    assert!(
        !literal.contains('$'),
        "bar price read still has a bind parameter"
    );
    assert!(!literal.contains("now()"), "bar price read bounds on now()");
    let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN {literal}"))
        .fetch_all(&pool)
        .await
        .expect("EXPLAIN bar price read");
    let plan = plan.join("\n");
    let all: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.chunks WHERE hypertable_name = 'md_bars_1m'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        (chunks_in(&plan) as i64) < all,
        "bar price read scans every chunk of {all}:\n{plan}"
    );

    // The ticket's last-close read, bound the same way.
    let literal = quote_view::Q_LAST_BAR
        .replace(
            "$2::timestamptz",
            &format!("'{}'::timestamptz", lo.to_rfc3339()),
        )
        .replace("$1", &format!("'{}'", IDS[3]));
    assert!(
        !literal.contains('$'),
        "last close read still has a bind parameter"
    );
    assert!(
        !literal.contains("now()"),
        "last close read bounds on now()"
    );
    let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN {literal}"))
        .fetch_all(&pool)
        .await
        .expect("EXPLAIN last close read");
    let plan = plan.join("\n");
    assert!(
        (chunks_in(&plan) as i64) < all,
        "last close read scans every chunk of {all}:\n{plan}"
    );

    for table in ["md_trades", "md_bars_1m"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE instrument_id = $1"))
            .bind(IDS[3])
            .execute(&pool)
            .await
            .expect("cleanup");
    }
}

/// The ticket's last close names the source that wrote it. Where SIP and IEX
/// both wrote the same minute, SIP's bar is the one shown, every time; a newer
/// minute wins whichever source wrote it; nothing older than a week is shown.
#[tokio::test]
#[ignore]
async fn the_ticket_last_close_names_its_source_and_prefers_sip_on_a_tie() {
    let pool = pool().await;
    let id = IDS[4];
    let now = now_ns();
    let minute = (now / (60 * NS) - 5) * 60 * NS;
    bar(&pool, id, 9, minute, None).await;
    bar(&pool, id, 1, minute, None).await;
    let b = quote_view::last_bar(&pool, id, now)
        .await
        .expect("read")
        .expect("a bar");
    assert_eq!((b.ts_open_ns, b.source), (minute, 1), "SIP wins the tie");
    assert_eq!(quote_view::source_name(b.source), "sip");

    bar(&pool, id, 9, minute + 60 * NS, None).await;
    let b = quote_view::last_bar(&pool, id, now)
        .await
        .expect("read")
        .expect("a bar");
    assert_eq!(
        (b.ts_open_ns, b.source),
        (minute + 60 * NS, 9),
        "newer wins"
    );
    assert_eq!(quote_view::source_name(b.source), "iex");

    sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("cleanup");
    bar(&pool, id, 1, now - 8 * 86_400 * NS, None).await;
    assert_eq!(
        quote_view::last_bar(&pool, id, now).await.expect("read"),
        None
    );
    sqlx::query("DELETE FROM md_bars_1m WHERE instrument_id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("cleanup");
}
